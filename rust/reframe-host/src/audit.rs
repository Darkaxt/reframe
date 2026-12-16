//! `request_audit`: the auditor skill's decision (formerly its scripts/auditor_plan.py), made and carried out by Reframe
//! for the manager thread that asks. It reads the subscription quota (LLM Coordinator's `usage quota`), Reframe's
//! threads.json and the model catalog, then opens or messages the manager's persistent auditor thread, or schedules the
//! audit once at the quota's reset. Requests and verdicts (an auditor's message_thread starting with `VERDICT:`) are kept
//! in `audits.jsonl` in the profile; the last authorized head is the next audit's base, and `status` reports them.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::tasks::Tasks;

/// Owner rule: under 25% weekly left a seat waits for its reset; a current short window under 10% blocks it too.
const WEEKLY_FLOOR: f64 = 25.0;
const SHORT_FLOOR: f64 = 10.0;
const EFFORT: &str = "high";
pub const LEDGER: &str = "audits.jsonl";
/// Characters of a brief sent as the first prompt or a message (threads.rs takes 19000 with its own lines).
const MAX_BRIEF: usize = 18_000;
/// Without a quota reading the audit is tried again this much later.
const RECHECK_SECONDS: f64 = 6.0 * 3600.0;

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

#[derive(Debug, Clone, PartialEq)]
struct SeatStatus {
    eligible: bool,
    weekly: Option<f64>,
    /// When it becomes eligible (seconds since the epoch), when known.
    eligible_at: Option<f64>,
    note: String,
}

pub fn tool() -> Value {
    json!({
        "name": "request_audit",
        "description": "The pre-deployment audit (the auditor skill), done by Reframe: for a manager thread (one the \
            user opened) it picks the auditor seat from the subscription quota (Astra 6.3 on Codex quota or Fable on \
            Claude's, high effort; whichever has more weekly left, at least 25% weekly and no short window under 10%), \
            then opens your persistent \"<your name> Auditor\" thread with the brief, or gives it the brief when it \
            exists (fixing its model or effort first), or, when no seat is eligible, schedules the audit once at the \
            quota's reset (the deployment then goes ahead; record it as deferred). The auditor answers you with \
            message_thread, its first line `VERDICT: AUTHORIZE at <commit>` or `VERDICT: BLOCK at <commit>`; Reframe \
            records it. Follow-up rounds go to the same thread with message_thread. With status: true, nothing is \
            started: the project's last request and verdict and its last authorized commit are returned.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": { "type": "string", "description": "The project being deployed, e.g. Reframe." },
                "head": { "type": "string", "description": "The commit (or worktree) to ship." },
                "brief_file": { "type": "string", "description": "Absolute path of the brief (the auditor skill's brief): sent as it is." },
                "base": { "type": "string", "description": "The last audited deployment's commit. Default: the last commit an auditor authorized for this project." },
                "repo_dir": { "type": "string", "description": "The repository's folder: its open GitHub issues labelled audit (through gh) are appended to the brief, so the auditor rechecks them." },
                "status": { "type": "boolean", "description": "Only report the project's last audit request and verdict." },
            },
            "required": ["project"],
        },
    })
}

fn seconds(value: &Value) -> Option<f64> {
    let n = value.as_f64()?;
    Some(if n > 1e12 { n / 1000.0 } else { n })
}

