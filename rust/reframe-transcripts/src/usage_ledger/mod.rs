//! Per-hour, per-thread, per-model quota usage ledger and `overview.usage` query engine (U1–U10).

pub mod claude;
pub mod gemini;
pub mod pricing;
pub mod store;
pub mod windows;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::backward::history_path;
use crate::overview::Home;
use crate::titles::latest_title;

use claude::{list_claude_files, scan_claude_transcript, ClaudeFile};
use gemini::{scan_gemini_db, GeminiDbError, GeminiDbReader};
use pricing::{cost_units, normalize_provider, provider_for_model, rates_for};
use store::{decode_slice_key, update_ledger, Bucket, FileLedger, Ledger, INITIAL_FILL_SECS};
use windows::{build_windows, segment_for, QuotaReading, WEEKLY_WINDOW_SECS};

/// File name of the usage ledger in the profile folder.
pub const LEDGER_FILE: &str = "quota-usage.json";
/// Providers always returned by `overview.usage`, in display order.
const PROVIDERS: [&str; 3] = ["openai", "claude", "gemini"];

/// Configuration passed from `overview.configure` (plus agy home).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerConfig {
    pub ledger_file: PathBuf,
    pub homes: Vec<Home>,
    pub agy_home: Option<PathBuf>,
}

/// Thread metadata from `<profile>/threads.json`.
#[derive(Debug, Clone, Default)]
pub struct ThreadMetaInput {
    pub name: Option<String>,
    pub provider: Option<String>,
    pub is_wsl: bool,
}

/// Snapshot of `<profile>/threads.json` keyed by conversation id.
#[derive(Debug, Clone, Default)]
pub struct ThreadsSnapshot {
    pub threads: BTreeMap<String, ThreadMetaInput>,
    pub has_wsl: bool,
}

/// Weekly quota history readings per provider (from `reframe_services::usage`).
#[derive(Debug, Clone, Default)]
pub struct ProviderQuotaReadings {
    pub openai: Vec<QuotaReading>,
    pub claude: Vec<QuotaReading>,
    pub gemini: Vec<QuotaReading>,
}

impl ProviderQuotaReadings {
    fn for_provider(&self, id: &str) -> &[QuotaReading] {
        match id {
            "openai" => &self.openai,
            "claude" => &self.claude,
            "gemini" => &self.gemini,
            _ => &[],
        }
    }

