//! `request_audit`: the auditor skill's decision (formerly its scripts/auditor_plan.py), made and carried out by Reframe
//! for the manager thread that asks. It reads the subscription quota (Reframe's own monitor, reframe_services::usage),
//! Reframe's threads.json and the model catalog, then opens or messages the manager's persistent auditor thread, or
//! schedules the audit once at the quota's reset. Requests and verdicts (an auditor's message_thread starting with
//! `VERDICT:`) are kept in `audits.jsonl` in the profile. Each request has an id the auditor names in its verdict line (`VERDICT: AUTHORIZE at
//! <commit> for <id>`), and a verdict counts only from the auditor thread the request went to or the same manager's
//! auditor on the other seat (audit/seats.rs); the last authorized
//! commit is the next audit's base, and `status` reports them.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::quota::{self, SeatStatus};
use crate::sign_in;
use crate::tasks::Tasks;

mod failed;
mod seats;

const EFFORT: &str = "high";
pub const LEDGER: &str = "audits.jsonl";
/// Characters of a brief sent as the first prompt or a message (threads.rs takes 19000 with its own lines).
const MAX_BRIEF: usize = 18_000;
/// Without a quota reading the audit is tried again this much later.
const RECHECK_SECONDS: f64 = 6.0 * 3600.0;
/// How long `gh issue list` may take: the thread tools answer one request at a time.
const GH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

struct Seat {
    /// The quota provider id in `usage quota`.
    quota: &'static str,
    provider: &'static str,
    model: &'static str,
    label: &'static str,
}

/// The seats the owner named for the role (so the premium-model rule is met): Astra on Codex quota, Fable on Claude's.
const SEATS: [Seat; 2] = [
    Seat {
        quota: "codex",
        provider: "openai",
        model: "gpt-6.3-astra",
        label: "Astra 6.3",
    },
    Seat {
        quota: "claude",
        provider: "claude",
        model: "fable",
        label: "Fable",
    },
];

pub fn tool() -> Value {
    json!({
        "name": "request_audit",
        "description": "The pre-deployment audit (the auditor skill), done by Reframe: for a manager thread (one the \
            user opened or moved to the top level) it picks the auditor seat from the subscription quota (Astra 6.3 on Codex quota first, else Fable on \
            Claude's, high effort; at least 25% weekly and no short window under 10%, except in the last 32 hours before \
            a weekly reset when only a used-up window blocks, or when a seat holds reset credits — a seat above its floors \
            wins over a credited one), \
            then opens your persistent \"<your name> Auditor\" thread with the brief, or gives it the brief when it \
            exists (an auditor you opened that runs on another model is changed first and you call again once told; \
            on another effort it gets the change and the brief together; one the owner opened is not changed: on \
            another model you are asked to have the owner switch it, on another effort it gets the brief), or, when \
            no seat is eligible, schedules the audit once at the quota's reset (the deployment then goes ahead; \
            record it as deferred). The brief carries a request id; the auditor answers you with \
            message_thread, its first line `VERDICT: AUTHORIZE at <commit> for <id>` or `VERDICT: BLOCK at <commit> \
            for <id>`, and Reframe records it with the whole report. Follow-up rounds go to the same thread with message_thread. \
            With status: true, nothing is started: the project's last request, its latest verdict with the whole report and \
            the last authorized commit are returned; add wait: true and the call waits (up to 25 minutes, then call again) \
            until a verdict you were not given yet is there, or the auditor stopped on an error. Get each round's verdict that way rather than waiting for the \
            message.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": { "type": "string", "description": "The project being deployed, e.g. Reframe." },
                "head": { "type": "string", "description": "The commit (or worktree) to ship." },
                "brief_file": { "type": "string", "description": "Absolute path of the brief (the auditor skill's brief): sent as it is." },
                "request": { "type": "string", "description": "Required for an audit: what the owner asked for, quoted in his own words (one quote per change in the range); for work he did not ask for, say so, e.g. \"own fix: ...\". The auditor checks this before the specification." },
                "reference": { "type": "string", "description": "Required for an audit: the original the work ports, replaces, integrates or is inspired by (name, version, where its source is and where it runs, and the path of the list of what it offers), or \"none\"." },
                "base": { "type": "string", "description": "The last audited deployment's commit. Default: the last commit an auditor authorized for this project." },
                "repo_dir": { "type": "string", "description": "The repository's folder: its open GitHub issues labelled audit (through gh) are appended to the brief, so the auditor rechecks them, and the size report (the auditor skill's size ratchet, measured at base and head through git) and who committed what." },
                "status": { "type": "boolean", "description": "Only report the project's last audit request and verdict (with its whole report)." },
                "wait": { "type": "boolean", "description": "With status: wait until a verdict you were not given yet is recorded (up to 25 minutes)." },
            },
            "required": ["project"],
        },
    })
}

