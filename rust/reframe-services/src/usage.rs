//! Reframe's own subscription quota monitor, ported from LLM Coordinator's usage monitor
//! (https://github.com/Darkaxt/llm-coordinator, native-rust/src/usage). The quota of each provider, per window:
//!
//! - Codex: the installed official Codex CLI's `app-server`, asked `account/rateLimits/read` (read only: no model turn,
//!   no login, no account identity kept), when the last reading is older than [`CODEX_REREAD`];
//! - Claude: the `rate_limits` of Claude Code's status line input (the host's `StatusLine` hooks, and LLM Coordinator's
//!   status line inbox for Claude Code run outside reframe);
//! - Antigravity: LLM Coordinator's agy status line inbox (agy's own status line command writes it).
//!
//! The latest observation of each window is kept in `<profile>/quota.json`, which the host (the shell's meters) and the
//! thread tools (request_audit) share. [`summary`] answers with the shape of `coordinator-client usage quota`
//! (`providers[]` with `windows`, `state`, `resetCredits`). A window whose reset passed without a newer observation is
//! `not_reported`, never current or unused.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

/// The file, in the profile folder.
pub const FILE: &str = "quota.json";
/// A Codex reading older than this is read again when the quota is asked for.
pub const CODEX_REREAD: f64 = 240.0;
/// A failed Codex read is not tried again before this.
const RETRY_AFTER: f64 = 60.0;
/// A Codex reading counts as available this long (the Coordinator's five minutes).
const CODEX_FRESH: f64 = 300.0;
/// A window a source stopped reporting this long before its latest reading is no longer current.
const SUPERSEDED: f64 = 1800.0;
/// How long one Codex read may take, start to answer.
pub const CODEX_TIMEOUT: Duration = Duration::from_secs(30);
/// LLM Coordinator's status line inboxes (its installed usage root).
pub const COORDINATOR_INBOX: &str = "D:/Tools/llm-coordinator/runtime/usage/inbox";
const CLAUDE_INBOX: &str = "claude-statusline.json";
const ANTIGRAVITY_INBOX: &str = "antigravity-statusline.json";
/// Larger inbox or answer lines are refused.
const MAX_INPUT: u64 = 4 * 1024 * 1024;

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}

/// Seconds since the epoch (milliseconds are taken too).
fn seconds(value: &Value) -> Option<f64> {
    number(value).map(|n| if n > 1e12 { n / 1000.0 } else { n })
}

pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// The store: `{ schema: 1, providers: { <id>: { windows: { "<bucket>:<minutes>": { bucket, window, reset, at,
/// used } }, readAt?, failedAt?, plan?, credits?, resetCredits? } } }`. A missing or unreadable file is an empty store.
pub fn load(file: &Path) -> Value {
    fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(|v| v["schema"] == 1 && v["providers"].is_object())
        .unwrap_or_else(|| json!({ "schema": 1, "providers": {} }))
}

/// Written whole, through a file beside it (another process may read it meanwhile).
pub fn save(file: &Path, store: &Value) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = file.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&temp, serde_json::to_vec(store).unwrap_or_default())?;
    fs::rename(&temp, file).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

fn provider<'a>(store: &'a mut Value, id: &str) -> &'a mut Map<String, Value> {
    let providers = &mut store["providers"];
    if !providers[id].is_object() {
        providers[id] = json!({ "windows": {} });
    }
    if !providers[id]["windows"].is_object() {
        providers[id]["windows"] = json!({});
    }
    providers[id].as_object_mut().expect("an object")
}

/// One window's observation; an older one than what is kept changes nothing. Whether it changed the store.
fn observe(store: &mut Value, id: &str, bucket: &str, window: i64, reset: f64, used: f64, at: f64) -> bool {
    let windows = provider(store, id)
        .get_mut("windows")
        .and_then(Value::as_object_mut)
        .expect("windows");
    let key = format!("{bucket}:{window}");
    let next = json!({ "bucket": bucket, "window": window, "reset": reset, "at": at, "used": used.clamp(0.0, 100.0) });
    match windows.get(&key) {
        Some(kept) if number(&kept["at"]).is_some_and(|kept| kept >= at) => false,
        _ => {
            windows.insert(key, next);
            true
        }
    }
}

