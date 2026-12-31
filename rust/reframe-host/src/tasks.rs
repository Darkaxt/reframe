//! Scheduled tasks, the thread tools' side (threads.rs): a thread asked by the user to do something on a schedule
//! saves it as `<tasks dir>/<id>/automation.toml`, in the format of Codex's automations (`version`, `id`, `kind`,
//! `name`, `prompt`, `status`, `rrule`, `target_thread_id`, `notification_policy`, `created_at`, `updated_at`), the
//! target being the thread that saved it. Reframe's shell watches the folder, works out when each task is due and
//! types its prompt into the thread at that time (resuming the thread first when it has ended). Here the tasks are
//! only saved, listed, changed and deleted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const FILE: &str = "automation.toml";
const MAX_PROMPT: usize = 19_000;
const NOTIFY: [&str; 3] = ["important", "all", "failed_runs_only"];
/// The effort levels the shell accepts for a new thread (NewSession.EffortLevels).
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// A task file's keys and values (strings, integers and booleans; Codex writes nothing else), in file order kept
/// by key name so that keys this side does not know survive a change.
pub type Fields = BTreeMap<String, Field>;

#[derive(Debug, Clone, PartialEq)]
pub enum Field {
    Text(String),
    Int(i64),
    Bool(bool),
    /// An array of strings (`watch`, a command's argv).
    List(Vec<String>),
}

impl Field {
    fn text(&self) -> Option<&str> {
        match self {
            Field::Text(s) => Some(s),
            _ => None,
        }
    }

    fn list(&self) -> Option<&[String]> {
        match self {
            Field::List(l) => Some(l),
            _ => None,
        }
    }
}

/// An inline array of strings, `["a", "b"]` (a trailing comma allowed); None for anything else.
fn parse_list(value: &str) -> Option<Vec<String>> {
    let inner = value.strip_prefix('[')?.strip_suffix(']')?;
    let mut items = Vec::new();
    let mut rest = inner.trim_start();
    while !rest.is_empty() {
        let body = rest.strip_prefix('"')?;
        let mut end = None;
        let mut escaped = false;
        for (i, c) in body.char_indices() {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                end = Some(i);
                break;
            }
        }
        let end = end?;
        items.push(unescape(&body[..end])?);
        rest = body[end + 1..].trim_start();
        if let Some(after) = rest.strip_prefix(',') {
            rest = after.trim_start();
        } else if !rest.is_empty() {
            return None;
        }
    }
    Some(items)
}

/// Reads the flat `key = value` TOML Codex and reframe write; None when a line is not one of those.
pub fn parse(text: &str) -> Option<Fields> {
    let mut fields = Fields::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=')?;
        let key = key.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            return None;
        }
        let value = value.trim();
        let field = if value.starts_with('[') {
            Field::List(parse_list(value)?)
        } else if let Some(inner) = value.strip_prefix('"') {
            Field::Text(unescape(inner.strip_suffix('"')?)?)
        } else if value == "true" || value == "false" {
            Field::Bool(value == "true")
        } else {
            Field::Int(value.parse().ok()?)
        };
        fields.insert(key.to_owned(), field);
    }
    Some(fields)
}