/// What every brief says about the owner's request and the original the work is based on, so that no brief can leave it
/// out: a specification narrower than the request passes all of its own criteria (auditor-role skill, "Work based on an
/// original"). `role_skill`: that skill's file where it is installed; its rules are then not repeated here.
fn intent(asked: &str, reference: &str, waiting: &str, role_skill: Option<&Path>) -> String {
    let given = format!(
        "What the owner asked for, as the manager quotes it: {asked}\nOriginal it is based on: {reference}{waiting}"
    );
    if let Some(file) = role_skill {
        return format!(
            "\n\nBefore anything else, and in every follow-up round, read the auditor-role skill in full ({}): it holds your \
             limits, what to check and the reply format.\n\n{given}",
            file.to_string_lossy().replace('\\', "/")
        );
    }
    format!(
        "\n\n{given}\n\n\
         Check every change in the range against its own request and original, before the specification:\n\
         - A specification narrower than the request is a blocker, whatever its rulings say.\n\
         - Where the original is \"none\": if the request, the specification or the code shows that this change ports, \
         replaces, integrates or is inspired by another program, that is a blocker; ask for the original and the list of \
         what it offers.\n\
         - Where there is an original: open it yourself and list what a user can do, set and see there (functions, \
         values, ranges, states, commands) before you read the manager's list; reuse your list on later audits and \
         recheck only the rows a change touches. In an approach audit compare the manager's list with the original and \
         the plan with the list: nothing is built yet. For a deployment compare the program with the list too. Layout \
         and style may differ. A row may be left out only when a better feature for the same job is already in place \
         here and the list names it and says why it is better (judge that), or when the owner's own quoted words leave \
         it out. Any other missing row is a blocker, and so is having no list. Rows a deployment lacks do not block when \
         the brief, the release notes and the message to the owner all call it partial and list them, and nothing \
         offers to retire the original; an incomplete list or a narrower specification still blocks. Say in the \
         verdict, on a line after the first, how many rows you compared, which were left out for a better feature, and \
         which are missing."
    )
}

/// The requests that went to no auditor (deferred, or pending behind a deferral) since the last authorized one: the
/// audit that covers their range is told what each was for and based on.
fn waiting(past: &[(Value, Option<Value>)]) -> String {
    let authorized = past
        .iter()
        .filter(|(_, v)| v.as_ref().is_some_and(|v| v["verdict"] == "AUTHORIZE"))
        .filter_map(|(request, _)| request["at"].as_i64())
        .max();
    let lines: Vec<String> = past
        .iter()
        .map(|(request, _)| request)
        .filter(|r| matches!(field(r, "decision"), "defer" | "pending") && r["at"].as_i64() > authorized)
        .filter(|r| !field(r, "request").is_empty())
        .map(|r| {
            format!(
                "- at {}: {}\n  Original: {}",
                field(r, "head"),
                field(r, "request"),
                field(r, "reference")
            )
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "\n\nDeferred requests since the last authorized audit, which this audit covers too (one that is a plan only is an \
         approach audit):\n{}",
        lines.join("\n")
    )
}

fn squash(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

fn profile(tasks: &Tasks) -> PathBuf {
    tasks.dir.parent().unwrap_or(&tasks.dir).to_path_buf()
}

pub(crate) fn read_threads(dir: &Path) -> Result<Vec<Value>, String> {
    let file = dir.join("threads.json");
    let text = std::fs::read_to_string(&file)
        .map_err(|e| format!("Reframe's thread list {} could not be read ({e}).", file.display()))?;
    let data: Value = serde_json::from_str(&text).map_err(|e| format!("{} is not JSON ({e}).", file.display()))?;
    let items = if data.get("threads").is_some() {
        &data["threads"]
    } else {
        &data
    };
    Ok(match items {
        Value::Array(list) => list.clone(),
        Value::Object(map) => map.values().cloned().collect(),
        _ => Vec::new(),
    })
}

pub(crate) fn field<'a>(thread: &'a Value, key: &str) -> &'a str {
    thread[key].as_str().unwrap_or("")
}

/// A thread at the sidebar's top level: the user opened it there or moved it there, or the thread it was under is gone.
/// One he moved under another thread is that thread's, whoever opened it. A list without `parent` (from before .252) does
/// not say where a thread stands: there it is one the user opened.
pub(crate) fn is_manager(thread: &Value) -> bool {
    match thread.get("parent") {
        Some(parent) => parent.is_null(),
        None => field(thread, "openedBy").is_empty(),
    }
}

/// The manager above a thread: up the threads it is listed under (its opener in a list without `parent`).
pub(crate) fn root_manager<'a>(threads: &'a [Value], mut thread: &'a Value) -> &'a Value {
    let mut seen = std::collections::HashSet::new();
    while !is_manager(thread) {
        let up = thread["parent"].as_str().unwrap_or(field(thread, "openedBy"));
        let Some(parent) = threads.iter().find(|t| field(t, "id") == up) else {
            break;
        };
        if !seen.insert(field(thread, "id").to_string()) {
            break;
        }
        thread = parent;
    }
    thread
}