    fn all_resets(&self, now_sec: i64) -> Vec<i64> {
        let mut out = Vec::new();
        for id in PROVIDERS {
            let pw = build_windows(self.for_provider(id), WEEKLY_WINDOW_SECS, now_sec);
            out.extend(pw.resets);
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

struct State {
    config: Option<LedgerConfig>,
    ledger: Ledger,
    filling: bool,
    pending_sessions: BTreeSet<String>,
    stop: bool,
    worker_started: bool,
}

struct Inner {
    state: Mutex<State>,
    wake: Condvar,
    gemini_reader: Arc<dyn GeminiDbReader>,
    threads_loader: Arc<dyn Fn() -> ThreadsSnapshot + Send + Sync>,
    quota_loader: Arc<dyn Fn() -> ProviderQuotaReadings + Send + Sync>,
    on_start: fn(),
}

/// Manages the quota usage ledger, its background initial fill and U5 session refreshes.
#[derive(Clone)]
pub struct UsageLedger {
    inner: Arc<Inner>,
}

impl UsageLedger {
    pub fn new(
        gemini_reader: Arc<dyn GeminiDbReader>,
        threads_loader: Arc<dyn Fn() -> ThreadsSnapshot + Send + Sync>,
        quota_loader: Arc<dyn Fn() -> ProviderQuotaReadings + Send + Sync>,
        on_start: fn(),
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    config: None,
                    ledger: Ledger::default(),
                    filling: false,
                    pending_sessions: BTreeSet::new(),
                    stop: false,
                    worker_started: false,
                }),
                wake: Condvar::new(),
                gemini_reader,
                threads_loader,
                quota_loader,
                on_start,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Configures the ledger file and homes. Loads the existing ledger and, if the initial 8-day fill has not
    /// completed yet, starts it in the background at background priority (U6).
    pub fn configure(&self, config: LedgerConfig) {
        let mut state = self.lock();
        if state.config.as_ref() == Some(&config) {
            return;
        }
        let loaded = Ledger::load(&config.ledger_file);
        state.filling = !loaded.initial_fill_complete;
        state.ledger = loaded;
        state.config = Some(config);
        if !state.worker_started {
            state.worker_started = true;
            let me = self.clone();
            std::thread::Builder::new()
                .name("quota-usage".into())
                .spawn(move || me.run_worker())
                .expect("quota-usage thread");
        }
        self.inner.wake.notify_all();
    }

    /// Queues a non-blocking refresh of one thread's files (U5: called when a session stops working or exits).
    pub fn refresh_session(&self, conversation_id: String) {
        if conversation_id.is_empty() {
            return;
        }
        let mut state = self.lock();
        if state.config.is_none() {
            return;
        }
        state.pending_sessions.insert(conversation_id);
        self.inner.wake.notify_all();
    }

    pub fn stop(&self) {
        self.lock().stop = true;
        self.inner.wake.notify_all();
    }

    /// Answers `overview.usage { hours }`: returns immediately with `filling: true` during the initial 8-day fill;
    /// otherwise refreshes changed files incrementally and builds the response.
    pub fn query_usage(
        &self,
        hours: u32,
        readings: &ProviderQuotaReadings,
        threads: &ThreadsSnapshot,
        now_sec: i64,
    ) -> Value {
        let (config, filling, snapshot) = {
            let state = self.lock();
            (state.config.clone(), state.filling, state.ledger.clone())
        };
        if filling {
            return build_usage_response(&snapshot, hours, true, readings, threads, now_sec);
        }
        let ledger = match config {
            Some(cfg) => {
                let resets = readings.all_resets(now_sec);
                let updated = self.refresh_all(&cfg, &resets, threads, now_sec, false);
                let mut state = self.lock();
                if state.config.as_ref() == Some(&cfg) {
                    state.ledger = updated.clone();
                }
                updated
            }
            None => snapshot,
        };
        build_usage_response(&ledger, hours, false, readings, threads, now_sec)
    }

    fn run_worker(self) {
        (self.inner.on_start)();
        loop {
            let (cfg, do_fill, sessions) = {
                let mut state = self.lock();
                loop {
                    if state.stop {
                        return;
                    }
                    let has_work = state.config.is_some() && (state.filling || !state.pending_sessions.is_empty());
                    if has_work {
                        break;
                    }
                    state = self.inner.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                let cfg = state.config.clone().expect("config checked");
                let do_fill = state.filling;
                let sessions: Vec<String> = std::mem::take(&mut state.pending_sessions).into_iter().collect();
                (cfg, do_fill, sessions)
            };

            let now_sec = now_unix_sec();
            let threads = (self.inner.threads_loader)();
            let resets = (self.inner.quota_loader)().all_resets(now_sec);

            if do_fill {
                let updated = self.refresh_all(&cfg, &resets, &threads, now_sec, true);
                let mut state = self.lock();
                if state.config.as_ref() == Some(&cfg) {
                    state.ledger = updated;
                    state.filling = false;
                }
            } else if !sessions.is_empty() {
                let updated = self.refresh_sessions(&cfg, &sessions, &resets, &threads, now_sec);
                let mut state = self.lock();
                if state.config.as_ref() == Some(&cfg) {
                    state.ledger = updated;
                }
            }
        }
    }

    /// Scans all Claude/ChatGPT and Gemini files incrementally (or back 8 days on initial fill) and saves under lock.
    fn refresh_all(
        &self,
        cfg: &LedgerConfig,
        resets: &[i64],
        threads: &ThreadsSnapshot,
        now_sec: i64,
        mark_initial_complete: bool,
    ) -> Ledger {
        let mut working = {
            let state = self.lock();
            state.ledger.clone()
        };
        let mut changed = false;
        let default_cutoff = (now_sec - INITIAL_FILL_SECS).div_euclid(3600) * 3600;

        for file in list_claude_files(&cfg.homes) {
            if refresh_claude_file(&mut working, &file, default_cutoff, resets, threads, now_sec) {
                changed = true;
            }
        }
        if let Some(agy_home) = &cfg.agy_home {
            for (session_id, db_path) in list_gemini_dbs(agy_home) {
                if refresh_gemini_file(
                    &mut working,
                    &session_id,
                    &db_path,
                    self.inner.gemini_reader.as_ref(),
                    default_cutoff,
                    resets,
                    threads,
                    now_sec,
                ) {
                    changed = true;
                }
            }
        }
        if update_thread_names(&mut working, threads) {
            changed = true;
        }
        if mark_initial_complete && !working.initial_fill_complete {
            working.initial_fill_complete = true;
            changed = true;
        }
        if changed {
            working.updated_at = now_sec;
            match update_ledger(&cfg.ledger_file, now_sec, |disk| {
                disk.merge_from(&working);
            }) {
                Ok(saved) => saved,
                Err(_) => {
                    working.prune(now_sec);
                    working
                }
            }
        } else {
            working
        }
    }

    /// Refreshes only the files belonging to `sessions` (U5).
    fn refresh_sessions(
        &self,
        cfg: &LedgerConfig,
        sessions: &[String],
        resets: &[i64],
        threads: &ThreadsSnapshot,
        now_sec: i64,
    ) -> Ledger {
        let wanted: BTreeSet<&str> = sessions.iter().map(String::as_str).collect();
        let mut working = {
            let state = self.lock();
            state.ledger.clone()
        };
        let mut changed = false;
        let default_cutoff = (now_sec - INITIAL_FILL_SECS).div_euclid(3600) * 3600;

        for file in list_claude_files(&cfg.homes) {
            if wanted.contains(file.session_id.as_str())
                && refresh_claude_file(&mut working, &file, default_cutoff, resets, threads, now_sec)
            {
                changed = true;
            }
        }
        if let Some(agy_home) = &cfg.agy_home {
            for sid in sessions {
                let db_path = agy_home.join("conversations").join(format!("{sid}.db"));
                if db_path.is_file()
                    && refresh_gemini_file(
                        &mut working,
                        sid,
                        &db_path,
                        self.inner.gemini_reader.as_ref(),
                        default_cutoff,
                        resets,
                        threads,
                        now_sec,
                    )
                {
                    changed = true;
                }
            }
        }
        if update_thread_names(&mut working, threads) {
            changed = true;
        }
        if changed {
            working.updated_at = now_sec;
            match update_ledger(&cfg.ledger_file, now_sec, |disk| {
                disk.merge_from(&working);
            }) {
                Ok(saved) => saved,
                Err(_) => {
                    working.prune(now_sec);
                    working
                }
            }
        } else {
            working
        }
    }
}

/// Lists `<agy_home>/conversations/<conversation_id>.db`.
pub fn list_gemini_dbs(agy_home: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(agy_home.join("conversations")) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|ft| ft.is_file()) && path.extension().and_then(|e| e.to_str()) == Some("db") {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                out.push((stem.to_owned(), path));
            }
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64);
    Some((mtime, meta.len()))
}

/// Checks if a reset falls strictly inside an hour already stored in `entry` and has not been applied yet.
fn needs_reset_resplit(entry: &FileLedger, resets: &[i64]) -> Option<i64> {
    let mut earliest: Option<i64> = None;
    for &r in resets {
        let hour = r.div_euclid(3600) * 3600;
        if r == hour || entry.resets_applied.contains(&r) {
            continue;
        }
        let has_hour = entry
            .buckets
            .keys()
            .any(|k| decode_slice_key(k).is_some_and(|(h, _)| h == hour));
        if has_hour {
            earliest = Some(earliest.map_or(hour, |e| e.min(hour)));
        }
    }
    earliest
}

fn record_applied_resets(entry: &mut FileLedger, cutoff: i64, resets: &[i64]) {
    for &r in resets {
        let hour = r.div_euclid(3600) * 3600;
        if r != hour && hour >= cutoff && !entry.resets_applied.contains(&r) {
            entry.resets_applied.push(r);
        }
    }
}

fn refresh_claude_file(
    ledger: &mut Ledger,
    file: &ClaudeFile,
    default_cutoff: i64,
    resets: &[i64],
    threads: &ThreadsSnapshot,
    now_sec: i64,
) -> bool {
    let Some((mtime_ms, size)) = file_stamp(&file.path) else {
        return false;
    };
    let (h_mtime, h_size) = history_path(&file.path)
        .as_deref()
        .and_then(file_stamp)
        .unwrap_or((0, 0));

    let key = file.path.to_string_lossy().into_owned();
    let existing = ledger.files.get(&key);
    let resplit = existing.and_then(|e| needs_reset_resplit(e, resets));
    let unchanged = existing.is_some_and(|e| {
        e.mtime_ms == mtime_ms
            && e.size == size
            && e.history_mtime_ms == h_mtime
            && e.history_size == h_size
            && resplit.is_none()
    });
    if unchanged {
        return false;
    }

    let cutoff = match (existing.and_then(|e| e.last_hour), resplit) {
        (Some(last), Some(r)) => last.min(r),
        (Some(last), None) => last,
        (None, _) => default_cutoff,
    };

    let Ok(scan) = scan_claude_transcript(&file.path, cutoff, resets) else {
        return false;
    };

    let entry = ledger.files.entry(key).or_insert_with(|| FileLedger {
        provider_hint: file.provider_hint.clone(),
        session_id: file.session_id.clone(),
        is_subagent: file.is_subagent,
        ..FileLedger::default()
    });
    entry.apply_scan(cutoff, scan.buckets);
    if let Some(newest) = scan.newest_hour {
        entry.last_hour = Some(entry.last_hour.map_or(newest, |prev| prev.max(newest)));
    }
    entry.mtime_ms = mtime_ms;
    entry.size = size;
    entry.history_mtime_ms = h_mtime;
    entry.history_size = h_size;
    entry.updated_at = now_sec;
    record_applied_resets(entry, cutoff, resets);

    // Record transcript title if threads.json has no name for this session (main transcript only).
    if !file.is_subagent {
        let rec = ledger.threads.entry(file.session_id.clone()).or_default();
        if let Some(tm) = threads.threads.get(&file.session_id) {
            if tm.name.is_some() {
                rec.name.clone_from(&tm.name);
            }
            if tm.provider.is_some() {
                rec.provider.clone_from(&tm.provider);
            }
        } else if rec.name.is_none() {
            rec.name = read_transcript_title(&file.path);
        }
    }
    true
}

/// Reads the last 512 KiB of a Claude transcript to extract its latest custom/AI title.
fn read_transcript_title(path: &Path) -> Option<String> {
    const TAIL_BYTES: u64 = 512 * 1024;
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf).ok()?;
    latest_title(&String::from_utf8_lossy(&buf))
}