fn unescape(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'u' => {
                let code: String = chars.by_ref().take(4).collect();
                out.push(char::from_u32(u32::from_str_radix(&code, 16).ok()?)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// The file's text: Codex's keys first in its order, then any others.
pub fn write(fields: &Fields) -> String {
    const ORDER: [&str; 11] = [
        "version",
        "id",
        "kind",
        "name",
        "prompt",
        "status",
        "rrule",
        "target_thread_id",
        "notification_policy",
        "created_at",
        "updated_at",
    ];
    let mut out = String::new();
    let keys = ORDER
        .iter()
        .map(|k| k.to_string())
        .filter(|k| fields.contains_key(k))
        .chain(fields.keys().filter(|k| !ORDER.contains(&k.as_str())).cloned());
    for key in keys {
        let value = match &fields[&key] {
            Field::Text(s) => format!("\"{}\"", escape(s)),
            Field::Int(n) => n.to_string(),
            Field::Bool(b) => b.to_string(),
            Field::List(l) => format!(
                "[{}]",
                l.iter()
                    .map(|s| format!("\"{}\"", escape(s)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        out.push_str(&format!("{key} = {value}\n"));
    }
    out
}

/// What is wrong with a recurrence rule (RFC 5545, the part reframe's scheduler follows), or None. An optional
/// `DTSTART[;TZID=zone]:YYYYMMDDTHHMMSS` line may come first, then the rule, with or without `RRULE:`.
pub fn rule_problem(rule: &str) -> Option<String> {
    let mut lines: Vec<&str> = rule.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.first().is_some_and(|l| l.starts_with("DTSTART")) {
        let start = lines.remove(0);
        let value = start.rsplit(':').next().unwrap_or("");
        let digits = value.trim_end_matches('Z').replace('T', "");
        if value == start || digits.len() != 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Some("DTSTART must look like DTSTART;TZID=Europe/Bucharest:20270301T170000.".into());
        }
    }
    let [rule] = lines.as_slice() else {
        return Some("Give one rule, for example FREQ=WEEKLY;BYDAY=MO;BYHOUR=9;BYMINUTE=15.".into());
    };
    let rule = rule.strip_prefix("RRULE:").unwrap_or(rule);
    let mut freq = None;
    for part in rule.split(';').filter(|p| !p.is_empty()) {
        let Some((key, value)) = part.split_once('=') else {
            return Some(format!("{part} is not KEY=VALUE."));
        };
        let numbers = |min: i64, max: i64| {
            value
                .split(',')
                .all(|n| n.parse::<i64>().is_ok_and(|n| (min..=max).contains(&n)))
        };
        let ok = match key {
            "FREQ" => {
                freq = Some(value);
                ["MINUTELY", "HOURLY", "DAILY", "WEEKLY", "MONTHLY"].contains(&value)
            }
            "INTERVAL" => !value.contains(',') && numbers(1, 1000),
            "COUNT" => !value.contains(',') && numbers(1, 100_000),
            "BYHOUR" => numbers(0, 23),
            "BYMINUTE" | "BYSECOND" => numbers(0, 59),
            "BYMONTHDAY" => numbers(1, 31),
            "BYDAY" => value.split(',').all(|d| ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].contains(&d)),
            "WKST" => value == "MO",
            "UNTIL" => {
                let digits = value.trim_end_matches('Z').replace('T', "");
                (digits.len() == 8 || digits.len() == 14) && digits.bytes().all(|b| b.is_ascii_digit())
            }
            _ => return Some(format!("{key} is not supported (FREQ, INTERVAL, COUNT, UNTIL, BYDAY, BYMONTHDAY, BYHOUR, BYMINUTE, BYSECOND are).")),
        };
        if !ok {
            return Some(format!("{part} has a value out of range."));
        }
    }
    match freq {
        None => Some("FREQ is required (MINUTELY, HOURLY, DAILY, WEEKLY or MONTHLY).".into()),
        Some("MINUTELY")
            if !rule.split(';').any(|p| {
                p.strip_prefix("INTERVAL=")
                    .and_then(|n| n.parse::<u32>().ok())
                    .is_some_and(|n| n >= 5)
            }) =>
        {
            Some("A MINUTELY rule needs INTERVAL=5 or more.".into())
        }
        _ => None,
    }
}

/// A folder name for a task called `name`, not taken yet in `dir`.
fn new_id(dir: &Path, name: &str) -> String {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 60 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    let slug = if slug.is_empty() { "task" } else { slug };
    (1..)
        .map(|n| if n == 1 { slug.to_owned() } else { format!("{slug}-{n}") })
        .find(|id| !dir.join(id).exists())
        .unwrap_or_default()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 80 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn save(dir: &Path, fields: &Fields) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let file = dir.join(FILE);
    let temp = dir.join(format!("{FILE}.tmp"));
    std::fs::write(&temp, write(fields))?;
    std::fs::rename(&temp, &file)
}

fn load(dir: &Path) -> Option<Fields> {
    parse(&std::fs::read_to_string(dir.join(FILE)).ok()?)
}

/// An active task owned by this thread whose prompt names the stage issue.
pub(crate) fn stage_task(dir: &Path, owner: &str, issue: &str, url: &str) -> Option<String> {
    let mut tasks: Vec<_> = std::fs::read_dir(dir).ok()?.filter_map(Result::ok).collect();
    tasks.sort_by_key(|entry| entry.file_name());
    tasks.into_iter().find_map(|entry| {
        let fields = load(&entry.path())?;
        let get = |key| fields.get(key).and_then(Field::text).unwrap_or_default();
        let prompt = get("prompt").to_ascii_lowercase();
        let names = |needle: &str| {
            !needle.is_empty()
                && prompt
                    .match_indices(needle.to_ascii_lowercase().as_str())
                    .any(|(start, hit)| {
                        !prompt[..start]
                            .chars()
                            .next_back()
                            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
                            && !prompt[start + hit.len()..].starts_with(|c: char| c.is_ascii_alphanumeric())
                    })
        };
        if get("target_thread_id") == owner && get("status") == "ACTIVE" && (names(issue) || names(url)) {
            entry.file_name().into_string().ok()
        } else {
            None
        }
    })
}

/// The tools: `schedule_task`, `list_tasks`, `update_task`, `delete_task`.
pub struct Tasks {
    pub dir: PathBuf,
    /// The reframe session that calls them (the target of the tasks it saves).
    pub session_id: String,
}

pub const NAMES: [&str; 4] = ["schedule_task", "list_tasks", "update_task", "delete_task"];

pub fn tools() -> Vec<Value> {
    let rule = "When it runs: an RFC 5545 recurrence rule in local time, e.g. FREQ=DAILY;BYHOUR=9;BYMINUTE=0, \
        FREQ=WEEKLY;BYDAY=MO,TH;BYHOUR=17;BYMINUTE=30, FREQ=HOURLY;INTERVAL=6, FREQ=DAILY;BYHOUR=10;BYMINUTE=0;COUNT=8 \
        (stops after 8 runs). FREQ is MINUTELY (INTERVAL 5 or more), HOURLY, DAILY, WEEKLY or MONTHLY.";
    let watch = "Optional: make this a watch. Reframe runs this command (argv array, no shell; a bare bash or sh is Git's bash; in this thread's folder, \
        60 s timeout) on the schedule. Its stdout is one item per line, keyed by the line's first word; only new or \
        changed items wake this thread (the prompt, if any, follows them as an instruction), removed items never do, and \
        the first run is a baseline that wakes nothing (unless watch_baseline is none). A non-zero exit is a source error: no wake, and the schedule \
        backs off until it succeeds again. Give watch or watch_source, not both. Reframe does the watching: the command \
        only prints what is there now (one run, no loop, sleep, state file or background process), so prefer a \
        built-in watch_source, else one existing command such as gh, git ls-remote or curl.";
    let source = "Optional: a built-in watch (as watch, run through the gh CLI, which must be logged in): \
        github-issues:OWNER/REPO or github-prs:OWNER/REPO, optionally ?label=L&author=A&state=open|closed|all \
        (default open), one item per issue or PR keyed by #number; a new comment or edit changes it, unless new=only \
        (only new ones wake). github-file:OWNER/REPO/PATH[@REF]: wakes when the file changes. Example, wake me when \
        someone opens an issue in owner/repo: watch_source github-issues:owner/repo?new=only. \
        github-releases:OWNER/REPO[?stable=only&match=REGEX&after=TAG]: one item per release (drafts never); stable=only \
        drops prereleases and -dev/-alpha/-beta/-rc/-pre/-nightly/-snapshot tags; after=TAG keeps releases published after \
        it. github-commits:OWNER/REPO[@BRANCH]: wakes when the branch head moves. github-tags:OWNER/REPO[?stable=only&match=REGEX]. \
        Any source takes baseline=none (implied by after): the first run wakes with everything it finds. Example, track a \
        fork's upstream stable releases: watch_source github-releases:owner/repo?stable=only&after=<your current base tag>.";
    let new_chat = "Start each run in a new thread instead of this one (default false). Use it for monitoring and \
        maintenance tasks (upstream syncs, watches, daily checks): a run in this thread resumes it every time, even when \
        nothing changed. The prompt must be complete on its own, since the run gets a fresh thread (a child of this one) \
        with just that prompt instead of this thread's whole context, which is cheaper. It reports back to this thread \
        with message_thread (without wake, the report waits for this thread's next start) and is deleted a few minutes \
        after its run.";
    let model =
        "Optional, new_chat only: the model for the runs' threads (e.g. a cheaper one); without it they use this \
        thread's model. An empty string removes it.";
    let effort =
        "Optional, new_chat only: the reasoning effort for the runs' threads (low, medium, high, xhigh or max); \
        without it they use this thread's effort. An empty string removes it.";
    let baseline = "Optional, for watch: none makes the first run wake with all its items instead of recording them \
        silently (an empty string removes it).";
    let efforts: Vec<&str> = EFFORTS.iter().copied().chain([""]).collect();
    vec![
        json!({
            "name": "schedule_task",
            "description": "Schedule a task for this thread, as the user asks for one (\"check X every Monday\", \"remind me \
                tomorrow at 9\"): at each run Reframe types the prompt into this thread, resuming it first if it has ended, \
                or (new_chat) starts a new thread with it in this thread's folder. Runs missed while Reframe was closed run \
                once when it opens again.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "A short name for the task." },
                    "prompt": { "type": "string", "description": "What to do at each run, complete on its own (the run may come days later): the goal, where to look, when to stay quiet and when to tell the user." },
                    "rrule": { "type": "string", "description": rule },
                    "new_chat": { "type": "boolean", "description": new_chat },
                    "model": { "type": "string", "description": model },
                    "effort": { "type": "string", "enum": efforts, "description": effort },
                    "notify": { "type": "string", "enum": NOTIFY, "description": "Notifications Reframe shows for runs: important (default: runs that could not be delivered), all, or failed_runs_only." },
                    "watch": { "type": "array", "items": { "type": "string" }, "description": watch },
                    "watch_source": { "type": "string", "description": source },
                    "watch_baseline": { "type": "string", "enum": ["none", ""], "description": baseline },
                },
                "required": ["name", "rrule"],
            },
        }),
        json!({
            "name": "list_tasks",
            "description": "List the scheduled tasks of this thread (all: every thread's), with their ids, rules and status.",
            "inputSchema": { "type": "object", "properties": { "all": { "type": "boolean" } } },
        }),
        json!({
            "name": "update_task",
            "description": "Change a scheduled task (by id, from list_tasks): its name, prompt, rule, watch, watch_source or watch_baseline (an empty array or string removes it; setting one removes the other), status (PAUSED stops its runs, ACTIVE starts them again), new_chat (true runs it in a new child thread, false in this thread, which removes model and effort), or model and effort for new_chat runs (an empty string removes them).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" },
                    "prompt": { "type": "string" },
                    "rrule": { "type": "string", "description": rule },
                    "status": { "type": "string", "enum": ["ACTIVE", "PAUSED"] },
                    "new_chat": { "type": "boolean", "description": new_chat },
                    "model": { "type": "string", "description": model },
                    "effort": { "type": "string", "enum": efforts, "description": effort },
                    "notify": { "type": "string", "enum": NOTIFY },
                    "watch": { "type": "array", "items": { "type": "string" }, "description": watch },
                    "watch_source": { "type": "string", "description": source },
                    "watch_baseline": { "type": "string", "enum": ["none", ""], "description": baseline },
                },
                "required": ["id"],
            },
        }),
        json!({
            "name": "delete_task",
            "description": "Delete a scheduled task (by id, from list_tasks) once it is no longer needed.",
            "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] },
        }),
    ]
}

