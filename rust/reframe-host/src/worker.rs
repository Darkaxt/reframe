//! `request_worker`: opens a worker thread with the provider chosen from the subscription quota (Gemini or Claude,
//! spreading parallel workers; OpenAI only when both are used up, or for a named exception), its top regular model,
//! and the worker's limits prepended to the brief.

use std::cmp::Ordering;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::audit::{field, read_threads};
use crate::quota::{self, Reading};
use crate::tasks::Tasks;
use crate::threads::{self, Catalog, MAX_PROMPT};

/// Top regular tier model per provider.
pub const DEFAULT_MODELS: [(&str, &str); 3] = [
    ("claude", "opus"),
    ("gemini", "gemini-4-neon"),
    ("openai", "gpt-6.2-sol"),
];

const MAX_WORKING_WORKERS: usize = 3;
const PENDING_WINDOW_MS: i64 = 60_000;
const SOON_RESET_HOURS: f64 = 48.0;

/// A worker this thread tool server asked for a moment ago, maybe not in `threads.json` yet: it counts for spreading
/// workers over the providers only. The limit is the shell's (ThreadLimits.WorkerRefusal), which knows what it opened.
#[derive(Debug, Clone)]
pub struct PendingWorker {
    pub name: String,
    pub provider: String,
    pub at_ms: i64,
}

pub fn default_model(provider: &str) -> &'static str {
    DEFAULT_MODELS
        .iter()
        .find(|(p, _)| *p == provider)
        .map(|(_, m)| *m)
        .unwrap_or("opus")
}

pub fn tool() -> Value {
    json!({
        "name": "request_worker",
        "description": "Open a worker thread for bounded work: Reframe reads the subscription quota, picks Gemini or \
            Claude (spreading parallel workers; OpenAI only when both are used up), sets its top regular model, adds \
            the worker's limits and reporting rule to brief_file, and opens it. Leave provider out unless an exception \
            applies (provider + reason: owner, image, browser or refusal). Effort defaults to low; a given \
            reasoning_effort is used as it is. At most 3 workers of one thread may work at a time; workers cannot open \
            workers. Its report comes as a message; do not poll. Delete it with close_thread (action delete) once done.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The new worker's name, which message_thread reaches it by." },
                "brief_file": { "type": "string", "description": "Absolute path of the worker's brief file." },
                "folder": { "type": "string", "description": "Absolute folder it works in (if its client trusts it); this thread's folder if left out." },
                "reasoning_effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"], "description": "Reasoning effort, used as given (low if left out)." },
                "goal": { "type": "string", "description": "Condition that must hold before the worker may stop (at most 4000 characters)." },
                "provider": { "type": "string", "enum": ["openai", "claude", "gemini"], "description": "Only for an exception, paired with reason." },
                "model": { "type": "string", "description": "Only with provider and reason when another model is needed." },
                "reason": { "type": "string", "enum": ["owner", "image", "browser", "refusal"], "description": "Required when naming provider (or model)." },
            },
            "required": ["name", "brief_file"],
        },
    })
}

fn profile(tasks: &Tasks) -> PathBuf {
    tasks.dir.parent().unwrap_or(&tasks.dir).to_path_buf()
}

/// Ranking tier for a usable primary worker provider (lower is better):
/// 0 = weekly resets within 48 hours (soonest first),
/// 1 = weekly reading (highest weekly % left per day until reset first),
/// 2 = no current weekly reading (short window only).
fn compare_rank(a: &Reading, b: &Reading, now: f64) -> Ordering {
    let tier = |r: &Reading| -> u8 {
        match r.weekly {
            Some(w)
                if w.resets_at
                    .is_some_and(|t| t > now && t - now <= SOON_RESET_HOURS * 3600.0) =>
            {
                0
            }
            Some(_) => 1,
            None => 2,
        }
    };
    let (ta, tb) = (tier(a), tier(b));
    if ta != tb {
        return ta.cmp(&tb);
    }
    match ta {
        0 => {
            let ra = a.weekly.and_then(|w| w.resets_at).unwrap_or(f64::INFINITY);
            let rb = b.weekly.and_then(|w| w.resets_at).unwrap_or(f64::INFINITY);
            ra.total_cmp(&rb)
        }
        1 => {
            let rate = |r: &Reading| -> f64 {
                let w = r.weekly.unwrap();
                let days = w.resets_at.map(|t| ((t - now).max(1.0)) / 86_400.0).unwrap_or(7.0);
                w.remaining / days
            };
            // Higher remaining percent per day wins.
            rate(b).total_cmp(&rate(a))
        }
        _ => Ordering::Equal,
    }
}