#[allow(clippy::too_many_arguments)]
fn refresh_gemini_file(
    ledger: &mut Ledger,
    session_id: &str,
    db_path: &Path,
    reader: &dyn GeminiDbReader,
    default_cutoff: i64,
    resets: &[i64],
    threads: &ThreadsSnapshot,
    now_sec: i64,
) -> bool {
    let Some((mtime_ms, size)) = file_stamp(db_path) else {
        return false;
    };
    let wal_path = {
        let mut s = db_path.as_os_str().to_os_string();
        s.push("-wal");
        PathBuf::from(s)
    };
    let (w_mtime, w_size) = file_stamp(&wal_path).unwrap_or((0, 0));

    let key = db_path.to_string_lossy().into_owned();
    let existing = ledger.files.get(&key);
    let resplit = existing.and_then(|e| needs_reset_resplit(e, resets));
    let unchanged = existing.is_some_and(|e| {
        e.mtime_ms == mtime_ms
            && e.size == size
            && e.history_mtime_ms == w_mtime
            && e.history_size == w_size
            && resplit.is_none()
    });
    if unchanged {
        return false;
    }

    let cutoff = match (existing.and_then(|e| e.last_hour), resplit) {
        (Some(last), Some(r)) => last.min(r),
        (Some(last), None) => last,
        (None, _) => default_cutoff,
    };

    let scan = match scan_gemini_db(db_path, reader, cutoff, resets) {
        Ok(scan) => scan,
        Err(GeminiDbError::Busy) | Err(GeminiDbError::Other(_)) => return false,
    };

    let entry = ledger.files.entry(key).or_insert_with(|| FileLedger {
        provider_hint: "gemini".into(),
        session_id: session_id.to_owned(),
        is_subagent: false,
        ..FileLedger::default()
    });
    entry.apply_scan(cutoff, scan.buckets);
    if let Some(newest) = scan.newest_hour {
        entry.last_hour = Some(entry.last_hour.map_or(newest, |prev| prev.max(newest)));
    }
    entry.mtime_ms = mtime_ms;
    entry.size = size;
    entry.history_mtime_ms = w_mtime;
    entry.history_size = w_size;
    entry.updated_at = now_sec;
    record_applied_resets(entry, cutoff, resets);

    let rec = ledger.threads.entry(session_id.to_owned()).or_default();
    rec.provider = Some("gemini".into());
    if let Some(tm) = threads.threads.get(session_id) {
        if tm.name.is_some() {
            rec.name.clone_from(&tm.name);
        }
    }
    true
}