/// The persistent auditor: "<manager or project> Auditor" by its own name (not a folder's leaf, `named` false), compared
/// ignoring case and spaces only, opened by the owner or listed under this manager (its opener's, in a list without
/// `parent`). Not the manager itself, nor one the user moved away: to the top level, that one is a manager now, and may
/// have written the change; under another thread, only that one may set its model.
pub(crate) fn find_auditor<'a>(
    threads: &'a [Value],
    provider: &str,
    names: &[&str],
    manager_id: &str,
) -> Option<&'a Value> {
    names.iter().find_map(|name| {
        let wanted = name_key(name) + "auditor";
        threads.iter().find(|t| {
            field(t, "provider") == provider
                && t["named"].as_bool() != Some(false)
                && name_key(field(t, "name")) == wanted
                && field(t, "id") != manager_id
                && (field(t, "openedBy").is_empty()
                    || t.get("parent").unwrap_or(&t["openedBy"]).as_str() == Some(manager_id))
        })
    })
}

/// A name as auditors are compared by: without case and spaces.
fn name_key(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect()
}

fn ledger_entries(dir: &Path) -> Vec<Value> {
    read_ledger(dir).unwrap_or_default()
}

/// The ledger's entries; a missing ledger is empty, another read error is one.
fn read_ledger(dir: &Path) -> std::io::Result<Vec<Value>> {
    match std::fs::read_to_string(dir.join(LEDGER)) {
        Ok(text) => Ok(text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn append(dir: &Path, entry: &Value) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LEDGER))?;
    // The whole line in one write (an appending write is not split by another writer's).
    file.write_all(format!("{entry}\n").as_bytes())
}

/// A verdict line, `VERDICT: AUTHORIZE|BLOCK at <commit> for <request id>`: None when the line is no verdict, an error
/// saying what is missing when it is one Reframe cannot record.
fn parse_verdict(line: &str) -> Option<Result<(String, String, String), String>> {
    let rest = line.trim().strip_prefix("VERDICT:")?;
    let words: Vec<&str> = rest
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-'))
        .collect();
    let verdict = words.first().map(|w| w.to_uppercase()).unwrap_or_default();
    if verdict != "AUTHORIZE" && verdict != "BLOCK" {
        return Some(Err("it does not say AUTHORIZE or BLOCK".into()));
    }
    let after = |key: &str| {
        words
            .iter()
            .position(|w| w.eq_ignore_ascii_case(key))
            .and_then(|i| words.get(i + 1))
    };
    let Some(commit) = after("at").filter(|c| (7..=40).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return Some(Err(
            "it names no commit (`at <commit>`, 7 to 40 hexadecimal digits)".into()
        ));
    };
    let Some(request) = after("for").filter(|r| !r.is_empty()) else {
        return Some(Err(
            "it names no request (`for <request id>`, as the brief gives it)".into()
        ));
    };
    Some(Ok((verdict, commit.to_lowercase(), request.to_string())))
}

/// A message this thread sent with message_thread (and Reframe took): when its first line is a verdict, it goes in the
/// ledger, bound to the request it names and to this thread. The note returned is added to the tool's answer.
pub fn note_verdict(tasks: &Tasks, message: &str, now_ms: i64) -> Option<String> {
    let first = message.trim_start().lines().next()?;
    let (verdict, head, request) = match parse_verdict(first)? {
        Ok(parsed) => parsed,
        Err(why) => {
            return Some(format!(
                " Your VERDICT line was not recorded in the audit ledger: {why}."
            ))
        }
    };
    let dir = profile(tasks);
    let threads = read_threads(&dir).unwrap_or_default();
    let Some(me) = threads.iter().find(|t| field(t, "id") == tasks.session_id) else {
        return Some(
            " Your verdict was not recorded: Reframe's thread list does not show this thread yet. Send it again in a \
             minute."
                .into(),
        );
    };
    // The whole report goes in a file of its own, which the manager's request_audit status reads (and its wait
    // watches for): the message itself may wait in the manager's queue.
    let report = report_file(&dir, &request, now_ms, &tasks.session_id);
    let report = std::fs::create_dir_all(report.parent().unwrap_or(&dir))
        .and_then(|()| std::fs::write(&report, message.trim()))
        .ok()
        .map(|()| report.display().to_string());
    let entry = json!({
        "kind": "verdict", "at": now_ms, "request": request, "verdict": verdict, "head": head,
        "auditor": tasks.session_id, "auditorName": field(me, "name"), "auditorProvider": field(me, "provider"),
        "auditorOpenedBy": field(me, "openedBy"), "report": report,
        "seat": seats::of(&threads, &ledger_entries(&dir), &request, me),
    });
    Some(match append(&dir, &entry) {
        Ok(()) => format!(" Reframe recorded your {verdict} at {head} for {request}."),
        Err(e) => format!(" Your verdict could not be written to the audit ledger ({e}): tell your manager."),
    })
}

