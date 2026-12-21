//! The reset and news feed LLM Coordinator keeps for each provider (resets.pro items, each classed `usage` or `news`),
//! read from its read-only `coordinator-client usage quota` (https://github.com/Darkaxt/llm-coordinator, 0.31.51 on):
//! no fetch of our own, no account, no chat identity. Kept in `<profile>/feed.json` and read again at most every
//! [`REREAD`] seconds (a failed read too), so the quota panel's five-minute reads do not start the client each time.
//! The client takes 40 s or more to answer, so [`kept`] reads it on a thread of its own and the quota never waits.
//! When feed.json cannot be written no read is recorded, so the client is then started at each quota read.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::Duration;

use serde_json::{json, Value};

use crate::reset_time;

/// The file, in the profile folder.
pub const FILE: &str = "feed.json";
/// Seconds between two reads of the client.
pub const REREAD: f64 = 900.0;
/// How long the client may take (it usually answers in 40 to 45 s).
const TIMEOUT: Duration = Duration::from_secs(90);
/// Its answer is a few KB; more is not read.
const MAX_OUTPUT: u64 = 4 << 20;
/// The newest items kept per provider.
const PER_PROVIDER: usize = 5;

/// The installed Coordinator client, if any.
pub fn client() -> Option<PathBuf> {
    let exe = Path::new(&std::env::var_os("LOCALAPPDATA")?).join("Tools/llm-coordinator/bin/coordinator-client.exe");
    exe.is_file().then_some(exe)
}

/// The feed items of a `usage quota` answer, newest first, at most [`PER_PROVIDER`] per provider (and besides them its
/// newest announced reset and newest reset, so newer news never hides a reset still expected): provider, category
/// (`usage` or `news`; an older Coordinator without categories: its `changed` and `other` kinds are news), kind, title,
/// link (https only), publishedAt (unix seconds) and description; an `announced` reset also its expectedAt (unix
/// seconds), when its description says when (reset_time.rs).
pub fn items(answer: &Value) -> Vec<Value> {
    let root = answer.get("quota").unwrap_or(answer);
    let mut out = Vec::new();
    for provider in root["providers"].as_array().into_iter().flatten() {
        let Some(id) = provider["id"].as_str() else {
            continue;
        };
        let mut events: Vec<&Value> = provider["resetEvents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["title"].as_str().is_some_and(|t| !t.trim().is_empty()))
            .collect();
        events.sort_by(|a, b| {
            b["publishedAt"]
                .as_f64()
                .partial_cmp(&a["publishedAt"].as_f64())
                .unwrap_or(Ordering::Equal)
        });
        let newest = |kind: &str| events.iter().position(|e| e["kind"] == kind);
        let kept = [newest("announced"), newest("reset")];
        let events = events
            .iter()
            .enumerate()
            .filter(|(i, _)| *i < PER_PROVIDER || kept.contains(&Some(*i)))
            .map(|(_, e)| *e);
        for event in events {
            let news = match event["category"].as_str() {
                Some(category) => category == "news",
                None => matches!(event["kind"].as_str(), Some("changed" | "other")),
            };
            let expected_at = (event["kind"] == "announced")
                .then(|| reset_time::expected_at(event["description"].as_str()?, event["publishedAt"].as_f64()?))
                .flatten();
            let boost = matches!(event["kind"].as_str(), Some("changed" | "other"))
                .then(|| reset_time::boost(event["description"].as_str()?, event["publishedAt"].as_f64()?))
                .flatten();
            out.push(json!({
                "provider": id,
                "category": if news { "news" } else { "usage" },
                "kind": event["kind"],
                "title": event["title"].as_str().map(str::trim),
                "link": event["link"].as_str().filter(|l| l.starts_with("https://")),
                "publishedAt": event["publishedAt"],
                "description": event["description"],
                "expectedAt": expected_at,
                "multiplier": boost.map(|(factor, _)| factor),
                "boostUntil": boost.and_then(|(_, until)| until),
            }));
        }
    }
    out
}

/// The feed at `now` (unix seconds): the kept items, read again through `run` when the last read (or failed read) is
/// [`REREAD`] old. A failed read keeps the items it had, as does an answer the client marks failed (`ok: false`) or
/// one without providers.
/// Null (nothing changes in the panel) when feed.json exists but cannot be read now: it is then neither read again nor
/// written over.
pub fn read(file: &Path, now: f64, run: impl FnOnce() -> Result<Value, String>) -> Value {
    let Some(stored) = load(file) else {
        return Value::Null;
    };
    if !due(&stored, now) {
        return items_of(&stored);
    }
    let next = match run().and_then(checked) {
        Ok(answer) => json!({ "readAt": now, "items": with_running_boosts(items(&answer), &items_of(&stored), now) }),
        Err(why) => json!({ "readAt": stored["readAt"], "failedAt": now, "error": why, "items": items_of(&stored) }),
    };
    let _ = crate::usage::save(file, &next);
    items_of(&next)
}

/// The new items, and the stored ones of a limits boost still running at `now` that the answer no longer has: the
/// client keeps about a week of events, and a boost may last longer.
fn with_running_boosts(mut items: Vec<Value>, stored: &Value, now: f64) -> Vec<Value> {
    let same = |a: &Value, b: &Value| {
        a["provider"] == b["provider"] && a["title"] == b["title"] && a["publishedAt"] == b["publishedAt"]
    };
    let running: Vec<Value> = stored
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["boostUntil"].as_f64().is_some_and(|until| until > now) && !items.iter().any(|i| same(i, s)))
        .cloned()
        .collect();
    items.extend(running);
    items
}