/// Codex's `account/rateLimits/read` answer, read at `at`: each limit's primary and secondary window, its plan and
/// credit balance, and the account's rate-limit reset credits. An answer without a usable Codex window is an error.
pub fn ingest_codex(store: &mut Value, response: &Value, at: f64) -> Result<(), String> {
    let mut fallback = Map::new();
    let limits = match response["rateLimitsByLimitId"]
        .as_object()
        .filter(|rows| !rows.is_empty())
    {
        Some(rows) => rows,
        None => {
            fallback.insert("codex".into(), response["rateLimits"].clone());
            &fallback
        }
    };
    let mut parsed = Vec::new();
    let (mut plan, mut credits) = (None, None);
    for (bucket, row) in limits {
        for key in ["primary", "secondary"] {
            let window = &row[key];
            if window.is_null() {
                continue;
            }
            let used = number(&window["usedPercent"]).filter(|u| (0.0..=100.0).contains(u));
            let minutes = window["windowDurationMins"].as_i64().filter(|m| *m > 0);
            let reset = seconds(&window["resetsAt"]).filter(|r| *r > at);
            match (used, minutes, reset) {
                (Some(used), Some(minutes), Some(reset)) => parsed.push((bucket.clone(), minutes, reset, used)),
                _ if bucket == "codex" => return Err("Codex returned an invalid quota window".into()),
                _ => {}
            }
        }
        if bucket == "codex" {
            plan = row["planType"].as_str().map(str::to_owned);
            credits = row["credits"]["balance"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| number(&row["credits"]["balance"]).map(|v| v.to_string()));
        }
    }
    if !parsed.iter().any(|(bucket, ..)| bucket == "codex") {
        return Err("Codex returned no usable current quota windows".into());
    }
    for (bucket, minutes, reset, used) in parsed {
        observe(store, "codex", &bucket, minutes, reset, used, at);
    }
    let codex = provider(store, "codex");
    codex.insert("readAt".into(), json!(at));
    codex.remove("failedAt");
    codex.insert("plan".into(), json!(plan));
    codex.insert("credits".into(), json!(credits));
    // Absent: this read did not report it (unknown), not none.
    codex.insert(
        "resetCredits".into(),
        json!(response["rateLimitResetCredits"]["availableCount"]
            .as_i64()
            .filter(|c| *c >= 0)),
    );
    Ok(())
}

/// A failed Codex read: the readings stay, shown as stale once they are old.
pub fn codex_failed(store: &mut Value, at: f64) {
    provider(store, "codex").insert("failedAt".into(), json!(at));
}

/// Claude Code's status line `rate_limits` (`five_hour`, `seven_day`: `used_percentage`, `resets_at`), observed at
/// `at`. Whether it changed the store.
pub fn ingest_claude(store: &mut Value, rate_limits: &Value, at: f64) -> bool {
    let mut changed = false;
    for (key, window) in [("five_hour", 300_i64), ("seven_day", 10080)] {
        let row = &rate_limits[key];
        if let (Some(used), Some(reset)) = (number(&row["used_percentage"]), seconds(&row["resets_at"])) {
            changed |= observe(store, "claude", "claude", window, reset, used, at);
        }
    }
    changed
}

/// The agy status line record's buckets (`<group>-5h`, `<group>-weekly`: `remaining_fraction`, `resets_at`).
fn ingest_antigravity(store: &mut Value, buckets: &Map<String, Value>, at: f64) -> bool {
    let mut changed = false;
    for (id, bucket) in buckets {
        let Some((group, window)) = id.rsplit_once('-').filter(|(group, _)| !group.is_empty()) else {
            continue;
        };
        let window = match window {
            "5h" => 300_i64,
            "weekly" => 10080,
            _ => continue,
        };
        if let (Some(remaining), Some(reset)) = (number(&bucket["remaining_fraction"]), seconds(&bucket["resets_at"])) {
            changed |= observe(
                store,
                "antigravity",
                group,
                window,
                reset,
                (1.0 - remaining) * 100.0,
                at,
            );
        }
    }
    changed
}

/// LLM Coordinator's status line inboxes in `dir` (schema 1 records, as its status line commands write them).
/// Whether they changed the store.
pub fn ingest_inboxes(store: &mut Value, dir: &Path) -> bool {
    let read = |name: &str| -> Option<(Value, f64)> {
        let path = dir.join(name);
        if fs::metadata(&path).ok()?.len() > MAX_INPUT {
            return None;
        }
        let record: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        let at = number(&record["observed_at"]).filter(|at| *at > 0.0)?;
        (record["schema"] == 1).then_some((record, at))
    };
    let mut changed = false;
    if let Some((record, at)) = read(CLAUDE_INBOX) {
        changed |= ingest_claude(store, &record, at);
    }
    if let Some((record, at)) = read(ANTIGRAVITY_INBOX) {
        if let Some(buckets) = record["buckets"].as_object() {
            changed |= ingest_antigravity(store, buckets, at);
        }
    }
    changed
}