/// The latest verdict from the auditor a request was given to. A wake names that thread's id. A launch's thread had
/// no id yet: the first verdict naming the request from a thread the manager opened on that provider (only the
/// launched auditor was given the request id) binds its id, whatever it is called by then, and only that thread's
/// later verdicts count. Those of the manager's auditor on the other seat count too (seats.rs), the latest of all being
/// the answer. Deferred and pending requests went to no auditor.
fn answer<'a>(entries: &'a [Value], request: &Value) -> Option<&'a Value> {
    let mut verdicts = entries
        .iter()
        .filter(|v| v["kind"] == "verdict" && field(v, "request") == field(request, "id"));
    let auditor = match field(request, "decision") {
        "wake" => field(request, "auditorId"),
        "launch" => verdicts
            .clone()
            .find(|v| {
                field(v, "auditorOpenedBy") == field(request, "manager")
                    && field(v, "auditorProvider") == field(request, "provider")
            })
            .map_or("", |v| field(v, "auditor")),
        _ => return None,
    };
    verdicts.rfind(|v| (!auditor.is_empty() && field(v, "auditor") == auditor) || seats::is_other(request, v))
}

/// How long a `status` with `wait` watches for the verdict before it answers that the audit still runs.
const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(25 * 60);
const WAIT_POLL: std::time::Duration = std::time::Duration::from_secs(3);

/// Where a verdict's whole report is kept: `audits/<request>-<at>-<auditor>-<process>-<n>.verdict.md` in the profile,
/// one file per verdict (the receipt names it too).
fn report_file(dir: &Path, request: &str, at: i64, auditor: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let safe = |text: &str| -> String {
        text.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
            .collect()
    };
    dir.join("audits").join(format!(
        "{}-{at}-{}-{}-{n}.verdict.md",
        safe(request),
        safe(auditor),
        std::process::id()
    ))
}

/// Whether the manager was already given this verdict by a `status`.
fn was_read(entries: &[Value], verdict: &Value, manager: &str) -> bool {
    entries.iter().any(|e| {
        e["kind"] == "read"
            && field(e, "manager") == manager
            && field(e, "request") == field(verdict, "request")
            && field(e, "auditor") == field(verdict, "auditor")
            && e["verdictAt"] == verdict["at"]
            && field(e, "report") == field(verdict, "report")
    })
}

/// Marks a verdict given to its manager as read (the receipt `status` returned with it): only once the answer was
/// written, so a cancelled or lost answer leaves it new.
pub fn mark_read(tasks: &Tasks, receipt: &Value) -> std::io::Result<()> {
    append(&profile(tasks), receipt)
}

/// `request_audit` with status: the project's last request, its latest verdict with the whole report, and the last
/// authorized commit. With `wait` (how long at most), it watches the ledger (where a verdict names its report file) until a verdict this
/// manager was not given yet comes, or `limit` passes; a request that went to no auditor is not waited for. A verdict
/// given here comes with its read receipt, written once the answer is out (`mark_read`), so the next wait is for the
/// next round's.
fn status(
    dir: &Path,
    project: &str,
    manager: &str,
    wait: Option<std::time::Duration>,
    cancelled: &dyn Fn() -> bool,
    quota: &mut dyn FnMut() -> Result<Value, String>,
    now_ms: i64,
) -> (String, Option<Value>) {
    let start = std::time::Instant::now();
    let (wait, limit) = (wait.is_some(), wait.unwrap_or_default());
    loop {
        let entries = match read_ledger(dir) {
            Ok(entries) => entries,
            Err(e) => {
                let answer = json!({ "project": project, "ledgerError": format!(
                    "The audit ledger could not be read ({e}): call again.") });
                return (answer.to_string(), None);
            }
        };
        let past = history(&entries, project, manager);
        let last = past.last();
        let waits_for_auditor = last.is_some_and(|(r, _)| matches!(field(r, "decision"), "launch" | "wake"));
        let verdict = last.and_then(|(_, v)| v.as_ref());
        let unread = verdict.filter(|v| !was_read(&entries, v, manager));
        // Its auditor stands at an error: nothing comes by waiting.
        let threads = read_threads(dir).unwrap_or_default();
        let failed = last
            .filter(|_| waits_for_auditor && unread.is_none())
            .and_then(|(request, verdict)| failed::auditor(&threads, request, verdict.as_ref()));
        if !wait
            || unread.is_some()
            || failed.is_some()
            || !waits_for_auditor
            || start.elapsed() >= limit
            || cancelled()
        {
            let (report, report_error) = match verdict.and_then(|v| v["report"].as_str()) {
                Some(file) => match std::fs::read_to_string(file) {
                    Ok(text) => (Some(text), None),
                    Err(e) => (
                        None,
                        Some(format!("The report file {file} could not be read ({e}): call again.")),
                    ),
                },
                None if verdict.is_some() => (
                    None,
                    Some("Reframe kept no report file for this verdict: it came as a message.".to_owned()),
                ),
                None => (None, None),
            };
            let note = match (unread, verdict) {
                (Some(v), _) => format!(
                    "A new verdict. The same report may also come to you as a message: it is not another verdict.{}",
                    last.map_or_else(String::new, |(request, _)| seats::note(request, v))
                ),
                (None, _) if failed.is_some() => failed.map_or_else(String::new, |auditor| {
                    let reading = quota().map(|reading| sign_in::marked(dir, reading));
                    failed::note(auditor, reading, now_ms as f64 / 1_000.0)
                }),
                (None, _) if wait && waits_for_auditor => format!(
                    "No new verdict in {} minutes: the audit still runs. Call request_audit with status and wait again.",
                    limit.as_secs() / 60
                ),
                (None, Some(_)) => "No verdict newer than the one you were already given.".to_owned(),
                (None, None) => String::new(),
            };
            // An unreadable report is not given: the verdict stays new.
            let receipt = unread
                .filter(|_| report_error.is_none() || verdict.is_some_and(|v| v["report"].is_null()))
                .map(|v| {
                    json!({ "kind": "read", "at": now_ms, "manager": manager, "request": field(v, "request"),
                    "auditor": field(v, "auditor"), "verdictAt": v["at"], "report": v["report"] })
                });
            let answer = json!({
                "project": project,
                "request": last.map(|(r, _)| r),
                "verdict": verdict,
                "report": report,
                "reportError": report_error,
                "new": unread.is_some(),
                "auditorError": failed.map(failed::told),
                "note": note,
                "lastAuthorized": last_authorized(&past),
            })
            .to_string();
            return (answer, receipt);
        }
        std::thread::sleep(WAIT_POLL.min(limit.saturating_sub(start.elapsed())));
    }
}

