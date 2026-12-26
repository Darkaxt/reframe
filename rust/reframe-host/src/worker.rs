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

/// A worker recently requested by this thread tool server that may not appear in `threads.json` yet.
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

fn family_label(provider: &str) -> &'static str {
    match provider {
        "claude" => "Claude",
        "gemini" => "Gemini",
        _ => "OpenAI",
    }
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
                "{label}: {:.0}% left, resets in {}",
                w.remaining,
                quota::format_duration(r - now)
            ),
            None => format!("{label}: {:.0}% left", w.remaining),
        },
        None => match reading.shorts.first() {
            Some(s) => format!("{label}: {:.0}% short window left (no weekly reading)", s.remaining),
            None => format!("{label}: no weekly reading"),
        },
    };
    match suffix {
        Some(extra) => format!("{base} ({extra})"),
        None => base,
    }
}

/// Picks `(provider, why)` from a `usage quota` reading and the manager's working workers by provider.
fn choose_provider(
    reading: &Value,
    working_by_provider: &dyn Fn(&str) -> usize,
    now: f64,
) -> Result<(&'static str, String), String> {
    let providers = quota::providers(reading);
    let gemini = quota::read(quota::find_provider(providers, "antigravity"), "gemini");
    let claude = quota::read(quota::find_provider(providers, "claude"), "claude");
    let openai = quota::read(quota::find_provider(providers, "codex"), "codex");

    if !gemini.has_reading() && !claude.has_reading() {
        return Err(
            "No current quota reading for Gemini or Claude; nothing was guessed. Pass provider (openai, claude or \
             gemini) with reason (owner, image, browser or refusal) to open the worker anyway."
                .into(),
        );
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
            let first = [("Gemini", &gemini), ("Claude", &claude), ("OpenAI", &openai)]
                .into_iter()
                .filter_map(|(label, r)| r.used_up_until.map(|t| (label, t)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            return Err(match first {
                Some((label, at)) => format!(
                    "All three providers (Gemini, Claude and OpenAI) are used up; first reset: {label} in {}.",
                    quota::format_duration(at - now)
                ),
                None => {
                    "All three providers (Gemini, Claude and OpenAI) are used up; no reset time is reported.".into()
                }
            });
        }
        return Err(
            "Gemini and Claude are used up and OpenAI has no current quota reading; nothing was guessed. Pass provider \
             (openai, claude or gemini) with reason (owner, image, browser or refusal) to open the worker anyway."
                .into(),
        );
    }

    let (used_label, missing_label) = if gemini.used_up {
        ("Gemini", "Claude")
    } else {
        ("Claude", "Gemini")
    };
    Err(format!(
        "{used_label} is used up and {missing_label} has no current quota reading; nothing was guessed. Pass provider \
         (openai, claude or gemini) with reason (owner, image, browser or refusal) to open the worker anyway."
    ))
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

    let asked_provider = text("provider");
    let asked_model = text("model");
    let asked_reason = text("reason");

    // R2: a provider (or model) is named only with a valid reason.
    let explicit: Option<(&str, &str, String)> = match (asked_provider, asked_model, asked_reason) {
        (Some(p), model, Some(reason)) => {
            let p = match p {
                "openai" | "claude" | "gemini" => p,
                _ => return Err("Choose the provider: openai, claude or gemini.".into()),
            };
            if !matches!(reason, "owner" | "image" | "browser" | "refusal") {
                return Err(
                    "reason must be one of owner, image, browser or refusal; leave provider out to let Reframe pick by quota."
                        .into(),
                );
            }
            let model = model.unwrap_or_else(|| default_model(p));
            Some((p, model, format!("{}: {reason}", family_label(p))))
        }
        (Some(_), _, None) => {
            return Err(
                "Naming a provider requires reason (owner, image, browser or refusal); leave provider out to let \
                 Reframe pick by quota."
                    .into(),
            );
        }
        (None, Some(_), _) => {
            return Err("Naming a model requires provider and reason (owner, image, browser or refusal).".into());
        }
        (None, None, Some(_)) => {
            return Err("Give provider (openai, claude or gemini) with reason.".into());
        }
        (None, None, None) => None,
    };

    let dir = profile(tasks);
    let threads = read_threads(&dir)?;
    let me = threads
        .iter()
        .find(|t| field(t, "id") == tasks.session_id)
        .ok_or("This thread is not in Reframe's thread list yet; try again in a moment.")?;
    if field(me, "role") == "worker" {
        return Err("A worker thread cannot open workers.".into());
    }

    // Prune stale pending requests older than 60 seconds.
    pending.retain(|p| now_ms.saturating_sub(p.at_ms) <= PENDING_WINDOW_MS);

    let my_workers: Vec<&Value> = threads
        .iter()
        .filter(|t| {
            field(t, "role") == "worker"
                && t.get("parent").unwrap_or(&t["openedBy"]).as_str() == Some(tasks.session_id.as_str())
        })
        .collect();

    let mut working_names: Vec<String> = Vec::new();
    let mut working_providers: Vec<String> = Vec::new();
    for w in &my_workers {
        if matches!(field(w, "status"), "busy" | "waiting") {
            working_names.push(field(w, "name").to_string());
            working_providers.push(field(w, "provider").to_string());
        }
    }
    for p in pending.iter() {
        let already_listed = my_workers
            .iter()
            .any(|w| field(w, "name").eq_ignore_ascii_case(&p.name));
        if !already_listed {
            working_names.push(p.name.clone());
            working_providers.push(p.provider.clone());
        }
    }
    if working_names.len() >= MAX_WORKING_WORKERS {
        let listed = working_names
            .iter()
            .map(|n| format!("\"{n}\""))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "At most {MAX_WORKING_WORKERS} workers may work at the same time; already working: {listed}. Wait for \
             one to finish."
        ));
    }

    let brief =
        std::fs::read_to_string(brief_file).map_err(|e| format!("The brief {brief_file} could not be read ({e})."))?;

    let (provider, model, why) = match explicit {
        Some(chosen) => chosen,
        None => {
            let reading = quota().map_err(|why| {
                format!(
                    "The subscription quota could not be read ({why}); nothing was guessed. Pass provider (openai, \
                     claude or gemini) with reason (owner, image, browser or refusal) to open the worker anyway."
                )
            })?;
            let count = |p: &str| working_providers.iter().filter(|wp| wp.as_str() == p).count();
            let (p, why) = choose_provider(&reading, &count, now_ms as f64 / 1000.0)?;
            (p, default_model(p), why)
        }
    };

    let my_name = field(me, "name");
    let prefix = format!(
        "You are a Reframe thread opened by the thread \"{my_name}\" as its worker. Workers open nothing: no threads, \
         no agents. When done or blocked, send your report to \"{my_name}\" with the message_thread tool; writing it \
         as your final answer does not send it."
    );
    let mut prompt = format!("{prefix}\n\n{}", brief.trim());
    if prompt.chars().count() > MAX_PROMPT {
        prompt = format!("{prefix}\n\nYour brief is in {brief_file}: read it in full first and follow it.");
    }

    let open_args = json!({
        "name": name,
        "prompt": prompt,
        "provider": provider,
        "folder": folder,
        "model": model,
        "reasoning_effort": effort,
        "goal": goal,
    });
    let result = threads::open(&open_args, catalog, Some("worker"), Some(&why), post);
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
    Ok(reply)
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