fn format_why(label: &str, reading: &Reading, now: f64, suffix: Option<&str>) -> String {
    let base = match reading.weekly {
        Some(w) => match w.resets_at.filter(|&r| r > now) {
            Some(r) => format!(
                "{label}: {} left, resets in {}",
                quota::format_left(w.remaining),
                quota::format_duration(r - now)
            ),
            None => format!("{label}: {} left", quota::format_left(w.remaining)),
        },
        None => match reading.shorts.first() {
            Some(s) => format!(
                "{label}: {} short window left (no weekly reading)",
                quota::format_left(s.remaining)
            ),
            None => format!("{label}: no weekly reading"),
        },
    };
    match suffix {
        Some(extra) => format!("{base} ({extra})"),
        None => base,
    }
}

/// Those of the providers that can take nothing now, each with why and until when: "Gemini (used up, resets in 2 h)".
fn states(of: &[(&str, &Reading)], now: f64) -> String {
    let why = of
        .iter()
        .filter_map(|(label, reading)| Some(format!("{label} ({})", quota::out(reading, now)?)));
    why.collect::<Vec<_>>().join(", ")
}

/// Why Gemini or Claude is not among those to choose from, and until when; None when both are.
fn left_out(reading: &Value, now: f64) -> Option<String> {
    let [gemini, claude, _] = readings(reading);
    let why = states(&[("Gemini", &gemini), ("Claude", &claude)], now);
    (!why.is_empty()).then(|| format!("Left out: {why}."))
}

/// Gemini's, Claude's and OpenAI's.
fn readings(reading: &Value) -> [Reading; 3] {
    let providers = quota::providers(reading);
    [("antigravity", "gemini"), ("claude", "claude"), ("codex", "codex")]
        .map(|(id, bucket)| quota::read(quota::find_provider(providers, id), bucket))
}