/// The answer, or Err when the client reports a failure (it answers `{"ok": false, "error": ...}` and exits 2) or the
/// answer has no providers.
fn checked(answer: Value) -> Result<Value, String> {
    if answer["ok"] == Value::Bool(false) {
        return Err(format!(
            "coordinator-client failed: {}",
            answer["error"].as_str().unwrap_or("no reason given")
        ));
    }
    if !answer.get("quota").unwrap_or(&answer)["providers"].is_array() {
        return Err("coordinator-client's answer has no providers".into());
    }
    Ok(answer)
}

/// Set while a background read runs (one per process).
static READING: AtomicBool = AtomicBool::new(false);

/// Releases [`READING`] when dropped: when the read ends, panics, or its thread cannot start (the closure holding it
/// is then dropped).
struct Reading;

impl Drop for Reading {
    fn drop(&mut self) {
        READING.store(false, AtomicOrdering::SeqCst);
    }
}

/// The kept items at once (null when feed.json cannot be read now); when a read is due, [`read`] runs the client on a
/// thread of its own (one at a time), and its items come with a later call. The thread takes the time again, so a read
/// another call finished meanwhile counts.
pub fn kept(file: &Path, now: f64) -> Value {
    let Some(stored) = load(file) else {
        return Value::Null;
    };
    if due(&stored, now) && !READING.swap(true, AtomicOrdering::SeqCst) {
        let reading = Reading;
        let file = file.to_path_buf();
        let _ = std::thread::Builder::new().name("usage-feed".into()).spawn(move || {
            let _reading = reading;
            read(&file, crate::usage::now(), || {
                client()
                    .ok_or_else(|| "LLM Coordinator's client is not installed".to_string())
                    .and_then(|exe| run(&exe))
            });
        });
    }
    items_of(&stored)
}

/// The kept feed: empty when there is none yet (or it is not a JSON object), None when the file exists but cannot be
/// read now (another process may hold it).
fn load(file: &Path) -> Option<Value> {
    match fs::read(file) {
        Ok(bytes) => Some(
            serde_json::from_slice(&bytes)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({})),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(json!({})),
        Err(_) => None,
    }
}

/// Whether the last read (or failed read) is [`REREAD`] old, or in the future (a clock set back).
fn due(stored: &Value, now: f64) -> bool {
    let last = [&stored["readAt"], &stored["failedAt"]]
        .into_iter()
        .filter_map(Value::as_f64)
        .fold(f64::NEG_INFINITY, f64::max);
    !(now >= last && now - last < REREAD)
}

fn items_of(feed: &Value) -> Value {
    feed.get("items")
        .filter(|i| i.is_array())
        .cloned()
        .unwrap_or_else(|| json!([]))
}