/// Whether a quota provider's seat may audit now, and if not, from when.
fn seat_status(provider: Option<&Value>, now: f64) -> SeatStatus {
    let unknown = |note: &str| SeatStatus {
        eligible: false,
        weekly: None,
        eligible_at: None,
        note: note.into(),
    };
    let Some(provider) = provider.filter(|p| p["state"] == "available") else {
        return unknown("no current quota reading");
    };
    let mut weekly = None;
    let mut blocked: Vec<Option<f64>> = Vec::new();
    for window in provider["windows"].as_array().into_iter().flatten() {
        if window["status"] != "current" {
            continue;
        }
        let remaining = window["remainingPercent"].as_f64().unwrap_or(0.0);
        let resets = seconds(&window["resetsAt"]);
        if window["windowMinutes"].as_f64().unwrap_or(0.0) >= 10080.0 {
            weekly = Some(remaining);
            if remaining < WEEKLY_FLOOR {
                blocked.push(resets);
            }
        } else if remaining < SHORT_FLOOR {
            blocked.push(resets);
        }
    }
    let Some(left) = weekly else {
        return unknown("weekly window not reported");
    };
    if !blocked.is_empty() {
        let at = blocked.iter().flatten().copied().reduce(f64::max);
        return SeatStatus {
            eligible: false,
            weekly: Some(left),
            eligible_at: at,
            note: "below the floor".into(),
        };
    }
    SeatStatus {
        eligible: true,
        weekly: Some(left),
        eligible_at: Some(now),
        note: "ok".into(),
    }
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

fn read_threads(dir: &Path) -> Result<Vec<Value>, String> {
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

fn field<'a>(thread: &'a Value, key: &str) -> &'a str {
    thread[key].as_str().unwrap_or("")
}

/// The thread the owner opened above this one (following openedBy).
fn root_manager<'a>(threads: &'a [Value], mut thread: &'a Value) -> &'a Value {
    let mut seen = std::collections::HashSet::new();
    while let Some(parent) = threads
        .iter()
        .find(|t| !field(thread, "openedBy").is_empty() && field(t, "id") == field(thread, "openedBy"))
    {
        if !seen.insert(field(thread, "id").to_string()) {
            break;
        }
        thread = parent;
    }
    thread
}

/// The manager's persistent auditor on this provider: "<manager> Auditor" or "<project> Auditor", matched ignoring case
/// and spacing; only one the owner made or this manager opened.
fn find_auditor<'a>(threads: &'a [Value], provider: &str, names: &[&str], manager_id: &str) -> Option<&'a Value> {
    names.iter().find_map(|name| {
        let key = squash(name) + "auditor";
        threads.iter().find(|t| {
            field(t, "provider") == provider
                && squash(field(t, "name")) == key
                && (field(t, "openedBy").is_empty() || field(t, "openedBy") == manager_id)
        })
    })
}

fn ledger_entries(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join(LEDGER))
        .map(|text| text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
        .unwrap_or_default()
}

fn append(dir: &Path, entry: &Value) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LEDGER))?;
    writeln!(file, "{entry}")
}

/// The first commit-like word (7 to 40 hexadecimal digits) of a line.
fn commit_in(line: &str) -> Option<String> {
    line.split(|c: char| !c.is_ascii_alphanumeric())
        .find(|w| {
            (7..=40).contains(&w.len())
                && w.bytes().all(|b| b.is_ascii_hexdigit())
                && w.bytes().any(|b| b.is_ascii_digit())
        })
        .map(str::to_lowercase)
}

/// An auditor's message (message_thread from this thread to `to`): its verdict, when it starts with `VERDICT:`, is
/// recorded with the commit its first line names.
pub fn note_verdict(tasks: &Tasks, to: &str, message: &str, now_ms: i64) {
    let Some(first) = message.trim_start().lines().next() else {
        return;
    };
    let Some(rest) = first.trim().strip_prefix("VERDICT:") else {
        return;
    };
    let verdict = rest
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| !c.is_ascii_alphabetic())
        .to_uppercase();
    if verdict != "AUTHORIZE" && verdict != "BLOCK" {
        return;
    }
    let entry = json!({
        "kind": "verdict", "at": now_ms, "auditor": tasks.session_id, "to": to.trim(), "verdict": verdict,
        "head": commit_in(rest),
    });
    let _ = append(&profile(tasks), &entry);
}