/// The short guide the server gives the threads with its tools (MCP `instructions`).
pub const INSTRUCTIONS: &str = "Reframe runs scheduled tasks for its threads, like Codex automations. When the user asks \
    for something to happen later or repeatedly, save it with schedule_task instead of waiting or looping: Reframe types \
    the prompt into this thread at each run (resuming the thread if it has ended) and keeps the schedule while the thread \
    is closed. Write the prompt so it stands on its own, does the same thing each time, stays quiet when nothing \
    changed, and says when to tell the user. A message starting with \"[Reframe scheduled task: ...]\" is such a run: do \
    it, then go back to what you were doing. To wake on a change (a new release, issue, commit or file) instead of on \
    every run, give the task a watch_source or watch: Reframe runs the check and keeps its state, so never write a \
    monitoring loop, poller or Monitor for it. update_task turns an existing task into a watch, or back, in place. \
    Pause or delete tasks that are no longer needed (list_tasks, update_task, delete_task).";

impl Tasks {
    /// Whether this thread has an active task called `name` with runs left (its COUNT not used up in runs.json).
    pub fn has_pending(&self, name: &str) -> bool {
        std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| {
                let Some(fields) = load(&entry.path()) else {
                    return false;
                };
                let get = |k: &str| fields.get(k).and_then(Field::text).unwrap_or("");
                if get("name") != name || get("status") != "ACTIVE" || get("target_thread_id") != self.session_id {
                    return false;
                }
                let count = get("rrule")
                    .split(['\n', ';'])
                    .find_map(|part| part.trim().strip_prefix("COUNT=")?.parse::<u64>().ok());
                let runs = std::fs::read_to_string(entry.path().join("runs.json"))
                    .ok()
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                    .unwrap_or(Value::Null);
                // A one-shot that ran (even when the run failed and its count went back) is not pending any more.
                let ran = !runs["lastRunAt"].is_null() && count == Some(1);
                !ran && !count.is_some_and(|count| runs["runs"].as_u64().unwrap_or(0) >= count)
            })
    }

    pub fn call(&self, tool: &str, arguments: &Value) -> Result<String, String> {
        let text = |key: &str| {
            arguments
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        unknown_arguments(tool, arguments)?;
        match tool {
            "schedule_task" => {
                let watch = watch_of(arguments)?;
                let source = source_of(arguments)?;
                let baseline = baseline_of(arguments)?;
                if watch.as_ref().is_some_and(Vec::is_empty) {
                    return Err("watch needs a command: a non-empty array whose first item is the program.".into());
                }
                if source.as_deref() == Some("") {
                    return Err("watch_source is empty.".into());
                }
                if watch.is_some() && source.is_some() {
                    return Err("Give watch or watch_source, not both.".into());
                }
                let prompt = text("prompt").unwrap_or("");
                let (Some(name), Some(rule)) = (text("name"), text("rrule")) else {
                    return Err("Give the task a name, a prompt and an rrule.".into());
                };
                if prompt.is_empty() && watch.is_none() && source.is_none() {
                    return Err("Give the task a name, a prompt and an rrule.".into());
                }
                check_prompt(prompt)?;
                if let Some(problem) = rule_problem(rule) {
                    return Err(problem);
                }
                let notify = notify_of(text("notify"))?.unwrap_or("important");
                let new_chat = arguments.get("new_chat").and_then(Value::as_bool).unwrap_or(false);
                let model = model_of(arguments)?;
                let effort = effort_of(arguments)?;
                if !new_chat && (model.is_some_and(|m| !m.is_empty()) || effort.is_some_and(|e| !e.is_empty())) {
                    return Err(NOT_NEW_CHAT.into());
                }
                std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
                let id = new_id(&self.dir, name);
                let now = now_ms();
                let mut fields = Fields::new();
                fields.insert("version".into(), Field::Int(1));
                fields.insert("id".into(), Field::Text(id.clone()));
                fields.insert(
                    "kind".into(),
                    Field::Text(if new_chat { "new_chat" } else { "heartbeat" }.into()),
                );
                fields.insert("name".into(), Field::Text(name.into()));
                fields.insert("prompt".into(), Field::Text(prompt.into()));
                fields.insert("status".into(), Field::Text("ACTIVE".into()));
                fields.insert("rrule".into(), Field::Text(rule.into()));
                fields.insert("target_thread_id".into(), Field::Text(self.session_id.clone()));
                fields.insert("notification_policy".into(), Field::Text(notify.into()));
                fields.insert("created_at".into(), Field::Int(now));
                fields.insert("updated_at".into(), Field::Int(now));
                if let Some(argv) = watch {
                    fields.insert("watch".into(), Field::List(argv));
                }
                if let Some(source) = source {
                    fields.insert("watch_source".into(), Field::Text(source));
                }
                if baseline == Some("none") {
                    fields.insert("watch_baseline".into(), Field::Text("none".into()));
                }
                if let Some(model) = model.filter(|m| !m.is_empty()) {
                    fields.insert("model".into(), Field::Text(model.into()));
                }
                if let Some(effort) = effort.filter(|e| !e.is_empty()) {
                    fields.insert("effort".into(), Field::Text(effort.into()));
                }
                save(&self.dir.join(&id), &fields).map_err(|e| e.to_string())?;
                Ok(format!(
                    "Scheduled \"{name}\" (id {id}, {rule}). Reframe shows it under Tasks in the top bar; it runs while \
                     Reframe is open, and a run missed while it was closed runs once when it opens."
                ))
            }
            "list_tasks" => {
                let all = arguments.get("all").and_then(Value::as_bool).unwrap_or(false);
                let mut tasks: Vec<Value> = std::fs::read_dir(&self.dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter_map(|entry| load(&entry.path()))
                    .filter(|f| {
                        all || f.get("target_thread_id").and_then(Field::text) == Some(self.session_id.as_str())
                    })
                    .map(|f| {
                        let get = |k: &str| f.get(k).and_then(Field::text).unwrap_or("");
                        let mut task = json!({ "id": get("id"), "name": get("name"), "status": get("status"), "rrule": get("rrule"),
                            "kind": get("kind"), "prompt": get("prompt") });
                        if let Some(argv) = f.get("watch").and_then(Field::list).filter(|l| !l.is_empty()) {
                            task["watch"] = json!(argv);
                        }
                        if !get("watch_source").is_empty() {
                            task["watch_source"] = json!(get("watch_source"));
                        }
                        if !get("watch_baseline").is_empty() {
                            task["watch_baseline"] = json!(get("watch_baseline"));
                        }
                        for key in ["model", "effort"] {
                            if !get(key).is_empty() {
                                task[key] = json!(get(key));
                            }
                        }
                        task
                    })
                    .collect();
                tasks.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
                Ok(if tasks.is_empty() {
                    "No scheduled tasks.".into()
                } else {
                    Value::Array(tasks).to_string()
                })
            }
            "update_task" | "delete_task" => {
                let Some(id) = text("id").filter(|id| valid_id(id)) else {
                    return Err("Give the task's id (list_tasks shows it).".into());
                };
                let dir = self.dir.join(id);
                let Some(mut fields) = load(&dir) else {
                    return Err(format!("There is no task {id}."));
                };
                if fields.get("target_thread_id").and_then(Field::text) != Some(self.session_id.as_str()) {
                    return Err(format!(
                        "The task {id} belongs to another thread: only that thread changes or deletes it (the user can, under Tasks)."
                    ));
                }
                if tool == "delete_task" {
                    std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
                    return Ok(format!("Deleted the task {id}."));
                }
                if let Some(name) = text("name") {
                    fields.insert("name".into(), Field::Text(name.into()));
                }
                if let Some(prompt) = text("prompt") {
                    check_prompt(prompt)?;
                    fields.insert("prompt".into(), Field::Text(prompt.into()));
                }
                if let Some(rule) = text("rrule") {
                    if let Some(problem) = rule_problem(rule) {
                        return Err(problem);
                    }
                    fields.insert("rrule".into(), Field::Text(rule.into()));
                }
                match text("status") {
                    Some(s @ ("ACTIVE" | "PAUSED")) => {
                        fields.insert("status".into(), Field::Text(s.into()));
                    }
                    Some(_) => return Err("status is ACTIVE or PAUSED.".into()),
                    None => {}
                }
                if let Some(notify) = notify_of(text("notify"))? {
                    fields.insert("notification_policy".into(), Field::Text(notify.into()));
                }
                let model = model_of(arguments)?;
                let effort = effort_of(arguments)?;
                match arguments.get("new_chat").filter(|v| !v.is_null()) {
                    Some(Value::Bool(true)) => {
                        fields.insert("kind".into(), Field::Text("new_chat".into()));
                    }
                    Some(Value::Bool(false)) => {
                        fields.insert("kind".into(), Field::Text("heartbeat".into()));
                        fields.remove("model");
                        fields.remove("effort");
                    }
                    Some(_) => return Err("new_chat is true or false.".into()),
                    None => {}
                }
                let is_new_chat = fields.get("kind").and_then(Field::text) == Some("new_chat");
                for (key, value) in [("model", model), ("effort", effort)] {
                    match value {
                        Some("") => {
                            fields.remove(key);
                        }
                        Some(v) if is_new_chat => {
                            fields.insert(key.into(), Field::Text(v.into()));
                        }
                        Some(_) => return Err(NOT_NEW_CHAT.into()),
                        None => {}
                    }
                }
                let watch = watch_of(arguments)?;
                let source = source_of(arguments)?;
                match baseline_of(arguments)? {
                    Some("") => {
                        fields.remove("watch_baseline");
                    }
                    Some(b) => {
                        fields.insert("watch_baseline".into(), Field::Text(b.into()));
                    }
                    None => {}
                }
                if watch.as_ref().is_some_and(|w| !w.is_empty()) && source.as_ref().is_some_and(|s| !s.is_empty()) {
                    return Err("Give watch or watch_source, not both.".into());
                }
                match watch {
                    Some(argv) if argv.is_empty() => {
                        fields.remove("watch");
                    }
                    Some(argv) => {
                        fields.remove("watch_source");
                        fields.insert("watch".into(), Field::List(argv));
                    }
                    None => {}
                }
                match source {
                    Some(s) if s.is_empty() => {
                        fields.remove("watch_source");
                    }
                    Some(s) => {
                        fields.remove("watch");
                        fields.insert("watch_source".into(), Field::Text(s));
                    }
                    None => {}
                }
                let watches = fields.get("watch").and_then(Field::list).is_some_and(|l| !l.is_empty())
                    || fields
                        .get("watch_source")
                        .and_then(Field::text)
                        .is_some_and(|s| !s.is_empty());
                if !watches
                    && fields
                        .get("prompt")
                        .and_then(Field::text)
                        .unwrap_or("")
                        .trim()
                        .is_empty()
                {
                    return Err("A task without a watch needs a prompt.".into());
                }
                fields.insert("updated_at".into(), Field::Int(now_ms()));
                save(&dir, &fields).map_err(|e| e.to_string())?;
                Ok(format!("Updated the task {id}."))
            }
            _ => Err("Unknown tool.".into()),
        }
    }
}

const NOT_NEW_CHAT: &str =
    "model and effort only apply to new_chat tasks: set new_chat to true to run the task in a new thread.";

/// The `model` argument: None when absent, "" to remove it, else the trimmed model name (no whitespace inside).
/// Refuses arguments the tool's schema does not name: a thread whose client knows a newer or older Reframe's tools
/// would otherwise be told "Updated" while what it asked for was ignored.
fn unknown_arguments(tool: &str, arguments: &Value) -> Result<(), String> {
    let Some(given) = arguments.as_object() else {
        return Ok(());
    };
    let tools = tools();
    let Some(known) = tools
        .iter()
        .find(|t| t["name"] == tool)
        .and_then(|t| t["inputSchema"]["properties"].as_object())
    else {
        return Ok(());
    };
    let unknown: Vec<&str> = given
        .keys()
        .map(String::as_str)
        .filter(|key| !known.contains_key(*key))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = known.keys().map(String::as_str).collect();
    Err(format!(
        "{tool} does not take {}; nothing was changed. It takes: {}.",
        unknown.join(", "),
        names.join(", ")
    ))
}

fn model_of(arguments: &Value) -> Result<Option<&str>, String> {
    let Some(value) = arguments.get("model").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let model = value.as_str().ok_or("model is a string.")?.trim();
    if model.chars().any(char::is_whitespace) {
        return Err("model is one model name, without spaces (e.g. sonnet or claude-haiku-4-5).".into());
    }
    Ok(Some(model))
}

/// The `effort` argument: None when absent, "" to remove it, else one of EFFORTS.
fn effort_of(arguments: &Value) -> Result<Option<&str>, String> {
    let Some(value) = arguments.get("effort").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    match value.as_str().map(str::trim) {
        Some(e) if e.is_empty() || EFFORTS.contains(&e) => Ok(Some(e)),
        _ => Err(format!(
            "effort is one of {} (or \"\" to remove it).",
            EFFORTS.join(", ")
        )),
    }
}

fn check_prompt(prompt: &str) -> Result<(), String> {
    if prompt.chars().count() > MAX_PROMPT {
        return Err("The prompt is too long; put the details in a file and point to it.".into());
    }
    Ok(())
}

/// The `watch` argument: None when absent (or null), an empty Vec for `[]` (update_task removes the watch), else the
/// argv, whose first item must be a program.
fn watch_of(arguments: &Value) -> Result<Option<Vec<String>>, String> {
    let bad = || "watch is an array of strings (the command's argv), its first item the program.".to_string();
    let Some(value) = arguments.get("watch").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let items = value.as_array().ok_or_else(bad)?;
    let argv = items
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(bad)?;
    if argv.first().is_some_and(|p| p.trim().is_empty()) {
        return Err(bad());
    }
    Ok(Some(argv))
}

/// The `watch_source` argument: None when absent, "" to remove it, else a valid source (source_problem).
fn source_of(arguments: &Value) -> Result<Option<String>, String> {
    let Some(value) = arguments.get("watch_source").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let source = value.as_str().ok_or("watch_source is a string.")?.trim();
    if source.is_empty() {
        return Ok(Some(String::new()));
    }
    if let Some(problem) = source_problem(source) {
        return Err(problem);
    }
    Ok(Some(source.to_owned()))
}

/// The `watch_baseline` argument: None when absent, "" to remove it, else "none".
fn baseline_of(arguments: &Value) -> Result<Option<&str>, String> {
    let Some(value) = arguments.get("watch_baseline").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    match value.as_str().map(str::trim) {
        Some(b @ ("" | "none")) => Ok(Some(b)),
        _ => Err("watch_baseline is \"none\" (or \"\" to remove it).".into()),
    }
}

fn name_ok(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

fn ref_ok(r: &str) -> bool {
    !r.is_empty()
        && !r.starts_with('-')
        && !r.contains("..")
        && r.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
}

/// The parameters a source kind takes after `?`.
fn params_of(kind: &str) -> &'static [&'static str] {
    match kind {
        "github-issues" | "github-prs" => &["label", "author", "state", "new", "baseline"],
        "github-releases" => &["stable", "match", "after", "baseline"],
        "github-tags" => &["stable", "match", "baseline"],
        _ => &["baseline"],
    }
}

/// What is wrong with a built-in watch source (as the shell's WatchSources.Parse checks it), or None. A match regex is
/// only checked for its length and characters here; the shell also compiles it.
pub fn source_problem(source: &str) -> Option<String> {
    let usage = "watch_source is github-issues:OWNER/REPO[?label=L&author=A&state=open|closed|all&new=only], \
                 github-prs:OWNER/REPO[?...], github-file:OWNER/REPO/PATH[@REF], \
                 github-releases:OWNER/REPO[?stable=only&match=REGEX&after=TAG], github-commits:OWNER/REPO[@BRANCH] \
                 or github-tags:OWNER/REPO[?stable=only&match=REGEX]; any of them also takes baseline=none.";
    if source
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '\'' || c == '`')
    {
        return Some("watch_source has no spaces or quotes.".into());
    }
    let Some((kind, rest)) = source.split_once(':') else {
        return Some(usage.into());
    };
    if ![
        "github-issues",
        "github-prs",
        "github-file",
        "github-releases",
        "github-commits",
        "github-tags",
    ]
    .contains(&kind)
    {
        return Some(usage.into());
    }
    let (place, query) = rest.split_once('?').unwrap_or((rest, ""));
    let allowed = params_of(kind);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let Some((key, value)) = pair.split_once('=') else {
            return Some(format!("{pair} is not key=value. {usage}"));
        };
        if !allowed.contains(&key) {
            return Some(format!(
                "{key} is not a parameter of {kind} ({}). {usage}",
                allowed.join(", ")
            ));
        }
        let ok = match key {
            "label" => !value.is_empty() && !value.starts_with('-'),
            "author" | "after" => name_ok(value),
            "state" => ["open", "closed", "all"].contains(&value),
            "new" | "stable" => value == "only",
            "baseline" => value == "none",
            "match" => !value.is_empty() && value.chars().count() <= 200,
            _ => false,
        };
        if !ok {
            return Some(format!("{pair} has a value that is not allowed."));
        }
    }
    let (repo, reference) = match kind {
        "github-file" => match place.rsplit_once('@') {
            Some((p, r)) => (p, Some(r)),
            None => (place, None),
        },
        "github-commits" => match place.split_once('@') {
            Some((p, r)) => (p, Some(r)),
            None => (place, None),
        },
        _ => (place, None),
    };
    let parts: Vec<&str> = repo.split('/').collect();
    let count_ok = if kind == "github-file" {
        parts.len() >= 3
    } else {
        parts.len() == 2
    };
    let ok = count_ok && parts.iter().all(|p| name_ok(p)) && reference.is_none_or(ref_ok);
    if ok {
        None
    } else {
        Some(usage.into())
    }
}

