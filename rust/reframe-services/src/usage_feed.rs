//! The reset and news feed LLM Coordinator keeps for each provider (resets.pro items, each classed `usage` or `news`),
//! read from its read-only `coordinator-client usage quota` (https://github.com/Darkaxt/llm-coordinator, 0.31.51 on):
//! no fetch of our own, no account, no chat identity. Kept in `<profile>/feed.json` and read again at most every
//! [`REREAD`] seconds (a failed read too), so the quota panel's five-minute reads do not start the client each time.

use std::cmp::Ordering;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};

/// The file, in the profile folder.
pub const FILE: &str = "feed.json";
/// Seconds between two reads of the client.
pub const REREAD: f64 = 900.0;
/// How long the client may take.
const TIMEOUT: Duration = Duration::from_secs(20);
/// Its answer is a few KB; more is not read.
const MAX_OUTPUT: u64 = 4 << 20;
/// The newest items kept per provider.
const PER_PROVIDER: usize = 5;

/// The installed Coordinator client, if any.
pub fn client() -> Option<PathBuf> {
    let exe = Path::new(&std::env::var_os("LOCALAPPDATA")?).join("Tools/llm-coordinator/bin/coordinator-client.exe");
    exe.is_file().then_some(exe)
}

/// The feed items of a `usage quota` answer, newest first, at most [`PER_PROVIDER`] per provider: provider, category
/// (`usage` or `news`; an older Coordinator without categories: its `changed` and `other` kinds are news), kind, title,
/// link (https only), publishedAt (unix seconds) and description.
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
        for event in events.into_iter().take(PER_PROVIDER) {
            let news = match event["category"].as_str() {
                Some(category) => category == "news",
                None => matches!(event["kind"].as_str(), Some("changed" | "other")),
            };
            out.push(json!({
                "provider": id,
                "category": if news { "news" } else { "usage" },
                "kind": event["kind"],
                "title": event["title"].as_str().map(str::trim),
                "link": event["link"].as_str().filter(|l| l.starts_with("https://")),
                "publishedAt": event["publishedAt"],
                "description": event["description"],
            }));
        }
    }
    out
}

/// The feed at `now` (unix seconds): the kept items, read again through `run` when the last read (or failed read) is
/// [`REREAD`] old. A failed read keeps the items it had.
pub fn read(file: &Path, now: f64, run: impl FnOnce() -> Result<Value, String>) -> Value {
    let stored: Value = fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let last = [&stored["readAt"], &stored["failedAt"]]
        .into_iter()
        .filter_map(Value::as_f64)
        .fold(f64::NEG_INFINITY, f64::max);
    if now >= last && now - last < REREAD {
        return items_of(&stored);
    }
    let next = match run() {
        Ok(answer) => json!({ "readAt": now, "items": items(&answer) }),
        Err(why) => json!({ "readAt": stored["readAt"], "failedAt": now, "error": why, "items": items_of(&stored) }),
    };
    let temporary = file.with_extension("json.tmp");
    if fs::write(&temporary, next.to_string()).is_ok() && fs::rename(&temporary, file).is_err() {
        let _ = fs::remove_file(&temporary);
    }
    items_of(&next)
}

fn items_of(feed: &Value) -> Value {
    feed.get("items")
        .filter(|i| i.is_array())
        .cloned()
        .unwrap_or_else(|| json!([]))
}

/// One read of `coordinator-client usage quota` (hidden), its JSON answer.
pub fn run(exe: &Path) -> Result<Value, String> {
    let mut command = Command::new(exe);
    command
        .args(["usage", "quota"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start coordinator-client: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no output pipe")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = (&mut stdout).take(MAX_OUTPUT).read_to_end(&mut bytes).map(|_| bytes);
        let _ = tx.send(read);
    });
    let output = match rx.recv_timeout(TIMEOUT) {
        Ok(read) => {
            let _ = child.wait();
            read.map_err(|e| format!("reading coordinator-client: {e}"))?
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("coordinator-client did not answer in time".into());
        }
    };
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
        fs::remove_dir_all(&dir).unwrap();
    }
}