/// Whether the Codex reading is due: none yet, or older than [`CODEX_REREAD`], and no read failed in the last minute.
pub fn codex_due(store: &Value, now: f64) -> bool {
    let codex = &store["providers"]["codex"];
    let read = number(&codex["readAt"]).is_some_and(|at| now - at < CODEX_REREAD && now >= at);
    let failed = number(&codex["failedAt"]).is_some_and(|at| now - at < RETRY_AFTER && now >= at);
    !read && !failed
}

fn window_ident(provider: &str, bucket: &str, minutes: i64) -> (String, String) {
    let (id, label) = match minutes {
        300 => ("five-hour".to_string(), "5-hour".to_string()),
        10080 => ("weekly".to_string(), "Weekly".to_string()),
        n => (format!("{n}m"), format!("{n}-minute")),
    };
    if provider != "antigravity" {
        return (id, label);
    }
    let group = match bucket {
        "gemini" => "Gemini",
        "3p" => "Claude & GPT",
        other => other,
    };
    let label = if minutes == 300 { label } else { label.to_lowercase() };
    (format!("{bucket}-{id}"), format!("{group} {label}"))
}

/// The identity-free quota summary at `now` (unix seconds), as `coordinator-client usage quota` gives it.
pub fn summary(store: &Value, now: f64) -> Value {
    let mut providers = Vec::new();
    for (id, label) in [("codex", "Codex"), ("claude", "Claude"), ("antigravity", "Antigravity")] {
        let data = &store["providers"][id];
        let codex_fresh = (id == "codex")
            .then(|| number(&data["readAt"]))
            .flatten()
            .filter(|at| now >= *at && now - at <= CODEX_FRESH)
            .filter(|at| number(&data["failedAt"]).is_none_or(|failed| failed < *at));
        let mut kept: Vec<&Value> = data["windows"]
            .as_object()
            .into_iter()
            .flat_map(|w| w.values())
            .collect();
        kept.sort_by(|a, b| {
            a["bucket"]
                .as_str()
                .cmp(&b["bucket"].as_str())
                .then(a["window"].as_i64().cmp(&b["window"].as_i64()))
        });
        let newest = kept
            .iter()
            .filter_map(|w| number(&w["at"]))
            .fold(f64::NEG_INFINITY, f64::max);
        let mut windows = Vec::new();
        for row in kept {
            let (Some(bucket), Some(minutes), Some(reset), Some(at), Some(used)) = (
                row["bucket"].as_str(),
                row["window"].as_i64(),
                number(&row["reset"]),
                number(&row["at"]),
                number(&row["used"]),
            ) else {
                continue;
            };
            let (window_id, window_label) = window_ident(id, bucket, minutes);
            let age = ((now - at).max(0.0) / 60.0).round();
            let mut item = json!({ "id": window_id, "label": window_label, "bucket": bucket, "windowMinutes": minutes,
                "observedAt": at, "ageMinutes": age });
            let current = match codex_fresh {
                Some(fresh) => at >= fresh,
                None => newest - at <= SUPERSEDED,
            };
            if reset > now && current {
                item["status"] = json!("current");
                item["usedPercent"] = json!(used);
                item["remainingPercent"] = json!((100.0 - used).max(0.0));
                item["resetsAt"] = json!(reset);
                item["resetsInMinutes"] = json!(((reset - now) / 60.0).round());
            } else {
                item["status"] = json!("not_reported");
                item["note"] = json!(if reset > now {
                    format!("Not reported since {age:.0} minutes ago; newer readings omit this window")
                } else {
                    format!("Not reported since {age:.0} minutes ago; that window has reset since")
                });
            }
            windows.push(item);
        }
        let limiting = windows
            .iter()
            .filter(|w| w["status"] == "current")
            .min_by(|a, b| {
                number(&a["remainingPercent"])
                    .unwrap_or(100.0)
                    .total_cmp(&number(&b["remainingPercent"]).unwrap_or(100.0))
            })
            .map_or(Value::Null, |w| w["id"].clone());
        let latest = newest.is_finite().then_some(newest);
        let age = latest.map(|at| ((now - at).max(0.0) / 60.0).round());
        let state = match (id, age) {
            (_, None) => "unavailable",
            ("codex", Some(_)) => {
                if codex_fresh.is_some()
                    && windows
                        .iter()
                        .any(|w| w["bucket"] == "codex" && w["status"] == "current")
                {
                    "available"
                } else {
                    "stale"
                }
            }
            (_, Some(minutes)) if minutes <= 30.0 => "available",
            _ => "stale",
        };
        // A count is shown only beside a fresh reading: a failed or stale read leaves it unknown.
        let reset_credits = if id == "codex" && state == "available" {
            data["resetCredits"].clone()
        } else {
            Value::Null
        };
        providers.push(
            json!({ "id": id, "label": label, "state": state, "observedAt": latest, "ageMinutes": age,
            "plan": data["plan"], "credits": data["credits"], "resetCredits": reset_credits, "limiting": limiting,
            "windows": windows }),
        );
    }
    json!({ "schema": 1, "capturedAt": now, "times": "unix seconds", "providers": providers,
        "note": "Read by Reframe: Codex from the Codex CLI's rate-limit read, Claude from the Claude Code status line, Antigravity from the agy status line (LLM Coordinator's inbox) while an agy session runs." })
}