/// What the ledger says of a project's audits for a manager: each request with the latest verdict that answered it
/// (from its auditor to the manager, before the next request), oldest first.
fn history(entries: &[Value], threads: &[Value], project: &str, manager: &Value) -> Vec<(Value, Option<Value>)> {
    let requests: Vec<&Value> = entries
        .iter()
        .filter(|e| {
            e["kind"] == "request"
                && squash(field(e, "project")) == squash(project)
                && field(e, "manager") == field(manager, "id")
        })
        .collect();
    let manager_keys = [squash(field(manager, "name")), squash(field(manager, "id"))];
    requests
        .iter()
        .enumerate()
        .map(|(i, request)| {
            let from = request["at"].as_i64().unwrap_or(0);
            let until = requests.get(i + 1).and_then(|r| r["at"].as_i64()).unwrap_or(i64::MAX);
            let verdict = entries
                .iter()
                .rev()
                .find(|e| {
                    let at = e["at"].as_i64().unwrap_or(0);
                    e["kind"] == "verdict"
                        && at >= from
                        && at < until
                        && manager_keys.contains(&squash(field(e, "to")))
                        && threads.iter().any(|t| {
                            field(t, "id") == field(e, "auditor")
                                && field(t, "provider") == field(request, "provider")
                                && squash(field(t, "name")) == squash(field(request, "auditor"))
                        })
                })
                .cloned()
                .map(|mut v| {
                    if v["head"].is_null() {
                        v["head"] = request["head"].clone();
                    }
                    v
                });
            ((*request).clone(), verdict)
        })
        .collect()
}

fn last_authorized(history: &[(Value, Option<Value>)]) -> Option<String> {
    history.iter().rev().find_map(|(_, v)| {
        v.as_ref()
            .filter(|v| v["verdict"] == "AUTHORIZE")
            .and_then(|v| v["head"].as_str())
            .map(str::to_owned)
    })
}