/// One read of `coordinator-client usage quota` (hidden), its JSON answer; Err when it fails to run, exits with a
/// failure or does not exit within [`TIMEOUT`].
pub fn run(exe: &Path) -> Result<Value, String> {
    let output = crate::run_hidden(Command::new(exe).args(["usage", "quota"]), MAX_OUTPUT, TIMEOUT)
        .map_err(|e| format!("coordinator-client: {e}"))?;
    serde_json::from_slice(&output).map_err(|e| format!("coordinator-client's answer is not JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer() -> Value {
        json!({ "ok": true, "quota": { "providers": [
            { "id": "codex", "resetEvents": [
                { "category": "news", "kind": "changed", "title": "Codex limits changed", "link": "https://resets.pro/x", "publishedAt": 10.0 },
                { "category": "usage", "kind": "reset", "title": " ChatGPT limits reset ", "link": "http://insecure", "publishedAt": 20.0 },
                { "kind": "other", "title": "Older client item", "publishedAt": 5.0 },
                { "kind": "reset", "title": "", "publishedAt": 30.0 }
            ] },
            { "id": "claude", "resetEvents": [] }
        ] } })
    }

    #[test]
    fn items_are_newest_first_classed_and_trimmed() {
        let items = items(&answer());
        let titles: Vec<_> = items.iter().map(|i| i["title"].as_str().unwrap()).collect();
        assert_eq!(
            titles,
            ["ChatGPT limits reset", "Codex limits changed", "Older client item"]
        );
        assert_eq!(items[0]["category"], "usage");
        assert_eq!(items[0]["link"], Value::Null);
        assert_eq!(items[1]["category"], "news");
        assert_eq!(items[1]["link"], "https://resets.pro/x");
        assert_eq!(items[2]["category"], "news");
    }

    #[test]
    fn a_change_carries_its_boost_and_keeps_it_while_it_runs() {
        let text = "Usage limits up to 2x until Jan 3, 4pm PT.";
        let answer = json!({ "quota": { "providers": [{ "id": "claude", "resetEvents": [
            { "kind": "changed", "title": "Claude limits changed", "description": text, "publishedAt": 1_797_883_176.0 },
            { "kind": "reset", "title": "Claude limits reset", "description": text, "publishedAt": 1_797_800_000.0 }
        ] }] } });
        let found = items(&answer);
        assert_eq!(found[0]["multiplier"], 2.0);
        assert_eq!(found[0]["boostUntil"], 1_799_020_800.0);
        assert_eq!(found[1]["multiplier"], Value::Null);
        assert_eq!(found[1]["boostUntil"], Value::Null);
        // Dropped from a later answer: kept until the boost ends.
        let stored = json!(found.clone());
        assert_eq!(with_running_boosts(vec![], &stored, 1_798_000_000.0).len(), 1);
        assert!(with_running_boosts(vec![], &stored, 1_799_020_800.0).is_empty());
        assert_eq!(with_running_boosts(found.clone(), &stored, 1_798_000_000.0).len(), 2);
    }

    #[test]
    fn an_announced_reset_says_when_it_is_expected() {
        let answer = json!({ "quota": { "providers": [{ "id": "codex", "resetEvents": [
            { "kind": "announced", "title": "ChatGPT reset announced", "description": "Reset in 2 hours.", "publishedAt": 100.0 },
            { "kind": "changed", "title": "Limits changed", "description": "Reset in 2 hours.", "publishedAt": 50.0 },
            { "kind": "announced", "title": "Soon", "description": "Soon.", "publishedAt": 40.0 }
        ] }] } });
        let items = items(&answer);
        assert_eq!(items[0]["expectedAt"], 7300.0);
        assert_eq!(items[1]["expectedAt"], Value::Null);
        assert_eq!(items[2]["expectedAt"], Value::Null);
    }

    #[test]
    fn newer_news_does_not_hide_a_pending_announcement() {
        let mut events: Vec<Value> = (0..6)
            .map(|i| json!({ "kind": "changed", "title": format!("news {i}"), "publishedAt": 100.0 + f64::from(i) }))
            .collect();
        events.push(
            json!({ "kind": "announced", "title": "announced", "description": "in 2 hours", "publishedAt": 50.0 }),
        );
        events.push(json!({ "kind": "reset", "title": "older reset", "publishedAt": 10.0 }));
        let items = items(&json!({ "providers": [{ "id": "codex", "resetEvents": events }] }));
        let titles: Vec<_> = items.iter().map(|i| i["title"].as_str().unwrap()).collect();
        assert_eq!(
            titles,
            [
                "news 5",
                "news 4",
                "news 3",
                "news 2",
                "news 1",
                "announced",
                "older reset"
            ]
        );
    }

    #[test]
    fn the_client_is_read_again_only_when_due_and_a_failure_keeps_the_items() {
        let dir = std::env::temp_dir().join(format!("reframe-feed-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        let _ = fs::remove_file(&file);
        assert_eq!(read(&file, 1000.0, || Ok(answer())).as_array().unwrap().len(), 3);
        // Not due: the kept items, without a read.
        let kept = read(&file, 1000.0 + REREAD - 1.0, || panic!("read too early"));
        assert_eq!(kept.as_array().unwrap().len(), 3);
        // Due, and failing: the items stay, and the failure waits as long as a read.
        let failed = read(&file, 1000.0 + REREAD, || Err("down".into()));
        assert_eq!(failed.as_array().unwrap().len(), 3);
        read(&file, 1000.0 + REREAD + 1.0, || panic!("retried too early"));
        // A failure the client reports in its answer, or an answer without providers, keeps them too.
        let reported = read(&file, 1000.0 + 2.0 * REREAD, || {
            Ok(json!({ "ok": false, "error": "refused" }))
        });
        assert_eq!(reported.as_array().unwrap().len(), 3);
        let stored: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(stored["failedAt"], 1000.0 + 2.0 * REREAD);
        assert_eq!(stored["readAt"], 1000.0);
        let empty = read(&file, 1000.0 + 3.0 * REREAD, || Ok(json!({ "ok": true })));
        assert_eq!(empty.as_array().unwrap().len(), 3);
        // A feed.json that cannot be read (here a folder) is neither read again nor written over.
        let folder = dir.join("unreadable.json");
        fs::create_dir_all(&folder).unwrap();
        assert_eq!(
            read(&folder, 1000.0, || panic!("read over an unreadable file")),
            Value::Null
        );
        assert_eq!(super::kept(&folder, 1000.0), Value::Null);
        fs::remove_dir_all(&dir).unwrap();
    }
}