/// Whether a tools/call is request_audit's status with wait: threads.rs answers it on a thread of its own, so the
/// thread's other tools (and a cancel) are not held up while it waits.
pub fn waits(message: &Value) -> bool {
    message["method"] == "tools/call"
        && message["params"]["name"] == "request_audit"
        && message["params"]["arguments"]["status"] == true
        && message["params"]["arguments"]["wait"] == true
}

/// request_audit's status with wait, for a manager thread: [`status`], ended early once `cancelled` says so. The
/// caller writes the answer, then the receipt with [`mark_read`].
pub fn wait_status(
    tasks: &Tasks,
    arguments: &Value,
    cancelled: &dyn Fn() -> bool,
    quota: &mut dyn FnMut() -> Result<Value, String>,
    now_ms: i64,
) -> Result<(String, Option<Value>), String> {
    let project = arguments
        .get("project")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("Give the project.")?;
    let dir = profile(tasks);
    let threads = read_threads(&dir)?;
    let me = threads
        .iter()
        .find(|t| field(t, "id") == tasks.session_id)
        .ok_or("This thread is not in Reframe's thread list yet; try again in a moment.")?;
    if !is_manager(me) {
        return Err(format!(
            "Only manager threads have audits: ask \"{}\".",
            field(root_manager(&threads, me), "name")
        ));
    }
    Ok(status(
        &dir,
        project,
        &tasks.session_id,
        Some(WAIT_LIMIT),
        cancelled,
        quota,
        now_ms,
    ))
}

/// A project's ledger key: its name ignoring case and outer spaces (not squashed: C and C++ differ).
fn project_key(project: &str) -> String {
    project.trim().to_lowercase()
}

/// A manager's requests for a project, oldest first, each with the latest verdict that answered it.
fn history(entries: &[Value], project: &str, manager_id: &str) -> Vec<(Value, Option<Value>)> {
    entries
        .iter()
        .filter(|e| {
            e["kind"] == "request"
                && project_key(field(e, "project")) == project_key(project)
                && field(e, "manager") == manager_id
        })
        .map(|request| {
            let verdict = answer(entries, request).cloned();
            (request.clone(), verdict)
        })
        .collect()
}

/// The commit of the latest AUTHORIZE (of a request whose latest verdict authorizes).
fn last_authorized(history: &[(Value, Option<Value>)]) -> Option<String> {
    history
        .iter()
        .filter_map(|(_, v)| v.as_ref().filter(|v| v["verdict"] == "AUTHORIZE"))
        .max_by_key(|v| v["at"].as_i64().unwrap_or(0))
        .and_then(|v| v["head"].as_str())
        .map(str::to_owned)
}

/// The repository's open `audit` issues as brief lines (the auditor rechecks them), or why they could not be read.
fn open_issues(repo_dir: &str) -> Result<String, String> {
    use crate::cli_request::{self, Error};
    let out = cli_request::run(
        "gh",
        &[
            "issue",
            "list",
            "--label",
            "audit",
            "--state",
            "open",
            "--limit",
            "200",
            "--json",
            "number,title,labels",
        ],
        Some(Path::new(repo_dir)),
        GH_TIMEOUT,
        None,
    )
    .map_err(|error| match error {
        Error::Offline => "Could not reach GitHub".into(),
        Error::Refused(text) => text,
    })?;
    let issues: Vec<Value> = serde_json::from_slice(&out).map_err(|e| format!("gh answered no JSON ({e})"))?;
    Ok(issues_text(&issues))
}

/// Sends a request to the shell as the thread tools do.
fn send(post: &mut dyn FnMut(&[u8]) -> bool, request: Value) -> Result<(), String> {
    if post(request.to_string().as_bytes()) {
        Ok(())
    } else {
        Err("Reframe's host did not take the request (is Reframe running?).".into())
    }
}

