//! Reframe's own subscription quota monitor, ported from LLM Coordinator's usage monitor
//! (https://github.com/Darkaxt/llm-coordinator, native-rust/src/usage). The quota of each provider, per window:
//!
//! - Codex: the installed official Codex CLI's `app-server`, asked `account/rateLimits/read` (read only: no model turn,
//!   no login, no account identity kept), when the last reading is older than [`CODEX_REREAD`];
//! - Claude: the `rate_limits` of Claude Code's status line input (the host's `StatusLine` hooks, and LLM Coordinator's
//!   status line inbox for Claude Code run outside reframe);
//! - Antigravity: LLM Coordinator's agy status line inbox (agy's own status line command writes it).
//!
//! The latest observation of each window is kept in `<profile>/quota.json`, which the host (the shell's meters and the
//! status lines) and the thread tools (request_audit) share: each writer changes it under a short lock file, re-reading
//! it first, so no writer's observation is lost; one Codex read runs at a time per profile. [`summary`] answers with the
//! shape of `coordinator-client usage quota` (`providers[]` with `windows`, `state`, `resetCredits`). A window whose
//! reset passed without a newer observation is `not_reported`, never current or unused.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Map, Value};

/// The file, in the profile folder.
pub const FILE: &str = "quota.json";
/// A Codex reading older than this is read again when the quota is asked for.
pub const CODEX_REREAD: f64 = 240.0;
/// A failed Codex read is not tried again before this (counted from its end).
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
/// Larger inbox files or answer lines are refused.
const MAX_INPUT: u64 = 4 * 1024 * 1024;
/// How long quota change readings are kept (U7: 35 days).
const HISTORY_SECONDS: f64 = 35.0 * 86_400.0;
/// A reset time moving forward (or backward) by more than this counts as a different window (U7).
const RESET_JUMP_SECONDS: f64 = 3600.0;
/// Minimum drop (in percentage points) required alongside falling below half to count as a reset (U7).
const RESET_MIN_DROP: f64 = 2.0;
/// How long a writer waits for the store's lock.
const LOCK_WAIT: Duration = Duration::from_secs(2);
/// How long a caller waits for another's Codex read: its whole deadline and more.
const REFRESH_WAIT: Duration = Duration::from_secs(CODEX_TIMEOUT.as_secs() + 30);

mod refused;
pub use refused::refuse;

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}

/// Seconds since the epoch (milliseconds are taken too).
fn seconds(value: &Value) -> Option<f64> {
    number(value).map(|n| if n > 1e12 { n / 1000.0 } else { n })
}

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// The store: `{ schema: 1, providers: { <id>: { windows: { "<bucket>:<minutes>": { bucket, window, reset, at,
/// used } }, readAt?, failedAt?, error?, plan?, credits?, resetCredits?, refused? } } }`. No file is an empty store; a file that
/// cannot be read is an error (so that it is never replaced by what little the caller knows); one that is not a store
/// (never written by this) is an empty one.
pub fn read_store(file: &Path) -> Result<Value, String> {
    let empty = || json!({ "schema": 1, "providers": {} });
    match fs::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice::<Value>(&bytes)
            .ok()
            .filter(|v| v["schema"] == 1 && v["providers"].is_object())
            .unwrap_or_else(empty)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(empty()),
        Err(e) => Err(format!("cannot read {}: {e}", file.display())),
    }
}

/// The store, or an empty one when it cannot be read (tests only: callers use read_store).
#[cfg(test)]
pub fn load(file: &Path) -> Value {
    read_store(file).unwrap_or_else(|_| json!({ "schema": 1, "providers": {} }))
}