/// The quota now: the store in `file` with the status line inboxes in `inbox` taken in and, when due, a new Codex
/// reading from `read_codex`; saved when it changed. Never fails: a failed read leaves the readings it has (stale once
/// old), and its reason is the answer's `codexError`.
pub fn quota(file: &Path, inbox: Option<&Path>, now: f64, read_codex: impl FnOnce() -> Result<Value, String>) -> Value {
    let mut store = load(file);
    let mut changed = inbox.is_some_and(|dir| ingest_inboxes(&mut store, dir));
    let mut error = None;
    if codex_due(&store, now) {
        changed = true;
        if let Err(why) = read_codex().and_then(|answer| ingest_codex(&mut store, &answer, now)) {
            codex_failed(&mut store, now);
            error = Some(why);
        }
    }
    if changed {
        let _ = save(file, &store);
    }
    let mut answer = summary(&store, now);
    if let Some(why) = error {
        answer["codexError"] = json!(why);
    }
    answer
}

/// The quota file of the profile `profile`.
pub fn file_in(profile: &Path) -> PathBuf {
    profile.join(FILE)
}

/// The installed official Codex CLI (npm's `@openai/codex`, its Windows binary), when there is exactly one.
pub fn codex_executable() -> Option<PathBuf> {
    let appdata = PathBuf::from(std::env::var_os("APPDATA")?);
    let mut found = Vec::new();
    for parent in [
        appdata.join("npm/node_modules/@openai"),
        appdata.join("npm/node_modules/@openai/codex/node_modules/@openai"),
    ] {
        for entry in fs::read_dir(parent).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with("codex") {
                let candidate = entry.path().join("vendor/x86_64-pc-windows-msvc/bin/codex.exe");
                if candidate.is_file() {
                    found.push(candidate);
                }
            }
        }
    }
    found.sort();
    found.dedup();
    (found.len() == 1).then(|| found.remove(0))
}

/// One read-only Codex quota read: the official CLI's app-server (hidden), `initialize`, then
/// `account/rateLimits/read`; the process is ended afterwards. Its answer's `result`.
pub fn read_codex(timeout: Duration) -> Result<Value, String> {
    let exe = codex_executable().ok_or("the official Codex CLI is not installed (or more than one is)")?;
    let mut command = Command::new(exe);
    command
        .args(["app-server", "--listen", "stdio://"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start the Codex CLI: {e}"))?;
    let deadline = Instant::now() + timeout;
    let (tx, lines) = mpsc::channel::<Vec<u8>>();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                match std::io::Read::take(&mut reader, MAX_INPUT).read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) if tx.send(line).is_err() => return,
                    Ok(_) => {}
                }
            }
        });
    }
    let result = (|| {
        let mut input = child.stdin.take().ok_or("no input pipe")?;
        let client = json!({ "clientInfo": { "name": "reframe_quota", "title": "Reframe quota", "version": "1" },
            "capabilities": { "experimentalApi": true } });
        rpc(&mut input, &lines, deadline, 1, "initialize", client)?;
        send(&mut input, &json!({ "method": "initialized", "params": {} }))?;
        rpc(
            &mut input,
            &lines,
            deadline,
            2,
            "account/rateLimits/read",
            json!({ "excludeResetCreditDetails": true }),
        )
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn send(input: &mut impl Write, value: &Value) -> Result<(), String> {
    writeln!(input, "{value}")
        .and_then(|_| input.flush())
        .map_err(|e| format!("the Codex CLI closed: {e}"))
}

/// One request and its answer's `result` (other lines, such as notifications, are passed over).
fn rpc(
    input: &mut impl Write,
    lines: &mpsc::Receiver<Vec<u8>>,
    deadline: Instant,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    send(input, &json!({ "id": id, "method": method, "params": params }))?;
    loop {
        let line = lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| format!("no answer from the Codex CLI to {method}"))?;
        let Ok(answer) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if answer["id"] != id {
            continue;
        }
        if answer.get("error").is_some() {
            return Err(format!(
                "the Codex CLI answered {method} with an error (not signed in?)"
            ));
        }
        return Ok(answer.get("result").cloned().unwrap_or_else(|| json!({})));
    }
}

#[cfg(test)]
mod tests;