/// Picks `(provider, why)` from a `usage quota` reading and the manager's working workers by provider.
fn choose_provider(
    reading: &Value,
    working_by_provider: &dyn Fn(&str) -> usize,
    now: f64,
) -> Result<(&'static str, String), String> {
    let [gemini, claude, openai] = readings(reading);
    let all = [("Gemini", &gemini), ("Claude", &claude), ("OpenAI", &openai)];
    let anyway = "Pass provider (openai, claude or gemini) with reason (owner, image, browser or refusal) to open the \
                  worker anyway.";

    if !gemini.is_known() && !claude.is_known() {
        return Err(format!(
            "No current quota reading for Gemini or Claude; nothing was guessed. {anyway}"
        ));
    }

    let primaries: [(&'static str, &'static str, &Reading); 2] =
        [("gemini", "Gemini", &gemini), ("claude", "Claude", &claude)];
    let usable: Vec<(&'static str, &'static str, &Reading)> = primaries
        .into_iter()
        .filter(|(_, _, r)| r.has_reading() && !r.used_up)
        .collect();

    if !usable.is_empty() {
        let best = usable
            .into_iter()
            .min_by(|a, b| {
                working_by_provider(a.0)
                    .cmp(&working_by_provider(b.0))
                    .then_with(|| compare_rank(a.2, b.2, now))
            })
            .expect("usable is non-empty");
        return Ok((best.0, format_why(best.1, best.2, now, None)));
    }

    if gemini.used_up && claude.used_up {
        if openai.has_reading() && !openai.used_up {
            return Ok((
                "openai",
                format_why("OpenAI", &openai, now, Some("Gemini and Claude used up")),
            ));
        }
        if openai.used_up {
            let first = all
                .iter()
                .filter_map(|(label, r)| r.used_up_until.map(|t| (label, t)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let first = match first {
                Some((label, at)) => format!("first reset: {label} in {}", quota::format_duration(at - now)),
                None => "no reset time is reported".into(),
            };
            return Err(format!(
                "All three providers (Gemini, Claude and OpenAI) are used up; {first}. {}.",
                states(&all, now)
            ));
        }
        return Err(format!(
            "Gemini and Claude are used up and OpenAI has no current quota reading; nothing was guessed. {}. {anyway}",
            states(&all, now)
        ));
    }

    // One is out, of the other nothing is known. OpenAI is kept for when both are out.
    Err(format!(
        "Neither Gemini nor Claude can be chosen: {}; nothing was guessed. {anyway}",
        states(&all[..2], now)
    ))
}

/// The provider, model and why of a named exception: a provider (or model) is named only with a valid reason.
fn exception(
    provider: Option<&str>,
    model: Option<&str>,
    reason: Option<&str>,
) -> Result<Option<(&'static str, String, String)>, String> {
    let (provider, reason) = match (provider, model, reason) {
        (None, None, None) => return Ok(None),
        (Some(provider), _, Some(reason)) => (provider, reason),
        (Some(_), _, None) => {
            return Err(
                "Naming a provider requires reason (owner, image, browser or refusal); leave provider out to let \
                 Reframe pick by quota."
                    .into(),
            )
        }
        (None, Some(_), _) => {
            return Err("Naming a model requires provider and reason (owner, image, browser or refusal).".into())
        }
        (None, None, Some(_)) => return Err("Give provider (openai, claude or gemini) with reason.".into()),
    };
    let Some(&(provider, top)) = DEFAULT_MODELS.iter().find(|(p, _)| *p == provider) else {
        return Err("Choose the provider: openai, claude or gemini.".into());
    };
    if !matches!(reason, "owner" | "image" | "browser" | "refusal") {
        return Err(
            "reason must be one of owner, image, browser or refusal; leave provider out to let Reframe pick by quota."
                .into(),
        );
    }
    let why = format!("{}: {reason}", threads::family_of(provider));
    Ok(Some((provider, model.unwrap_or(top).to_owned(), why)))
}

/// Whether the shell takes `prompt` as a first prompt; it drops any other without a word (NewSession.CleanPrompt: UTF-16
/// length, and control characters such as a console's colours).
fn fits(prompt: &str) -> bool {
    let control = |c: char| c.is_ascii_control() && !matches!(c, '\t' | '\n' | '\r');
    prompt.encode_utf16().count() <= MAX_PROMPT && !prompt.contains(control)
}

/// A new thread's name stands in lines Reframe writes to other threads (NewSession.OpenedBy, UTF-16 length).
const MAX_NAME: usize = 120;

/// Why a thread with this name and first prompt is not opened.
pub(crate) fn refusal(name: &str, prompt: &str) -> Option<&'static str> {
    if name.encode_utf16().count() > MAX_NAME || name.contains(char::is_control) {
        return Some("Give the thread a name of at most 120 characters on one line.");
    }
    (!fits(prompt))
        .then_some("The prompt is too long or has control characters; put the details in a file and point to it.")
}

/// The worker's first prompt: its limits and the brief, or the brief's path when the text does not fit.
fn first_prompt(my_name: &str, brief_file: &str, brief: &str) -> String {
    let prefix = format!(
        "You are a Reframe thread opened by the thread \"{my_name}\" as its worker. Workers open nothing: no threads, \
         no agents. Fix only what the task names. Report any other fault you find with file, line and how it fails, and \
         leave it alone. When done or blocked, send your report to \"{my_name}\" with the message_thread tool; writing it \
         as your final answer does not send it."
    );
    let prompt = format!("{prefix}\n\n{}", brief.trim());
    if fits(&prompt) {
        prompt
    } else {
        format!("{prefix}\n\nYour brief is in {brief_file}: read it in full first and follow it.")
    }
}

/// Handles a `request_worker` tool call.
pub fn request(
    tasks: &Tasks,
    arguments: &Value,
    catalog: Option<&Catalog>,
    pending: &mut Vec<PendingWorker>,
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
    let name = text("name").ok_or("Give the worker a name.")?;
    let brief_file = text("brief_file").ok_or("Give brief_file, the brief's absolute path.")?;
    let folder = text("folder");
    let effort = match text("reasoning_effort").or_else(|| text("effort")) {
        None => "low",
        Some(e @ ("low" | "medium" | "high" | "xhigh" | "max")) => e,
        Some(_) => return Err("effort is one of low, medium, high, xhigh or max.".into()),
    };
    let goal = text("goal");

    let explicit = exception(text("provider"), text("model"), text("reason"))?;

    let dir = profile(tasks);
    let threads = read_threads(&dir)?;
    let me = threads
        .iter()
        .find(|t| field(t, "id") == tasks.session_id)
        .ok_or("This thread is not in Reframe's thread list yet; try again in a moment.")?;
    // One the user moved to the top level is a manager, as for request_audit.
    if field(me, "role") == "worker" && me.get("parent").is_none_or(Value::is_string) {
        return Err("A worker thread cannot open workers.".into());
    }

    // One delivery at a time: refused before the quota is read and before anything is opened.
    let delivery = crate::delivery::worker(tasks, &threads, me, arguments, now_ms)?;

    let working: Vec<&Value> = threads
        .iter()
        .filter(|t| {
            field(t, "role") == "worker"
                && t.get("parent").unwrap_or(&t["openedBy"]).as_str() == Some(tasks.session_id.as_str())
                // One that waits for a run or a job goes on by itself.
                && (!matches!(field(t, "status"), "idle" | "ended" | "error" | "done") || t["waitsFor"].is_object())
        })
        .collect();
    if working.len() >= MAX_WORKING_WORKERS {
        let listed: Vec<String> = working
            .iter()
            .map(|w| match w["waitsFor"]["text"].as_str() {
                Some(what) => format!("\"{}\" (waits for {what})", field(w, "name")),
                None => format!("\"{}\"", field(w, "name")),
            })
            .collect();
        return Err(format!(
            "At most {MAX_WORKING_WORKERS} workers may work at the same time; already working: {}. Wait for one to \
             finish.",
            listed.join(", ")
        ));
    }
    pending.retain(|p| {
        now_ms.saturating_sub(p.at_ms) <= PENDING_WINDOW_MS && !threads.iter().any(|t| field(t, "name") == p.name)
    });

    let brief =
        std::fs::read_to_string(brief_file).map_err(|e| format!("The brief {brief_file} could not be read ({e})."))?;

    let (provider, model, why, left_out) = match explicit {
        Some((provider, model, why)) => (provider, model, why, None),
        None => {
            let reading = quota().map_err(|why| {
                format!(
                    "The subscription quota could not be read ({why}); nothing was guessed. Pass provider (openai, \
                     claude or gemini) with reason (owner, image, browser or refusal) to open the worker anyway."
                )
            })?;
            let reading = crate::sign_in::marked(&dir, reading);
            let count = |p: &str| {
                working.iter().filter(|w| field(w, "provider") == p).count()
                    + pending.iter().filter(|w| w.provider == p).count()
            };
            let now = now_ms as f64 / 1000.0;
            let (p, why) = choose_provider(&reading, &count, now)?;
            (p, default_model(p).to_owned(), why, left_out(&reading, now))
        }
    };

    let prompt = first_prompt(field(me, "name"), brief_file, &brief);
    let open_args = json!({
        "name": name,
        "prompt": prompt,
        "provider": provider,
        "folder": folder,
        "model": model,
        "reasoning_effort": effort,
        "goal": goal,
    });
    let result = threads::open(&open_args, catalog, Some("worker"), Some(&why), &mut |body| {
        delivery.send(body, post)
    });
    let reply = result
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if result["isError"] == true {
        return Err(reply);
    }
    pending.push(PendingWorker {
        name: name.to_string(),
        provider: provider.to_string(),
        at_ms: now_ms,
    });
    let reply = reply + &delivery.notes();
    Ok(match left_out {
        Some(left_out) => format!("{reply}\n{left_out}"),
        None => reply,
    })
}

/// Entry point from `threads.rs` using Reframe's live quota store.
pub(crate) fn call(
    tasks: &Tasks,
    arguments: &Value,
    catalog: Option<&Catalog>,
    pending: &mut Vec<PendingWorker>,
    post: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<String, String> {
    let mut quota = || {
        let profile = profile(tasks);
        Ok(reframe_services::usage::quota(
            &reframe_services::usage::file_in(&profile),
            Some(std::path::Path::new(reframe_services::usage::COORDINATOR_INBOX)),
            &reframe_services::usage::now,
            || reframe_services::usage::read_codex(reframe_services::usage::CODEX_TIMEOUT),
        ))
    };
    request(
        tasks,
        arguments,
        catalog,
        pending,
        &mut quota,
        post,
        crate::tasks::now_ms(),
    )
}

#[cfg(test)]
mod tests;