fn notify_of(value: Option<&str>) -> Result<Option<&str>, String> {
    match value {
        None => Ok(None),
        Some(v) if NOTIFY.contains(&v) => Ok(Some(v)),
        Some(_) => Err("notify is important, all or failed_runs_only.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reframe-tasks-{}-{}", std::process::id(), now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn reads_and_writes_codex_files() {
        let text = "version = 1\nid = \"watch\"\nkind = \"heartbeat\"\nname = \"Watch \\\"it\\\"\"\nprompt = \"a\\nb \\u00e9\"\nstatus = \"ACTIVE\"\nrrule = \"DTSTART;TZID=Europe/Bucharest:20270301T170000\\nRRULE:FREQ=WEEKLY;BYDAY=MO\"\ntarget_thread_id = \"01a\"\ncreated_at = 1794783674280\nupdated_at = 1794783674280\nextra = true\n";
        let fields = parse(text).unwrap();
        assert_eq!(fields["name"], Field::Text("Watch \"it\"".into()));
        assert_eq!(fields["prompt"], Field::Text("a\nb é".into()));
        assert_eq!(fields["extra"], Field::Bool(true));
        assert_eq!(parse(&write(&fields)).unwrap(), fields);
        assert!(write(&fields).starts_with("version = 1\nid = \"watch\"\n"));
        assert_eq!(parse("not toml"), None);
        let watched = parse("id = \"w\"\nwatch = [\"bash\", \"D:/a b/\\\"x\\\".sh\",]\n").unwrap();
        assert_eq!(
            watched["watch"],
            Field::List(vec!["bash".into(), "D:/a b/\"x\".sh".into()])
        );
        assert!(write(&watched).contains("watch = [\"bash\", \"D:/a b/\\\"x\\\".sh\"]\n"));
        assert_eq!(parse(&write(&watched)).unwrap(), watched);
        assert_eq!(parse("watch = []").unwrap()["watch"], Field::List(vec![]));
        assert_eq!(parse("watch = [\"a\" \"b\"]"), None);
        assert_eq!(parse("watch = [1]"), None);
    }

    #[test]
    fn accepts_and_rejects_watches() {
        let tasks = Tasks {
            dir: temp().with_extension("watch"),
            session_id: "s1".into(),
        };
        tasks
            .call(
                "schedule_task",
                &json!({ "name": "Requests", "rrule": "FREQ=MINUTELY;INTERVAL=15", "watch": ["bash", "watch.sh"] }),
            )
            .unwrap();
        let fields = load(&tasks.dir.join("requests")).unwrap();
        assert_eq!(fields["watch"], Field::List(vec!["bash".into(), "watch.sh".into()]));
        assert_eq!(fields["prompt"], Field::Text(String::new()));
        let listed = tasks.call("list_tasks", &json!({})).unwrap();
        assert!(listed.contains("\"watch\":[\"bash\",\"watch.sh\"]"), "{listed}");
        for bad in [json!([]), json!([""]), json!("bash x"), json!([1])] {
            assert!(tasks
                .call(
                    "schedule_task",
                    &json!({ "name": "x", "rrule": "FREQ=DAILY", "watch": bad })
                )
                .is_err());
        }
        assert!(tasks
            .call("schedule_task", &json!({ "name": "x", "rrule": "FREQ=DAILY" }))
            .is_err());
        // Clearing the watch of a task without a prompt is refused; with a prompt it works.
        assert!(tasks
            .call("update_task", &json!({ "id": "requests", "watch": [] }))
            .is_err());
        tasks
            .call(
                "update_task",
                &json!({ "id": "requests", "prompt": "Look", "watch": [] }),
            )
            .unwrap();
        assert!(!load(&tasks.dir.join("requests")).unwrap().contains_key("watch"));
        tasks
            .call("update_task", &json!({ "id": "requests", "watch": ["py", "-3"] }))
            .unwrap();
        assert_eq!(
            load(&tasks.dir.join("requests")).unwrap()["watch"],
            Field::List(vec!["py".into(), "-3".into()])
        );
        // A source replaces the command.
        tasks
            .call(
                "update_task",
                &json!({ "id": "requests", "watch_source": "github-issues:o/r?new=only" }),
            )
            .unwrap();
        let fields = load(&tasks.dir.join("requests")).unwrap();
        assert!(!fields.contains_key("watch"));
        assert_eq!(fields["watch_source"], Field::Text("github-issues:o/r?new=only".into()));
        assert!(tasks
            .call(
                "schedule_task",
                &json!({ "name": "x", "rrule": "FREQ=DAILY", "watch": ["a"], "watch_source": "github-prs:o/r" })
            )
            .is_err());
        let _ = std::fs::remove_dir_all(&tasks.dir);
    }

    #[test]
    fn checks_sources() {
        for good in [
            "github-issues:owner/repo",
            "github-issues:o-w/r.e_po?label=bug&author=someone&state=all&new=only",
            "github-prs:owner/repo?state=closed",
            "github-file:owner/repo/docs/a.md",
            "github-file:owner/repo/a.md@release/1.0",
            "github-file:owner/repo/a.md?baseline=none",
            "github-issues:owner/repo?baseline=none",
            "github-releases:MorpheApp/morphe-manager",
            "github-releases:owner/repo?stable=only&after=v2.9.0",
            "github-releases:owner/repo?match=^v2\\.[0-9]+\\.[0-9]+$&baseline=none",
            "github-commits:owner/repo",
            "github-commits:owner/repo@release/1.x?baseline=none",
            "github-tags:owner/repo?stable=only&match=^v",
        ] {
            assert_eq!(source_problem(good), None, "{good}");
        }
        for bad in [
            "github-issues:owner",
            "github-issues:owner/repo?state=draft",
            "github-issues:owner/repo?x=1",
            "github-issues:own er/repo",
            "github-issues:owner/repo?label=\"x\"",
            "github-issues:../repo",
            "github-file:owner/repo",
            "github-file:owner/repo/a.md@--x",
            "gitlab:owner/repo",
            "owner/repo",
            "github-issues:owner/repo?baseline=all",
            "github-issues:owner/repo?stable=only",
            "github-releases:owner/repo?new=only",
            "github-releases:owner/repo?stable=yes",
            "github-releases:owner/repo?after=v1/2",
            "github-releases:owner/repo?match=",
            "github-releases:owner/repo/x",
            "github-commits:owner/repo@",
            "github-commits:owner/repo@-x",
            "github-commits:owner/repo@a..b",
            "github-commits:owner/repo@a~1",
            "github-commits:owner/repo?match=x",
            "github-tags:owner/repo?after=v1",
            "github-tags:o/r?match=a\u{7}b",
        ] {
            assert!(source_problem(bad).is_some(), "{bad}");
        }
        let long = format!("github-tags:o/r?match={}", "a".repeat(201));
        assert!(source_problem(&long).is_some());
        assert!(source_problem("github-releases:o/r?x=1")
            .unwrap()
            .contains("github-releases:OWNER/REPO"));
    }

    #[test]
    fn checks_rules() {
        for good in [
            "FREQ=WEEKLY;BYDAY=MO;BYHOUR=9;BYMINUTE=15;BYSECOND=0",
            "DTSTART;TZID=Europe/Bucharest:20270301T170000\nRRULE:FREQ=WEEKLY;BYDAY=MO;BYHOUR=17;BYMINUTE=0;BYSECOND=0",
            "FREQ=DAILY;BYHOUR=10;BYMINUTE=0;BYSECOND=0;COUNT=8",
            "FREQ=HOURLY;INTERVAL=6",
            "FREQ=MINUTELY;INTERVAL=5",
            "FREQ=MONTHLY;BYMONTHDAY=1;UNTIL=20271231",
        ] {
            assert_eq!(rule_problem(good), None, "{good}");
        }
        for bad in [
            "BYHOUR=9",
            "FREQ=YEARLY",
            "FREQ=DAILY;BYHOUR=24",
            "FREQ=MINUTELY",
            "FREQ=DAILY;BYSETPOS=1",
            "FREQ=WEEKLY;BYDAY=1MO",
            "FREQ=HOURLY;INTERVAL=5,10",
            "FREQ=DAILY;COUNT=2,3",
        ] {
            assert!(rule_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn refuses_arguments_the_tool_does_not_take() {
        let tasks = Tasks {
            dir: temp(),
            session_id: "s1".into(),
        };
        let error = tasks
            .call(
                "schedule_task",
                &json!({ "name": "x", "rrule": "FREQ=DAILY", "reasoning": "low" }),
            )
            .unwrap_err();
        assert!(error.contains("does not take reasoning"), "{error}");
        assert!(tasks.call("list_tasks", &json!({ "all": true })).is_ok());
    }

    #[test]
    fn schedules_lists_updates_and_deletes() {
        let tasks = Tasks {
            dir: temp(),
            session_id: "s1".into(),
        };
        let made = tasks
            .call(
                "schedule_task",
                &json!({ "name": "Check mirror, weekly!", "prompt": "Check it", "rrule": "FREQ=DAILY;BYHOUR=9" }),
            )
            .unwrap();
        assert!(made.contains("check-mirror-weekly"), "{made}");
        tasks
            .call(
                "schedule_task",
                &json!({ "name": "Check mirror weekly", "prompt": "x", "rrule": "FREQ=DAILY", "new_chat": true }),
            )
            .unwrap();
        let fields = load(&tasks.dir.join("check-mirror-weekly")).unwrap();
        assert_eq!(fields["target_thread_id"], Field::Text("s1".into()));
        assert_eq!(fields["kind"], Field::Text("heartbeat".into()));
        assert_eq!(
            load(&tasks.dir.join("check-mirror-weekly-2")).unwrap()["kind"],
            Field::Text("new_chat".into())
        );
        let other = Tasks {
            dir: tasks.dir.clone(),
            session_id: "s2".into(),
        };
        assert_eq!(other.call("list_tasks", &json!({})).unwrap(), "No scheduled tasks.");
        let all: Value = serde_json::from_str(&other.call("list_tasks", &json!({ "all": true })).unwrap()).unwrap();
        assert_eq!(all.as_array().unwrap().len(), 2);
        let refused = other
            .call("delete_task", &json!({ "id": "check-mirror-weekly" }))
            .unwrap_err();
        assert!(refused.contains("another thread"), "{refused}");
        assert!(other
            .call(
                "update_task",
                &json!({ "id": "check-mirror-weekly", "status": "PAUSED" })
            )
            .is_err());
        assert!(tasks.dir.join("check-mirror-weekly").exists());
        tasks
            .call(
                "update_task",
                &json!({ "id": "check-mirror-weekly", "status": "PAUSED" }),
            )
            .unwrap();
        assert_eq!(
            load(&tasks.dir.join("check-mirror-weekly")).unwrap()["status"],
            Field::Text("PAUSED".into())
        );
        assert!(tasks
            .call(
                "update_task",
                &json!({ "id": "check-mirror-weekly", "rrule": "FREQ=YEARLY" })
            )
            .is_err());
        assert!(tasks.call("update_task", &json!({ "id": "../x" })).is_err());
        tasks
            .call("delete_task", &json!({ "id": "check-mirror-weekly" }))
            .unwrap();
        assert!(!tasks.dir.join("check-mirror-weekly").exists());
        assert!(tasks
            .call(
                "schedule_task",
                &json!({ "name": "a", "prompt": "b", "rrule": "BYHOUR=1" })
            )
            .is_err());
        let _ = std::fs::remove_dir_all(&tasks.dir);
    }

    #[test]
    fn keeps_model_and_effort_for_new_chat_tasks() {
        let tasks = Tasks {
            dir: temp().with_extension("child"),
            session_id: "s1".into(),
        };
        tasks
            .call(
                "schedule_task",
                &json!({ "name": "Routine", "prompt": "p", "rrule": "FREQ=DAILY", "new_chat": true, "model": " sonnet ", "effort": "low" }),
            )
            .unwrap();
        let fields = load(&tasks.dir.join("routine")).unwrap();
        assert_eq!(fields["model"], Field::Text("sonnet".into()));
        assert_eq!(fields["effort"], Field::Text("low".into()));
        let listed = tasks.call("list_tasks", &json!({})).unwrap();
        assert!(listed.contains("\"model\":\"sonnet\""), "{listed}");
        assert!(listed.contains("\"effort\":\"low\""), "{listed}");
        let refused = tasks
            .call(
                "schedule_task",
                &json!({ "name": "x", "prompt": "p", "rrule": "FREQ=DAILY", "model": "sonnet" }),
            )
            .unwrap_err();
        assert!(refused.contains("new_chat"), "{refused}");
        let refused = tasks
            .call(
                "schedule_task",
                &json!({ "name": "x", "prompt": "p", "rrule": "FREQ=DAILY", "new_chat": true, "effort": "huge" }),
            )
            .unwrap_err();
        assert!(refused.contains("xhigh"), "{refused}");
        assert!(tasks
            .call(
                "schedule_task",
                &json!({ "name": "x", "prompt": "p", "rrule": "FREQ=DAILY", "new_chat": true, "model": "a b" }),
            )
            .is_err());
        tasks
            .call("update_task", &json!({ "id": "routine", "model": "", "effort": "max" }))
            .unwrap();
        let fields = load(&tasks.dir.join("routine")).unwrap();
        assert!(!fields.contains_key("model"));
        assert_eq!(fields["effort"], Field::Text("max".into()));
        tasks
            .call("update_task", &json!({ "id": "routine", "new_chat": false }))
            .unwrap();
        let fields = load(&tasks.dir.join("routine")).unwrap();
        assert_eq!(fields["kind"], Field::Text("heartbeat".into()));
        assert!(!fields.contains_key("effort"));
        assert!(tasks
            .call("update_task", &json!({ "id": "routine", "model": "sonnet" }))
            .unwrap_err()
            .contains("new_chat"));
        tasks
            .call(
                "update_task",
                &json!({ "id": "routine", "new_chat": true, "model": "haiku" }),
            )
            .unwrap();
        let fields = load(&tasks.dir.join("routine")).unwrap();
        assert_eq!(fields["kind"], Field::Text("new_chat".into()));
        assert_eq!(fields["model"], Field::Text("haiku".into()));
        let _ = std::fs::remove_dir_all(&tasks.dir);
    }
}