/// The repository's open `audit` issues as brief lines (the auditor rechecks them), or why they could not be read.
fn open_issues(repo_dir: &str) -> Result<String, String> {
    let mut command = std::process::Command::new("gh");
    command
        .args([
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
        ])
        .current_dir(repo_dir)
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = command.output().map_err(|e| format!("gh unavailable: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.trim().lines().last().unwrap_or("gh failed").to_string());
    }
    let issues: Vec<Value> = serde_json::from_slice(&out.stdout).map_err(|e| format!("gh answered no JSON ({e})"))?;
    Ok(issues_text(&issues))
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

/// A UTC time (seconds) as RFC 5545's `YYYYMMDDTHHMMSSZ`.
fn utc_stamp(seconds: f64) -> String {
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
    if !field(me, "openedBy").is_empty() {
        let manager = root_manager(&threads, me);
        return Err(format!(
            "Only manager threads (ones the user opened) deploy and run the audit: hand the verified change to \"{}\" instead.",
            field(manager, "name")
        ));
    }
    let entries = ledger_entries(&dir);
    let past = history(&entries, &threads, project, me);
    if arguments.get("status").and_then(Value::as_bool) == Some(true) {
        let last = past.last();
        return Ok(json!({
            "project": project,
            "request": last.map(|(r, _)| r),
            "verdict": last.and_then(|(_, v)| v.as_ref()),
            "lastAuthorized": last_authorized(&past),
        })
        .to_string());
    }
    let head = text("head").ok_or("Give the head (the commit to ship).")?;
    let brief_file = text("brief_file").ok_or("Give brief_file, the brief's absolute path.")?;
    let brief =
        std::fs::read_to_string(brief_file).map_err(|e| format!("The brief {brief_file} could not be read ({e})."))?;
    let brief = brief.trim();
    let Some(base) = text("base").map(str::to_owned).or_else(|| last_authorized(&past)) else {
        return Err(format!(
            "No authorized audit of {project} is recorded yet: give base, the last deployed commit."
        ));
    };
    let now = now_ms as f64 / 1000.0;
    let reading = quota();
    let providers: Vec<Value> = match &reading {
        Ok(q) => {
            let root = if q.get("quota").is_some() { &q["quota"] } else { q };
            root["providers"].as_array().cloned().unwrap_or_default()
        }
        Err(_) => Vec::new(),
    };
    let statuses: Vec<SeatStatus> = SEATS
        .iter()
        .map(|seat| {
            let mut status = seat_status(providers.iter().find(|p| p["id"] == seat.quota), now);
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
            Some(w) => format!("{} {w:.0}% weekly ({})", seat.label, s.note),
            None => format!("{} ({})", seat.label, s.note),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let record = |decision: &str, seat: Option<&Seat>, auditor: Option<&str>| {
        let entry = json!({
            "kind": "request", "at": now_ms, "manager": tasks.session_id, "managerName": field(me, "name"),
            "project": project, "head": head, "base": base, "decision": decision,
            "auditor": auditor, "provider": seat.map(|s| s.provider), "model": seat.map(|s| s.model),
        });
        append(&dir, &entry).map_err(|e| {
            format!(
                "The audit ledger {} could not be written ({e}).",
                dir.join(LEDGER).display()
            )
        })
    };
    let task_name = format!("Audit {project}");
    let Some(choice) = (0..SEATS.len()).filter(|&i| statuses[i].eligible).max_by(|&a, &b| {
        statuses[a]
            .weekly
            .partial_cmp(&statuses[b].weekly)
            .unwrap_or(std::cmp::Ordering::Equal)
    }) else {
        if tasks.has_pending(&task_name) {
            return Ok(format!(
                "pending: a deferred audit of {project} is already scheduled (task \"{task_name}\") and covers everything \
                 since the last audited deployment. The deployment goes ahead. Seats: {seats_text}."
            ));
        }
        let times: Vec<f64> = statuses.iter().filter_map(|s| s.eligible_at).collect();
        let at = times.iter().copied().reduce(f64::min).unwrap_or(now + RECHECK_SECONDS) + 300.0;
        let stamp = utc_stamp(at);
        let prompt = format!(
            "Run the auditor skill for {project}: audit everything deployed since the last audited deployment {base} with \
             request_audit (project {project}, the current head, a brief whose acceptance criteria cover every deployment \
             since {base}). Fix and ship what it finds in the next deployment, audited normally."
        );
        tasks.call(
            "schedule_task",
            &json!({ "name": task_name, "rrule": format!("DTSTART:{stamp}\nFREQ=DAILY;COUNT=1"), "prompt": prompt }),
        )?;
        record("defer", None, None)?;
        return Ok(format!(
            "defer: no seat may audit now ({seats_text}); the audit is scheduled once at {stamp} (UTC) as the task \
             \"{task_name}\". The deployment goes ahead: record `Audit deferred to {stamp}: quota` in its release notes."
        ));
    };
    let seat = &SEATS[choice];
    let my_name = field(me, "name");
    let issues = match text("repo_dir") {
        Some(repo) => match open_issues(repo) {
            Ok(lines) => format!("\n\n{lines}"),
            Err(why) => format!(" (its open audit issues could not be read: {why})"),
        },
        None => String::new(),
    };
    let issues_note = if issues.starts_with(' ') {
        issues.clone()
    } else {
        String::new()
    };
    let brief = if issues_note.is_empty() {
        format!("{brief}{issues}")
    } else {
        brief.to_string()
    };
    let brief = brief.as_str();
    let ask =
        "\n\nStart your reply's first line with `VERDICT: AUTHORIZE at <commit>` or `VERDICT: BLOCK at <commit>`, \
               naming the exact commit you reviewed: Reframe records it.";
    let body = if brief.chars().count() > MAX_BRIEF {
        format!("Your brief is in {brief_file}: read it in full first and follow it.{ask}")
    } else {
        format!("{brief}{ask}")
    };
    let sent = |post: &mut dyn FnMut(&[u8]) -> bool, request: Value| {
        post(request.to_string().as_bytes())
            .then_some(())
            .ok_or("Reframe's host did not take the request (is Reframe running?).")
    };
    let auditor = find_auditor(&threads, seat.provider, &[my_name, project], &tasks.session_id);
    let reason = format!(
        "{} has {:.0}% weekly left",
        seat.label,
        statuses[choice].weekly.unwrap_or(0.0)
    );
    match auditor {
        None => {
            let name = format!("{my_name} Auditor");
            let prompt = format!(
                "You are {my_name}'s persistent pre-deployment auditor. Later audits arrive as messages and cover only \
                 what changed since the previous audited deployment.\n\n{body}"
            );
            sent(
                &mut *post,
                json!({ "name": name, "prompt": prompt, "provider": seat.provider, "folder": null, "model": seat.model, "effort": EFFORT, "goal": null }),
            )?;
            record("launch", Some(seat), Some(&name))?;
            Ok(format!(
                "launch: \"{name}\" ({} {}, effort {EFFORT}) is being opened with the brief ({reason}; seats: {seats_text}). \
                 Its verdict comes to you as a message; follow-up rounds go to it with message_thread. It is persistent: \
                 do not delete it.{issues_note}",
                seat.provider, seat.model
            ))
        }
        Some(thread) => {
            let name = field(thread, "name").to_string();
            let drifted = field(thread, "model") != seat.model || thread["effort"].as_str().unwrap_or(EFFORT) != EFFORT;
            if drifted {
                sent(
                    &mut *post,
                    json!({ "setModel": name, "model": seat.model, "effort": EFFORT }),
                )?;
            }
            let message = format!(
                "Next audit. Everything up to {base} was already audited (by you, or by the auditor on the other seat): \
                 do not re-audit unchanged code. Audit what changed since {base} and the code it touches or depends on, \
                 and recheck the findings the brief lists as still open.\n\n{body}"
            );
            sent(
                &mut *post,
                json!({ "wake": name, "message": message, "resume": true, "provider": seat.provider }),
            )?;
            record("wake", Some(seat), Some(&name))?;
            Ok(format!(
                "wake: \"{name}\" was given the brief{} ({reason}; seats: {seats_text}). Its verdict comes to you as a \
                 message; follow-up rounds go to it with message_thread.{issues_note}",
                if drifted { format!(" after its model was set to {} at effort {EFFORT}", seat.model) } else { String::new() }
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("reframe-audit-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("tasks")).unwrap();
        dir
    }

    fn window(minutes: f64, remaining: f64, resets: f64) -> Value {
        json!({ "status": "current", "windowMinutes": minutes, "remainingPercent": remaining, "resetsAt": resets })
    }

    fn quota(codex: (f64, f64), claude: (f64, f64)) -> Value {
        json!({ "ok": true, "quota": { "providers": [
            { "id": "codex", "state": "available", "windows": [window(300.0, codex.0, 2000.0), window(10080.0, codex.1, 9000.0)] },
            { "id": "claude", "state": "available", "windows": [window(300.0, claude.0, 3000.0), window(10080.0, claude.1, 8000.0)] },
        ] } })
    }

    #[test]
    fn seats_follow_the_floors() {
        let q = quota((50.0, 75.0), (50.0, 56.0));
        let codex = seat_status(q["quota"]["providers"].get(0), 100.0);
        assert!(codex.eligible);
        assert_eq!(codex.weekly, Some(75.0));
        let low = seat_status(
            Some(
                &json!({ "state": "available", "windows": [window(300.0, 5.0, 2000.0), window(10080.0, 20.0, 9000.0)] }),
            ),
            100.0,
        );
        assert_eq!((low.eligible, low.eligible_at), (false, Some(9000.0)));
        assert!(!seat_status(Some(&json!({ "state": "stale", "windows": [] })), 100.0).eligible);
        assert!(!seat_status(None, 100.0).eligible);
        assert_eq!(utc_stamp(1_797_382_800.0), "20261216T010000Z");
        assert_eq!(
            commit_in(" AUTHORIZE at 183d359889923630976c3198aa5e4d9704ac1911."),
            Some("183d359889923630976c3198aa5e4d9704ac1911".into())
        );
        assert_eq!(commit_in(" BLOCK at deadbeef"), None);
    }

    #[test]
    fn launches_wakes_defers_and_records_verdicts() {
        let dir = temp();
        let threads = |extra: Value| {
            let mut list = vec![json!({ "id": "m1", "name": "Reframe", "provider": "claude", "openedBy": null })];
            if let Value::Array(more) = extra {
                list.extend(more);
            }
            std::fs::write(dir.join("threads.json"), json!({ "threads": list }).to_string()).unwrap();
        };
        threads(json!([{ "id": "w1", "name": "Worker", "provider": "openai", "openedBy": "m1" }]));
        let brief = dir.join("brief.md");
        std::fs::write(&brief, "Audit it.").unwrap();
        let manager = Tasks {
            dir: dir.join("tasks"),
            session_id: "m1".into(),
        };
        let args = json!({ "project": "Reframe", "head": "abc1234", "base": "0001111", "brief_file": brief.to_str().unwrap() });
        let mut posts: Vec<Value> = Vec::new();
        let models = ["gpt-6.3-astra".to_string()];

        // A worker is refused and told its manager.
        let worker = Tasks {
            dir: dir.join("tasks"),
            session_id: "w1".into(),
        };
        let refused = request(
            &worker,
            &args,
            Some(&models),
            &mut || Ok(quota((50.0, 75.0), (50.0, 56.0))),
            &mut |_| true,
            1000,
        )
        .unwrap_err();
        assert!(refused.contains("\"Reframe\""), "{refused}");

        // Launch on the seat with more weekly left.
        let mut post = |b: &[u8]| {
            posts.push(serde_json::from_slice(b).unwrap());
            true
        };
        let out = request(
            &manager,
            &args,
            Some(&models),
            &mut || Ok(quota((50.0, 75.0), (50.0, 56.0))),
            &mut post,
            1000,
        )
        .unwrap();
        assert!(out.starts_with("launch"), "{out}");
        assert_eq!(posts[0]["name"], "Reframe Auditor");
        assert_eq!(
            (
                posts[0]["provider"].as_str(),
                posts[0]["model"].as_str(),
                posts[0]["effort"].as_str()
            ),
            (Some("openai"), Some("gpt-6.3-astra"), Some("high"))
        );
        assert!(posts[0]["prompt"]
            .as_str()
            .unwrap()
            .contains("deployment.\n\nAudit it."));
        assert!(issues_text(&[
            json!({ "number": 7, "title": "T", "labels": [{ "name": "audit" }, { "name": "audit:deferred" }] })
        ])
        .ends_with("- #7 [deferred] T"));

        // The auditor answers: recorded; status reports it and the next audit's base defaults to it.
        threads(
            json!([{ "id": "a1", "name": "Reframe Auditor", "provider": "openai", "model": "gpt-6.3-astra", "effort": "medium", "openedBy": "m1" }]),
        );
        let auditor = Tasks {
            dir: dir.join("tasks"),
            session_id: "a1".into(),
        };
        note_verdict(
            &auditor,
            "Reframe",
            "VERDICT: AUTHORIZE at 183d359889923630976c3198aa5e4d9704ac1911\nCriteria: ...",
            2000,
        );
        note_verdict(&auditor, "Reframe", "Just a note", 2001);
        let status: Value = serde_json::from_str(
            &request(
                &manager,
                &json!({ "project": "reframe", "status": true }),
                None,
                &mut || Err("unused".into()),
                &mut |_| true,
                2500,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(status["verdict"]["verdict"], "AUTHORIZE");
        assert_eq!(status["lastAuthorized"], "183d359889923630976c3198aa5e4d9704ac1911");

        // Wake: the existing auditor, its effort fixed first, base from the ledger.
        posts.clear();
        let mut post = |b: &[u8]| {
            posts.push(serde_json::from_slice(b).unwrap());
            true
        };
        let next = json!({ "project": "Reframe", "head": "def5678", "brief_file": brief.to_str().unwrap() });
        let out = request(
            &manager,
            &next,
            Some(&models),
            &mut || Ok(quota((50.0, 75.0), (50.0, 56.0))),
            &mut post,
            3000,
        )
        .unwrap();
        assert!(out.starts_with("wake"), "{out}");
        assert_eq!(posts[0]["setModel"], "Reframe Auditor");
        assert_eq!(posts[1]["wake"], "Reframe Auditor");
        let ledger = ledger_entries(&dir);
        assert_eq!(
            ledger.last().unwrap()["base"],
            "183d359889923630976c3198aa5e4d9704ac1911"
        );

        // No eligible seat: scheduled once at the earliest reset, then pending.
        let out = request(
            &manager,
            &next,
            Some(&models),
            &mut || Ok(quota((50.0, 20.0), (50.0, 10.0))),
            &mut |_| true,
            4000,
        )
        .unwrap();
        assert!(out.starts_with("defer"), "{out}");
        let out = request(
            &manager,
            &next,
            Some(&models),
            &mut || Ok(quota((50.0, 20.0), (50.0, 10.0))),
            &mut |_| true,
            5000,
        )
        .unwrap();
        assert!(out.starts_with("pending"), "{out}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