/// Written whole, through a file of its own beside it (another process may read it meanwhile), removed on failure.
pub(crate) fn save(file: &Path, store: &Value) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = file.with_extension(format!(
        "json.{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = fs::write(&temp, serde_json::to_vec(store).unwrap_or_default()).and_then(|_| fs::rename(&temp, file));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// A lock: the sidecar file `path` held open without sharing, so that no other process or thread opens it until this
/// is dropped (a holder that dies releases it with its handles). The file itself stays.
#[derive(Debug)]
struct Lock(#[allow(dead_code)] fs::File);

/// Takes the lock `path`, waiting up to `wait` while another holds it.
fn lock(path: PathBuf, wait: Duration) -> Result<Lock, String> {
    let until = Instant::now() + wait;
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    loop {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        match options.open(&path) {
            Ok(file) => return Ok(Lock(file)),
            // ERROR_SHARING_VIOLATION: held by another; ERROR_ACCESS_DENIED: being created or closed meanwhile.
            Err(e) if matches!(e.raw_os_error(), Some(32 | 5)) && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(e) if matches!(e.raw_os_error(), Some(32 | 5)) => {
                return Err(format!("{} stayed locked", path.display()))
            }
            Err(e) => return Err(format!("cannot lock {}: {e}", path.display())),
        }
    }
}

/// Changes the store in `file` by `change` (whether it changed something) under its lock, on what the file holds now,
/// and saves it when changed. The store after the change, and whether it could be locked, read and saved; when not,
/// the file is left as it was and the change is only in the store given back.
pub fn update(file: &Path, change: impl FnOnce(&mut Value) -> bool) -> (Value, Result<(), String>) {
    let held = lock(file.with_extension("json.lock"), LOCK_WAIT);
    let (mut store, read) = match read_store(file) {
        Ok(store) => (store, Ok(())),
        Err(why) => (json!({ "schema": 1, "providers": {} }), Err(why)),
    };
    let changed = change(&mut store);
    let saved = (|| {
        let _lock = held?;
        read?;
        if changed {
            save(file, &store).map_err(|e| format!("cannot save {}: {e}", file.display()))?;
        }
        Ok(())
    })();
    (store, saved)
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

/// One recorded reading of a quota window (U7).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuotaSample {
    pub at: f64,
    pub used: f64,
    pub reset: f64,
}

/// Whether `candidate_reset` belongs to an earlier window than `known_reset` (more than an hour before it, U7).
pub fn is_earlier_window(known_reset: f64, candidate_reset: f64) -> bool {
    candidate_reset < known_reset - RESET_JUMP_SECONDS
}

/// Whether `next` starts a new window after `prev` (U7): a reset time more than an hour later (only when the use
/// before it was above 0, so a rolling reset on an unused window is no reset), or a use that fell by 2 points or
/// more to less than half (idle threads repeat old readings, so a small fall is no reset).
pub fn is_reset(prev: &QuotaSample, next: &QuotaSample) -> bool {
    (prev.used > 0.0 && next.reset - prev.reset > RESET_JUMP_SECONDS)
        || (prev.used - next.used >= RESET_MIN_DROP && next.used < prev.used * 0.5)
}

/// The recorded readings of `window_key` (e.g. `codex:10080`) for `provider_id`, oldest first.
/// Appends the current window reading when it is newer than the last recorded history entry (and not an earlier
/// window), so `used` and `at` stay up to date even for sub-0.5% increments.
pub fn window_history(store: &Value, provider_id: &str, window_key: &str) -> Vec<QuotaSample> {
    let data = &store["providers"][provider_id];
    let mut samples: Vec<QuotaSample> = data["history"][window_key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(QuotaSample {
                at: number(&row["at"])?,
                used: number(&row["used"])?,
                reset: number(&row["reset"])?,
            })
        })
        .collect();
    samples.sort_by(|a, b| a.at.total_cmp(&b.at));
    let current = &data["windows"][window_key];
    if let (Some(at), Some(used), Some(reset)) = (
        number(&current["at"]),
        number(&current["used"]),
        number(&current["reset"]),
    ) {
        let cur = QuotaSample { at, used, reset };
        let append = match samples.last() {
            None => true,
            Some(last) => cur.at > last.at && !is_earlier_window(last.reset, cur.reset),
        };
        if append {
            samples.push(cur);
        }
    }
    samples
}

/// One window's observation; an older one than what is kept changes nothing. Whether it changed the store.
fn observe(store: &mut Value, id: &str, bucket: &str, window: i64, reset: f64, used: f64, at: f64) -> bool {
    let clamped = used.clamp(0.0, 100.0);
    let key = format!("{bucket}:{window}");
    let prov = provider(store, id);
    let windows = prov.get_mut("windows").and_then(Value::as_object_mut).expect("windows");
    if windows
        .get(&key)
        .and_then(|kept| number(&kept["at"]))
        .is_some_and(|kept| kept >= at)
    {
        return false;
    }
    let next = json!({ "bucket": bucket, "window": window, "reset": reset, "at": at, "used": clamped });
    windows.insert(key.clone(), next);
    if window == 10080 {
        record_history(prov, &key, at, clamped, reset);
    }
    true
}

/// Appends to `history[key]` on every upward change of the used share or on a reset (keeping the window peak so the
/// reset rule sees it, #882), ignoring readings from an earlier window (reset >1 h before the last known one) and
/// pruning entries older than 35 days.
fn record_history(prov: &mut Map<String, Value>, key: &str, at: f64, used: f64, reset: f64) {
    if !prov.get("history").is_some_and(Value::is_object) {
        prov.insert("history".into(), json!({}));
    }
    let history = prov.get_mut("history").and_then(Value::as_object_mut).expect("history");
    if !history.get(key).is_some_and(Value::is_array) {
        history.insert(key.to_owned(), json!([]));
    }
    let list = history.get_mut(key).and_then(Value::as_array_mut).expect("list");
    let cutoff = at - HISTORY_SECONDS;
    list.retain(|row| number(&row["at"]).is_some_and(|t| t >= cutoff));
    let next = QuotaSample { at, used, reset };
    let record = match list.last() {
        None => true,
        Some(last) => {
            let prev = QuotaSample {
                at: number(&last["at"]).unwrap_or(0.0),
                used: number(&last["used"]).unwrap_or(0.0),
                reset: number(&last["reset"]).unwrap_or(0.0),
            };
            if is_earlier_window(prev.reset, next.reset) {
                false
            } else {
                is_reset(&prev, &next) || next.used > prev.used + 1e-6
            }
        }
    };
    if record {
        list.push(json!({ "at": at, "used": used, "reset": reset }));
    }
}

/// Codex's `account/rateLimits/read` answer, received at `at`: each limit's primary and secondary window, its plan and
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
    codex.remove("error");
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

/// A failed Codex read, ended at `at`: the readings stay (stale once old) and the reason is kept until a read works.
pub fn codex_failed(store: &mut Value, at: f64, why: &str) {
    let codex = provider(store, "codex");
    codex.insert("failedAt".into(), json!(at));
    codex.insert("error".into(), json!(why));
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
        let mut bytes = Vec::new();
        fs::File::open(dir.join(name))
            .ok()?
            .take(MAX_INPUT + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_INPUT {
            return None;
        }
        let record: Value = serde_json::from_slice(&bytes).ok()?;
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

/// The reason the last Codex read failed, while no read has worked since.
fn codex_error(store: &Value) -> Option<&str> {
    let codex = &store["providers"]["codex"];
    let failed = number(&codex["failedAt"])?;
    number(&codex["readAt"])
        .is_none_or(|read| failed > read)
        .then(|| codex["error"].as_str().unwrap_or("the Codex read failed"))
}

fn window_ident(provider: &str, bucket: &str, minutes: i64) -> (String, String) {
    let (id, label) = match minutes {
        300 => ("five-hour".to_string(), "5-hour".to_string()),
        10080 => ("weekly".to_string(), "Weekly".to_string()),
        n => (format!("{n}m"), format!("{n}-minute")),
    };
    // The main bucket keeps the plain ids; Codex's further limits and Antigravity's groups carry their bucket.
    if bucket == provider {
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
        // Codex is read whole: a window its last successful read did not have is no longer current.
        let codex_read = (id == "codex").then(|| number(&data["readAt"])).flatten();
        let codex_fresh = codex_read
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
            let current = match (id, codex_read) {
                ("codex", Some(read)) => at >= read,
                ("codex", None) => false,
                _ => newest - at <= SUPERSEDED,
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
        let mut item = json!({ "id": id, "label": label, "state": state, "observedAt": latest, "ageMinutes": age,
            "plan": data["plan"], "credits": data["credits"], "resetCredits": reset_credits, "limiting": limiting,
            "windows": windows });
        if let Some(refused) = refused::holds(data, newest, now) {
            item["refused"] = refused;
        }
        providers.push(item);
    }
    let mut answer = json!({ "schema": 1, "capturedAt": now, "times": "unix seconds", "providers": providers,
        "note": "Read by Reframe: Codex from the Codex CLI's rate-limit read, Claude from the Claude Code status line, Antigravity from the agy status line (LLM Coordinator's inbox) while an agy session runs." });
    if let Some(why) = codex_error(store) {
        answer["codexError"] = json!(why);
    }
    answer
}

/// The quota as one line for a thread's prompt (`summary`'s answer): each provider's current windows as the percent
/// left, rounded down to 5 so that small changes do not make a new line; a provider without a current reading says
/// so. Codex's further limits (other buckets) are left out, as request_audit's seats leave them. With it, the same
/// line without the readings' ages, which tells whether the figures changed. None without any current window.
pub fn note(summary: &Value) -> Option<(String, String)> {
    let mut parts = Vec::new();
    let mut figures = Vec::new();
    let mut any = false;
    for provider in summary["providers"].as_array().into_iter().flatten() {
        let (Some(id), Some(label)) = (provider["id"].as_str(), provider["label"].as_str()) else {
            continue;
        };
        let windows: Vec<String> = provider["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["status"] == "current" && (id != "codex" || w["bucket"] == "codex"))
            .filter_map(|w| {
                let left = number(&w["remainingPercent"])?;
                Some(format!(
                    "{} {}%",
                    w["label"].as_str()?.to_lowercase(),
                    (left / 5.0).floor() as i64 * 5
                ))
            })
            .collect();
        if windows.is_empty() {
            parts.push(format!("{label} not read lately"));
            figures.push(format!("{label} not read lately"));
        } else {
            any = true;
            // An older reading says how old it is (rounded to the hour past one, so it does not change every minute).
            let age = match number(&provider["ageMinutes"]) {
                Some(m) if provider["state"] != "available" && m >= 60.0 => {
                    format!(" (read {:.0} h ago)", (m / 60.0).floor())
                }
                Some(_) if provider["state"] != "available" => " (read under an hour ago)".to_string(),
                _ => String::new(),
            };
            parts.push(format!("{label} {}{age}", windows.join(", ")));
            figures.push(format!("{label} {}", windows.join(", ")));
        }
    }
    any.then(|| {
        (
            format!(
                "[Reframe: subscription quota left now (percent left, rounded down to 5), as Reframe reads it; this replaces any earlier quota figure in this conversation: {}.]",
                parts.join("; ")
            ),
            figures.join("; "),
        )
    })
}

/// The quota now (`clock`: unix seconds): the store in `file` with the status line inboxes in `inbox` taken in and,
/// when due, a new Codex reading from `read_codex` (one at a time per profile: a caller that finds a read running waits
/// for it and takes its result). Never fails: a failed read leaves the readings it has (stale once old), and its
/// reason is the answer's `codexError` until a read works; a store that could not be saved is the answer's
/// `storeError`.
pub fn quota(
    file: &Path,
    inbox: Option<&Path>,
    clock: &dyn Fn() -> f64,
    read_codex: impl FnOnce() -> Result<Value, String>,
) -> Value {
    let (mut store, mut saved) = update(file, |store| inbox.is_some_and(|dir| ingest_inboxes(store, dir)));
    let mut refresh = None;
    if codex_due(&store, clock()) {
        match lock(file.with_extension("json.refresh"), REFRESH_WAIT) {
            // Another caller may have read it meanwhile; a store that cannot be read says nothing of when Codex was last
            // read (or failed), so the CLI is not asked then.
            Ok(_refresh) => match read_store(file) {
                Err(why) => saved = saved.and(Err(why)),
                Ok(now) if !codex_due(&now, clock()) => store = now,
                Ok(_) => {
                    let read = read_codex();
                    let at = clock();
                    (store, saved) = update(file, |store| {
                        if let Err(why) = read.and_then(|answer| ingest_codex(store, &answer, at)) {
                            codex_failed(store, at, &why);
                        }
                        true
                    });
                }
            },
            // No read could be made: for request_audit, as a failed read (without saying so in the store).
            Err(why) => refresh = Some(format!("the Codex read could not start: {why}")),
        }
    }
    let mut answer = summary(&store, clock());
    if let Some(why) = refresh {
        answer["codexError"] = json!(why);
    }
    if let Err(why) = saved {
        answer["storeError"] = json!(why);
    }
    answer
}

/// request_audit's reading: an error while no current weekly Codex figure is left and the last Codex read failed, could
/// not start, or the store could not be read or saved (none of those is low quota). With one (its
/// provider may be stale: the reset time still holds), either error is only a warning.
pub fn require_codex(answer: Value) -> Result<Value, String> {
    let codex = answer["providers"]
        .as_array()
        .and_then(|p| p.iter().find(|p| p["id"] == "codex"));
    let current = |codex: &Value| {
        codex["windows"].as_array().is_some_and(|windows| {
            windows.iter().any(|w| {
                w["bucket"] == "codex"
                    && w["status"] == "current"
                    && w["windowMinutes"] == 10080
                    && w["remainingPercent"].is_number()
            })
        })
    };
    if codex.is_some_and(|codex| codex["state"] == "available" || current(codex)) {
        return Ok(answer);
    }
    match answer["codexError"].as_str().or(answer["storeError"].as_str()) {
        Some(why) => Err(why.to_string()),
        None => Ok(answer),
    }
}

/// The quota file of the profile `profile`.
pub fn file_in(profile: &Path) -> PathBuf {
    profile.join(FILE)
}

/// The installed official Codex CLI's Windows binary, in npm's global `@openai/codex` package (its platform package,
/// nested or hoisted, or an older release's own vendor folder), when there is exactly one.
pub fn codex_executable() -> Option<PathBuf> {
    let global = PathBuf::from(std::env::var_os("APPDATA")?).join("npm/node_modules/@openai");
    let binary = "vendor/x86_64-pc-windows-msvc/bin/codex.exe";
    let mut found: Vec<PathBuf> = [
        global.join("codex/node_modules/@openai/codex-win32-x64").join(binary),
        global.join("codex-win32-x64").join(binary),
        global.join("codex").join(binary),
    ]
    .iter()
    .filter(|p| p.is_file())
    .filter_map(|p| fs::canonicalize(p).ok())
    .collect();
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
    // Its lines, a few at a time; the reader ends at the output's end, at a line over MAX_INPUT or when no longer read.
    let (tx, lines) = mpsc::sync_channel::<Vec<u8>>(16);
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                match (&mut reader).take(MAX_INPUT + 1).read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) if line.len() as u64 > MAX_INPUT => return,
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
    // Ended in any case (killing one that already exited is refused, which is fine); its exit is waited for.
    let _ = child.kill();
    let ended = child.wait().map_err(|e| format!("the Codex CLI did not end: {e}"));
    drop(lines);
    result.and_then(|answer| ended.map(|_| answer))
}

fn send(input: &mut impl Write, value: &Value) -> Result<(), String> {
    writeln!(input, "{value}")
        .and_then(|_| input.flush())
        .map_err(|e| format!("the Codex CLI closed: {e}"))
}

/// One request and its answer's `result` (other lines, such as notifications, are passed over), by `deadline`.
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
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("no answer from the Codex CLI to {method} in time"));
        }
        let line = lines.recv_timeout(left).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => format!("no answer from the Codex CLI to {method} in time"),
            mpsc::RecvTimeoutError::Disconnected => format!("the Codex CLI closed before answering {method}"),
        })?;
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