fn issues_text(issues: &[Value]) -> String {
    if issues.is_empty() {
        return "Open audit issues: none.".into();
    }
    let mut lines = vec!["Open audit issues (recheck these; comment resolved or still open):".to_string()];
    for issue in issues {
        let levels: Vec<&str> = issue["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l["name"].as_str()?.strip_prefix("audit:"))
            .collect();
        let level = if levels.contains(&"deferred") {
            "deferred"
        } else {
            levels.first().copied().unwrap_or("?")
        };
        lines.push(format!("- #{} [{level}] {}", issue["number"], field(issue, "title")));
    }
    lines.join("\n")
}

pub(crate) fn stage_verdict(profile: &Path, checkout: &Path) -> Option<String> {
    let normalized = |path: &str| path.trim_end_matches(['/', '\\']).replace('\\', "/").to_lowercase();
    let folder = normalized(checkout.to_str()?);
    if folder.is_empty() {
        return None;
    }
    let entries = ledger_entries(profile);
    entries
        .iter()
        .filter(|e| e["kind"] == "request" && normalized(field(e, "checkout")) == folder)
        .filter_map(|request| answer(&entries, request))
        .max_by_key(|verdict| verdict["at"].as_i64().unwrap_or(0))
        .map(|verdict| format!("{} at {}", field(verdict, "verdict"), field(verdict, "head")))
}

/// A UTC time (seconds) as RFC 5545's `YYYYMMDDTHHMMSSZ`.
pub(crate) fn utc_stamp(seconds: f64) -> String {
    let total = seconds.max(0.0) as i64;
    let (days, rest) = (total.div_euclid(86_400), total.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The call: Ok(text) or Err(text) for the tool's answer. `quota` reads `usage quota`; `openai_models` is the
/// catalog's OpenAI list (None: unknown, nothing refused); `post` sends a request to the shell as the thread tools do.
pub fn request(
    tasks: &Tasks,
    arguments: &Value,
    openai_models: Option<&[String]>,
    quota: &mut dyn FnMut() -> Result<Value, String>,
    post: &mut dyn FnMut(&[u8]) -> bool,
    now_ms: i64,
) -> Result<String, String> {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let project = text("project").ok_or("Give the project.")?;
    let dir = profile(tasks);
    let threads = read_threads(&dir)?;
    let me = threads
        .iter()
        .find(|t| field(t, "id") == tasks.session_id)
        .ok_or("This thread is not in Reframe's thread list yet; try again in a moment.")?;
    if !is_manager(me) {
        let manager = root_manager(&threads, me);
        return Err(format!(
            "Only manager threads (ones the user opened or moved to the top level) deploy and run the audit: hand the verified change to \"{}\" instead.",
            field(manager, "name")
        ));
    }
    let entries = ledger_entries(&dir);
    let past = history(&entries, project, &tasks.session_id);
    if arguments.get("status").and_then(Value::as_bool) == Some(true) {
        let wait = arguments.get("wait").and_then(Value::as_bool) == Some(true);
        let (answer, receipt) = status(
            &dir,
            project,
            &tasks.session_id,
            wait.then_some(WAIT_LIMIT),
            &|| false,
            quota,
            now_ms,
        );
        if let Some(receipt) = receipt {
            append(&dir, &receipt).map_err(|e| format!("The audit ledger could not be written ({e}): call again."))?;
        }
        return Ok(answer);
    }
    let head = text("head").ok_or("Give the head (the commit to ship).")?;
    let brief_file = text("brief_file").ok_or("Give brief_file, the brief's absolute path.")?;
    let brief =
        std::fs::read_to_string(brief_file).map_err(|e| format!("The brief {brief_file} could not be read ({e})."))?;
    let brief = brief.trim();
    let asked = text("request").ok_or(
        "Give request: what the owner asked for, in his own words (for work he did not ask for, say so). The auditor checks it before the specification.",
    )?;
    let reference = text("reference").ok_or(
        "Give reference: the original this work ports, replaces, integrates or is inspired by, with its version, where its source is and where it runs, and the path of the list of what it offers; or \"none\".",
    )?;
    let role_skill = crate::thread_facts::user_skill("auditor-role");
    let intent = intent(asked, reference, &waiting(&past), role_skill.as_deref());
    let Some(base) = text("base").map(str::to_owned).or_else(|| last_authorized(&past)) else {
        return Err(format!(
            "No authorized audit of {project} is recorded yet: give base, the last deployed commit."
        ));
    };
    let id = format!("{}-{now_ms}", squash(project));
    let now = now_ms as f64 / 1000.0;
    // A failed read is not low quota: deferring on it would push the audit to an arbitrary later time (it did, with
    // both seats "no current quota reading" while their readings were a minute old). Nothing is scheduled or sent.
    let reading = quota().map_err(|why| {
        format!(
            "The subscription quota could not be read ({why}): no audit was sent or scheduled. Call request_audit again; if it keeps failing, check that the Codex CLI is installed and signed in."
        )
    })?;
    let reading = sign_in::marked(&dir, reading);
    let providers = quota::providers(&reading);
    let statuses: Vec<SeatStatus> = SEATS
        .iter()
        .map(|seat| {
            let mut status = quota::seat_status(quota::find_provider(providers, seat.quota), seat.quota, now);
            if seat.provider == "openai"
                && openai_models.is_some_and(|m| !m.is_empty() && !m.iter().any(|id| id == seat.model))
            {
                status = SeatStatus {
                    eligible: false,
                    eligible_at: None,
                    note: format!("{} is not offered", seat.model),
                    ..status
                };
            }
            status
        })
        .collect();
    let seats_text = SEATS
        .iter()
        .zip(&statuses)
        .map(|(seat, s)| match s.weekly {
            Some(w) => format!("{} {} weekly ({})", seat.label, quota::format_left(w), s.note),
            None => format!("{} ({})", seat.label, s.note),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let record = |decision: &str, seat: Option<&Seat>, auditor: Option<&Value>| {
        let entry = json!({
            "kind": "request", "id": id, "at": now_ms, "manager": tasks.session_id, "managerName": field(me, "name"),
            "project": project, "head": head, "base": base, "request": asked, "reference": reference, "decision": decision, "checkout": text("repo_dir"),
            "auditor": auditor.map(|a| field(a, "name")), "auditorId": auditor.map(|a| field(a, "id")),
            "provider": seat.map(|s| s.provider), "model": seat.map(|s| s.model),
        });
        append(&dir, &entry).map_err(|e| {
            format!(
                "The audit ledger {} could not be written ({e}).",
                dir.join(LEDGER).display()
            )
        })
    };
    let task_name = format!("Audit {project}");
    let other = failed::other_seat(&threads, past.last(), &statuses);
    let Some(choice) = other.or_else(|| quota::choose_seat(&statuses)) else {
        if tasks.has_pending(&task_name) {
            record("pending", None, None)?;
            return Ok(format!(
                "pending: a deferred audit of {project} is already scheduled (task \"{task_name}\") and covers everything \
                 since the last audited deployment. The deployment goes ahead; pages and controls based on an original \
                 wait until their list is audited. Seats: {seats_text}."
            ));
        }
        let times: Vec<f64> = statuses.iter().filter_map(|s| s.eligible_at).collect();
        let at = times.iter().copied().reduce(f64::min).unwrap_or(now + RECHECK_SECONDS) + 300.0;
        let stamp = utc_stamp(at);
        let prompt = format!(
            "Run the auditor skill for {project}: audit everything deployed since the last audited deployment {base} with \
             request_audit (project {project}, the current head, a brief whose acceptance criteria cover every deployment \
             since {base}, with every list and plan that waits for its approach audit; request and reference for the whole \
             range: Reframe adds those of the deferred requests to the brief itself). \
             Fix and ship what it finds in the next deployment, audited normally."
        );
        tasks.call(
            "schedule_task",
            &json!({ "name": task_name, "rrule": format!("DTSTART:{stamp}\nFREQ=DAILY;COUNT=1"), "prompt": prompt }),
        )?;
        record("defer", None, None)?;
        return Ok(format!(
            "defer: no seat may audit now ({seats_text}); the audit is scheduled once at {stamp} (UTC) as the task \
             \"{task_name}\". The deployment goes ahead: record `Audit deferred to {stamp}: quota` in its release notes. Pages \
             and controls based on an original wait until their list is audited."
        ));
    };
    let seat = &SEATS[choice];
    let my_name = field(me, "name");
    let mut reason = format!(
        "{} has {} weekly left",
        seat.label,
        quota::format_left(statuses[choice].weekly.unwrap_or(0.0))
    );
    if other.is_some() {
        reason.push_str(", and the auditor on the other seat stopped on an error");
    }
    if statuses[choice].credited {
        reason.push_str(
            ", below its quota floor: it runs on the reset credit, so tell the owner this audit may need a reset if the \
             auditor stops answering",
        );
    }
    let auditor = find_auditor(&threads, seat.provider, &[my_name, project], &tasks.session_id);
    // An auditor this manager opened, on another model, is changed first: the brief waits until Reframe confirms the
    // change. On another effort only, it gets the change and the brief together (an /effort typed in it reaches the
    // record only after its next turn, so waiting for the record could loop). One the owner opened is not changed
    // (set_thread_model refuses it): on another model nothing is sent (an audit on another model is not the seat's);
    // on another effort only, it gets the brief and the answer says what it runs on.
    let mut effort_note = String::new();
    if let Some(thread) = auditor {
        let (model, effort) = (field(thread, "model"), thread["effort"].as_str().unwrap_or("default"));
        let model_differs = model != seat.model;
        if model_differs || effort != EFFORT {
            if field(thread, "openedBy").is_empty() && model_differs {
                return Ok(format!(
                    "model: \"{}\" was opened by the owner and its record shows {model}, not {}. No audit was sent and \
                     nothing was changed (Reframe does not change an auditor the owner opened). Ask the owner to switch \
                     it to {} at effort {EFFORT}: end it and use the History's change-model dialog, or type /model in it \
                     and let it finish a turn. Then call request_audit again.",
                    field(thread, "name"),
                    seat.model,
                    seat.model
                ));
            }
            if field(thread, "openedBy").is_empty() {
                effort_note = format!(
                    " The owner opened it and its record shows effort {effort}, not {EFFORT}: Reframe does not change \
                     it (an /effort typed in it shows in the record after its next turn). Ask the owner if it should \
                     run at {EFFORT}."
                );
            } else {
                send(
                    post,
                    json!({ "setModel": field(thread, "id"), "model": seat.model, "effort": EFFORT }),
                )?;
                if model_differs {
                    return Ok(format!(
                        "model: \"{}\" is on another model; Reframe was asked to set it to {} at effort {EFFORT} and \
                         tells you the outcome in a message. Once it is set, call request_audit again: the brief is not \
                         sent before.",
                        field(thread, "name"),
                        seat.model
                    ));
                }
                effort_note = format!(
                    " Its record showed effort {effort}: Reframe was asked to set {EFFORT} (a message tells you the \
                     outcome). The brief was sent without waiting: a running auditor may start this audit at its \
                     previous effort. Do not call request_audit again for it."
                );
            }
        }
    }
    let issues = match text("repo_dir") {
        Some(repo) => match open_issues(repo) {
            Ok(lines) => format!("\n\n{lines}"),
            Err(why) => format!("\n\nOpen audit issues: not read ({why}); recheck the open `audit` issues yourself."),
        },
        None => String::new(),
    };
    // The size ratchet (auditor-role skill), measured at base and head through git, so the brief carries it ready.
    let sizes = match text("repo_dir") {
        Some(repo) => match crate::size_report::report(Path::new(repo), Some(base.as_str()), head) {
            Ok(report) => format!("\n\n{report}"),
            Err(why) => format!(
                "\n\nSize report: not run ({why}); follow the auditor-role skill's \"Size ratchet\" git steps yourself."
            ),
        },
        None => String::new(),
    };
    // Who committed what (docs/manager-work-spec.md): the auditor checks who did the work against it.
    let work = match text("repo_dir") {
        Some(repo) => match crate::commits::brief(&dir, Path::new(repo), base.as_str(), head) {
            Ok(table) => format!("\n\n{table}"),
            Err(why) => format!("\n\nWho committed what: not read ({why})."),
        },
        None => String::new(),
    };
    let ask = format!(
        "\n\nThis audit's request id is {id}. Start the first line of each verdict you send me with message_thread \
         (follow-up rounds too) with `VERDICT: AUTHORIZE at <commit> for {id}` or `VERDICT: BLOCK at <commit> for {id}`, \
         naming the exact commit you reviewed: Reframe records it."
    );
    let mut body = format!("{brief}{intent}{issues}{sizes}{work}{ask}");
    if body.chars().count() > MAX_BRIEF {
        let folder = dir.join("audits");
        let file = folder.join(format!("{id}.md"));
        std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::write(&file, &body))
            .map_err(|e| format!("The long brief could not be saved to {} ({e}).", file.display()))?;
        body = format!(
            "Your brief is in {}: read it in full first and follow it.{ask}",
            file.display()
        );
    }
    match auditor {
        None => {
            let name = format!("{my_name} Auditor");
            let prompt = format!(
                "You are {my_name}'s persistent pre-deployment auditor. Later audits arrive as messages and cover only \
                 what changed since the previous audited deployment.\n\n{body}"
            );
            send(
                post,
                json!({ "name": name, "prompt": prompt, "provider": seat.provider, "folder": null, "model": seat.model, "effort": EFFORT, "goal": null }),
            )?;
            let opened = json!({ "name": name, "id": "" });
            record("launch", Some(seat), Some(&opened))?;
            Ok(format!(
                "launch: \"{name}\" ({} {}, effort {EFFORT}) is being opened with the brief, request {id} ({reason}; \
                 seats: {seats_text}). Get its verdict with request_audit {{project, status: true, wait: true}} \
                 (it also comes as a message); follow-up rounds go to it with message_thread. It is persistent: do not \
                 delete it.",
                seat.provider, seat.model
            ))
        }
        Some(thread) => {
            let message = format!(
                "Next audit. Everything up to {base} was already audited (by you, or by the auditor on the other seat): \
                 do not re-audit unchanged code. Audit what changed since {base} and the code it touches or depends on, \
                 and recheck the findings the brief lists as still open.\n\n{body}"
            );
            send(
                post,
                json!({ "wake": field(thread, "id"), "message": message, "resume": true, "provider": seat.provider }),
            )?;
            record("wake", Some(seat), Some(thread))?;
            Ok(format!(
                "wake: \"{}\" was given the brief, request {id} ({reason}; seats: {seats_text}). Get its verdict \
                 with request_audit {{project, status: true, wait: true}} (it also comes as a message); follow-up rounds go \
                 to it with message_thread.{effort_note}",
                field(thread, "name")
            ))
        }
    }
}

#[cfg(test)]
mod tests;