fn update_thread_names(ledger: &mut Ledger, threads: &ThreadsSnapshot) -> bool {
    let mut changed = false;
    for (sid, tm) in &threads.threads {
        if let Some(rec) = ledger.threads.get_mut(sid) {
            if tm.name.is_some() && rec.name != tm.name {
                rec.name.clone_from(&tm.name);
                changed = true;
            }
            if tm.provider.is_some() && rec.provider != tm.provider {
                rec.provider.clone_from(&tm.provider);
                changed = true;
            }
        }
    }
    changed
}

/// Resolves the provider (`openai`, `claude`, `gemini`) for one cell.
fn cell_provider(model: &str, file: &FileLedger, ledger: &Ledger, threads: &ThreadsSnapshot) -> &'static str {
    if let Some(p) = provider_for_model(model) {
        return p;
    }
    if let Some(p) = threads
        .threads
        .get(&file.session_id)
        .and_then(|t| t.provider.as_deref())
    {
        return normalize_provider(p);
    }
    if let Some(p) = ledger.threads.get(&file.session_id).and_then(|t| t.provider.as_deref()) {
        return normalize_provider(p);
    }
    normalize_provider(&file.provider_hint)
}

/// Builds the exact `overview.usage` JSON response for `hours` (1..=840) at `now_sec`.
pub fn build_usage_response(
    ledger: &Ledger,
    hours: u32,
    filling: bool,
    readings: &ProviderQuotaReadings,
    threads: &ThreadsSnapshot,
    now_sec: i64,
) -> Value {
    let hours = i64::from(hours.clamp(1, 840));
    let current_hour = now_sec.div_euclid(3600) * 3600;
    let to = current_hour + 3600;
    let from = to - hours * 3600;

    // Aggregate buckets by (provider, hour, since, session_id, model) across all files (main + subagents).
    // Track which conversation ids still have a main transcript or database on disk (for `gone`).
    type CellKey = (&'static str, i64, i64, String, String);
    let mut all_cells: BTreeMap<CellKey, Bucket> = BTreeMap::new();
    let mut existing_main_sessions: BTreeSet<&str> = BTreeSet::new();
    for (path, file) in &ledger.files {
        if !file.is_subagent && Path::new(path).is_file() {
            existing_main_sessions.insert(file.session_id.as_str());
        }
        for (slice_str, models) in &file.buckets {
            let Some((hour, since)) = decode_slice_key(slice_str) else {
                continue;
            };
            for (model, bucket) in models {
                if bucket.is_empty() {
                    continue;
                }
                let prov = cell_provider(model, file, ledger, threads);
                all_cells
                    .entry((prov, hour, since, file.session_id.clone(), model.clone()))
                    .or_default()
                    .add(bucket);
            }
        }
    }

    let mut providers_out = Vec::with_capacity(PROVIDERS.len());
    for &prov_id in &PROVIDERS {
        let pw = build_windows(readings.for_provider(prov_id), WEEKLY_WINDOW_SECS, now_sec);
        // Compute total cost units per window segment over ALL ledger entries in that window (not only `from..to`).
        let mut seg_units = vec![0.0_f64; pw.segments.len()];
        let mut unknown_models: BTreeSet<String> = BTreeSet::new();

        for ((p, _hour, since, _sid, model), bucket) in &all_cells {
            if *p != prov_id {
                continue;
            }
            let (rates, known) = rates_for(prov_id, model);
            let units = cost_units(
                &rates,
                bucket.input,
                bucket.cached,
                bucket.write_5m,
                bucket.write_1h,
                bucket.output,
            );
            if let Some(idx) = segment_for(&pw.segments, *since) {
                seg_units[idx] += units;
                if !known {
                    unknown_models.insert(model.clone());
                }
            }
        }

        let mut provider_threads: BTreeMap<String, Value> = BTreeMap::new();
        let mut cells_out: Vec<Value> = Vec::new();
        for ((p, hour, since, sid, model), bucket) in &all_cells {
            if *p != prov_id || *hour < from || *hour >= to {
                continue;
            }
            let (rates, known) = rates_for(prov_id, model);
            if !known {
                unknown_models.insert(model.clone());
            }
            let units = cost_units(
                &rates,
                bucket.input,
                bucket.cached,
                bucket.write_5m,
                bucket.write_1h,
                bucket.output,
            );
            let percent: Value = match segment_for(&pw.segments, *since) {
                Some(idx) => {
                    let seg = pw.segments[idx];
                    let total = seg_units[idx];
                    if total > 0.0 && total.is_finite() {
                        json!((seg.used * (units / total)).clamp(0.0, 100.0))
                    } else {
                        json!(0.0)
                    }
                }
                None => Value::Null,
            };

            provider_threads.entry(sid.clone()).or_insert_with(|| {
                let live = threads.threads.get(sid);
                let name = live
                    .and_then(|t| t.name.clone())
                    .or_else(|| ledger.threads.get(sid).and_then(|r| r.name.clone()));
                let gone = live.is_none() && !existing_main_sessions.contains(sid.as_str());
                json!({
                    "name": name,
                    "sessionId": sid,
                    "gone": gone,
                })
            });

            cells_out.push(json!({
                "hour": hour,
                "thread": sid,
                "model": model,
                "requests": bucket.requests,
                "input": bucket.input,
                "cached": bucket.cached,
                "written": bucket.write_5m + bucket.write_1h,
                "output": bucket.output,
                "units": units,
                "percent": percent,
            }));
        }

        let window_json = match pw.current {
            Some(seg) => json!({ "start": seg.start, "reset": seg.reset, "used": seg.used, "at": seg.at }),
            None => Value::Null,
        };
        let resets_in_range: Vec<i64> = pw.resets.into_iter().filter(|&r| r >= from && r < to).collect();

        providers_out.push(json!({
            "id": prov_id,
            "window": window_json,
            "resets": resets_in_range,
            "unknownModels": unknown_models.into_iter().collect::<Vec<_>>(),
            "threads": provider_threads,
            "cells": cells_out,
        }));
    }

    let missing: Vec<&str> = if threads.has_wsl { vec!["wsl"] } else { Vec::new() };
    json!({
        "from": from,
        "to": to,
        "filling": filling,
        "updatedAt": ledger.updated_at,
        "missing": missing,
        "providers": providers_out,
    })
}

pub fn now_unix_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
