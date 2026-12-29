//! Per-hour, per-thread, per-model quota usage ledger and `overview.usage` query engine (U1–U10).

pub mod claude;
pub mod gemini;
pub mod pricing;
mod response;
pub mod store;
pub mod windows;

pub use response::build_usage_response;

#[cfg(test)]
mod audit_tests;
#[cfg(test)]
mod round2_tests;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::backward::history_path;
use crate::overview::Home;
use crate::titles::latest_title;

use claude::{
    file_fingerprint, file_fingerprint_len, file_tail_fingerprint, list_claude_files, scan_claude_transcript,
    ClaudeFile, ScanMode,
};
use gemini::{scan_gemini_db, GeminiDbError, GeminiDbReader};
use store::{decode_slice_key, update_ledger_delta, FileLedger, Ledger, PendingDelta, ThreadRecord, INITIAL_FILL_SECS};
use windows::{build_windows, QuotaReading, WEEKLY_WINDOW_SECS};

/// File name of the usage ledger in the profile folder.
pub const LEDGER_FILE: &str = "quota-usage.json";
/// Providers always returned by `overview.usage`, in display order.
pub(crate) const PROVIDERS: [&str; 3] = ["openai", "claude", "gemini"];
/// Backoff before the background worker retries a failed save on its own.
const SAVE_RETRY_BACKOFF: Duration = Duration::from_secs(60);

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

    /// All window start and end timestamps across providers, used to split hours cleanly (#883).
    pub fn all_boundaries(&self, now_sec: i64) -> Vec<i64> {
        let mut out = Vec::new();
        for id in PROVIDERS {
            let pw = build_windows(self.for_provider(id), WEEKLY_WINDOW_SECS, now_sec);
            out.extend(pw.boundaries);
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

struct State {
    config: Option<LedgerConfig>,
    /// (a) The ledger as last written to or read from disk.
    saved: Ledger,
    /// (b) Unsaved readings produced by this host since its last good write (#899, #880).
    pending: PendingDelta,
    filling: bool,
    retry_after: Option<Instant>,
    early_session: bool,
    pending_sessions: BTreeSet<String>,
    stop: bool,
    worker_started: bool,
}

impl State {
    /// Combined view `saved + pending` used for queries and as the base for incremental scans.
    fn effective_ledger(&self) -> Ledger {
        if self.pending.is_empty() {
            return self.saved.clone();
        }
        let mut combined = self.saved.clone();
        combined.apply_delta(&self.pending, Some(&self.saved));
        combined
    }
}

struct Inner {
    state: Mutex<State>,
    /// Serializes disk flushes (`pending` clone -> file write -> `saved` update) so `saved` never goes backwards
    /// (#899). Always acquired outside `state` lock; `state` lock is never held during file I/O.
    flush: Mutex<()>,
    wake: Condvar,
    gemini_reader: Arc<dyn GeminiDbReader>,
    threads_loader: Arc<dyn Fn() -> ThreadsSnapshot + Send + Sync>,
    quota_loader: Arc<dyn Fn() -> ProviderQuotaReadings + Send + Sync>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    on_start: fn(),
    retry_backoff: Duration,
    worker_passes: AtomicU64,
}

/// Outcome of refreshing one transcript or database file.
enum FileRefresh {
    Unchanged,
    Changed,
    Failed(io::Error),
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
                    saved: Ledger::default(),
                    pending: PendingDelta::default(),
                    filling: false,
                    retry_after: None,
                    early_session: false,
                    pending_sessions: BTreeSet::new(),
                    stop: false,
                    worker_started: false,
                }),
                flush: Mutex::new(()),
                wake: Condvar::new(),
                gemini_reader,
                threads_loader,
                quota_loader,
                clock: Arc::new(now_unix_ms),
                on_start,
                retry_backoff: SAVE_RETRY_BACKOFF,
                worker_passes: AtomicU64::new(0),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_retry_backoff(mut self, backoff: Duration) -> Self {
        Arc::get_mut(&mut self.inner).expect("unique").retry_backoff = backoff;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_clock(mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Arc::get_mut(&mut self.inner).expect("unique").clock = clock;
        self
    }

    #[cfg(test)]
    pub(crate) fn worker_passes(&self) -> u64 {
        self.inner.worker_passes.load(Ordering::Relaxed)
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
        let loaded = Ledger::load(&config.ledger_file).unwrap_or_default();
        state.filling = !loaded.initial_fill_complete;
        state.saved = loaded;
        state.pending = PendingDelta::default();
        state.retry_after = None;
        state.early_session = false;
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

    /// Queues a non-blocking refresh of one thread's files (U5: called when a session stops, exits or is disposed).
    pub fn refresh_session(&self, conversation_id: String) {
        if conversation_id.is_empty() {
            return;
        }
        let mut state = self.lock();
        if state.config.is_none() {
            return;
        }
        state.pending_sessions.insert(conversation_id);
        state.early_session = true;
        self.inner.wake.notify_all();
    }

    /// Synchronously reads and durably saves one conversation's usage (`overview.capture`, U5, #884).
    /// Never holds the state lock during file I/O so captures never wait for the first fill.
    pub fn capture_session(
        &self,
        session_id: &str,
        readings: &ProviderQuotaReadings,
        threads: &ThreadsSnapshot,
        now_ms: i64,
    ) -> io::Result<bool> {
        let (cfg, base) = {
            let state = self.lock();
            match state.config.clone() {
                Some(cfg) => (cfg, state.effective_ledger()),
                None => return Ok(false),
            }
        };
        let now_sec = now_ms.div_euclid(1000);
        let boundaries = readings.all_boundaries(now_sec);
        let (delta, read_error, _) =
            self.scan_sessions(&cfg, &base, &[session_id.to_owned()], &boundaries, threads, now_ms);
        self.commit_delta(&cfg, delta, now_sec)?;
        if let Some(err) = read_error {
            return Err(err);
        }
        Ok(true)
    }

    pub fn stop(&self) {
        self.lock().stop = true;
        self.inner.wake.notify_all();
    }

    /// Answers `overview.usage { hours }`: returns immediately with `filling: true` during the initial 8-day fill;
    /// otherwise scans changed files into `pending`, flushes to disk (waking the worker on failure), and responds.
    pub fn query_usage(
        &self,
        hours: u32,
        readings: &ProviderQuotaReadings,
        threads: &ThreadsSnapshot,
        now_sec: i64,
    ) -> Value {
        let (config, filling, base) = {
            let state = self.lock();
            (state.config.clone(), state.filling, state.effective_ledger())
        };
        if filling {
            let live_main = config.as_ref().map(live_main_sessions).unwrap_or_default();
            return build_usage_response(&base, hours, true, readings, threads, &live_main, now_sec);
        }
        let (ledger, live_main) = match config {
            Some(cfg) => {
                let boundaries = readings.all_boundaries(now_sec);
                let scan_started_ms = (self.inner.clock)();
                let delta = self.scan_all(&cfg, &base, &boundaries, threads, scan_started_ms, now_sec, false);
                let _ = self.commit_delta(&cfg, delta, now_sec);
                let effective = self.lock().effective_ledger();
                (effective, live_main_sessions(&cfg))
            }
            None => (base, BTreeSet::new()),
        };
        build_usage_response(&ledger, hours, false, readings, threads, &live_main, now_sec)
    }

    /// Merges `pass_delta` into `state.pending`, then serializes the disk flush under `self.inner.flush` (never
    /// holding `state` during file I/O) so `state.saved` never regresses across concurrent commits (#899).
    fn commit_delta(&self, cfg: &LedgerConfig, pass_delta: PendingDelta, now_sec: i64) -> io::Result<()> {
        if !pass_delta.is_empty() {
            let mut state = self.lock();
            if state.config.as_ref() != Some(cfg) {
                return Ok(());
            }
            state.pending.merge_from(pass_delta);
        }

        let _flush = self.inner.flush.lock().unwrap_or_else(|e| e.into_inner());
        let (to_flush, fallback) = {
            let state = self.lock();
            if state.config.as_ref() != Some(cfg) || state.pending.is_empty() {
                return Ok(());
            }
            (state.pending.clone(), state.saved.clone())
        };

        match update_ledger_delta(&cfg.ledger_file, now_sec, &to_flush, &fallback) {
            Ok(disk_saved) => {
                let mut state = self.lock();
                if state.config.as_ref() == Some(cfg) {
                    state.saved = disk_saved;
                    state.pending.remove_flushed(&to_flush);
                    if to_flush.initial_fill_complete {
                        state.filling = false;
                    }
                    if state.pending.is_empty() {
                        state.retry_after = None;
                    }
                }
                Ok(())
            }
            Err(err) => {
                let mut state = self.lock();
                if state.config.as_ref() == Some(cfg) {
                    state.retry_after = Some(Instant::now() + self.inner.retry_backoff);
                    self.inner.wake.notify_all();
                }
                Err(err)
            }
        }
    }

    fn run_worker(self) {
        (self.inner.on_start)();
        loop {
            let (cfg, do_fill, has_pending_delta, sessions, base) = {
                let mut state = self.lock();
                loop {
                    if state.stop {
                        return;
                    }
                    let has_sessions = !state.pending_sessions.is_empty();
                    let has_delta = !state.pending.is_empty();
                    let has_work = state.config.is_some() && (state.filling || has_delta || has_sessions);
                    if !has_work {
                        state = self.inner.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    let now = Instant::now();
                    if let Some(until) = state.retry_after {
                        if now < until && !(has_sessions && state.early_session) {
                            state = self
                                .inner
                                .wake
                                .wait_timeout(state, until.saturating_duration_since(now))
                                .unwrap_or_else(|e| e.into_inner())
                                .0;
                            continue;
                        }
                    }
                    break;
                }
                state.early_session = false;
                let cfg = state.config.clone().expect("config checked");
                let do_fill = state.filling;
                let has_delta = !state.pending.is_empty();
                let sessions: Vec<String> = std::mem::take(&mut state.pending_sessions).into_iter().collect();
                let base = state.effective_ledger();
                (cfg, do_fill, has_delta, sessions, base)
            };

            self.inner.worker_passes.fetch_add(1, Ordering::Relaxed);
            let now_ms = (self.inner.clock)();
            let now_sec = now_ms.div_euclid(1000);
            let threads = (self.inner.threads_loader)();
            let boundaries = (self.inner.quota_loader)().all_boundaries(now_sec);

            if do_fill {
                let delta = self.scan_all(&cfg, &base, &boundaries, &threads, now_ms, now_sec, true);
                let _ = self.commit_delta(&cfg, delta, now_sec);
            } else if !sessions.is_empty() {
                let (delta, read_err, failed_sessions) =
                    self.scan_sessions(&cfg, &base, &sessions, &boundaries, &threads, now_ms);
                let _ = self.commit_delta(&cfg, delta, now_sec);
                if !failed_sessions.is_empty() || read_err.is_some() {
                    let mut state = self.lock();
                    if state.config.as_ref() == Some(&cfg) {
                        for sid in failed_sessions {
                            state.pending_sessions.insert(sid);
                        }
                        state.retry_after = Some(Instant::now() + self.inner.retry_backoff);
                    }
                }
            } else if has_pending_delta {
                // Retry flushing pending unsaved deltas (from an earlier failed query, capture or worker pass).
                let _ = self.commit_delta(&cfg, PendingDelta::default(), now_sec);
            }
        }
    }

    /// Scans all Claude/ChatGPT and Gemini files against `base`, returning ONLY the changed files/threads delta.
    #[allow(clippy::too_many_arguments)]
    fn scan_all(
        &self,
        cfg: &LedgerConfig,
        base: &Ledger,
        boundaries: &[i64],
        threads: &ThreadsSnapshot,
        scan_started_ms: i64,
        now_sec: i64,
        mark_initial_complete: bool,
    ) -> PendingDelta {
        let mut delta = PendingDelta::default();
        let default_cutoff = (now_sec - INITIAL_FILL_SECS).div_euclid(3600) * 3600;

        for file in dedup_claude_files(list_claude_files(&cfg.homes)) {
            let _ = refresh_claude_file(
                base,
                &mut delta,
                &file,
                default_cutoff,
                boundaries,
                threads,
                scan_started_ms,
            );
        }
        if let Some(agy_home) = &cfg.agy_home {
            for (session_id, db_path) in list_gemini_dbs(agy_home) {
                let _ = refresh_gemini_file(
                    base,
                    &mut delta,
                    &session_id,
                    &db_path,
                    self.inner.gemini_reader.as_ref(),
                    default_cutoff,
                    boundaries,
                    threads,
                    scan_started_ms,
                );
            }
        }
        collect_thread_name_updates(base, &mut delta, threads, scan_started_ms);
        if mark_initial_complete && !base.initial_fill_complete {
            delta.initial_fill_complete = true;
        }
        delta
    }

    /// Scans only the files belonging to `sessions` against `base`, returning their delta and any read failures.
    fn scan_sessions(
        &self,
        cfg: &LedgerConfig,
        base: &Ledger,
        sessions: &[String],
        boundaries: &[i64],
        threads: &ThreadsSnapshot,
        scan_started_ms: i64,
    ) -> (PendingDelta, Option<io::Error>, Vec<String>) {
        let now_sec = scan_started_ms.div_euclid(1000);
        let wanted: BTreeSet<&str> = sessions.iter().map(String::as_str).collect();
        let mut delta = PendingDelta::default();
        let mut read_error: Option<io::Error> = None;
        let mut failed_sessions: Vec<String> = Vec::new();
        let default_cutoff = (now_sec - INITIAL_FILL_SECS).div_euclid(3600) * 3600;

        for file in dedup_claude_files(list_claude_files(&cfg.homes)) {
            if !wanted.contains(file.session_id.as_str()) {
                continue;
            }
            if let FileRefresh::Failed(e) = refresh_claude_file(
                base,
                &mut delta,
                &file,
                default_cutoff,
                boundaries,
                threads,
                scan_started_ms,
            ) {
                if read_error.is_none() {
                    read_error = Some(e);
                }
                failed_sessions.push(file.session_id);
            }
        }
        if let Some(agy_home) = &cfg.agy_home {
            for sid in sessions {
                let db_path = agy_home.join("conversations").join(format!("{sid}.db"));
                if !db_path.is_file() {
                    continue;
                }
                if let FileRefresh::Failed(e) = refresh_gemini_file(
                    base,
                    &mut delta,
                    sid,
                    &db_path,
                    self.inner.gemini_reader.as_ref(),
                    default_cutoff,
                    boundaries,
                    threads,
                    scan_started_ms,
                ) {
                    if read_error.is_none() {
                        read_error = Some(e);
                    }
                    failed_sessions.push(sid.clone());
                }
            }
        }
        for sid in sessions {
            if let Some(tm) = threads.threads.get(sid) {
                let current = base.threads.get(sid);
                let needs_update = current.is_none_or(|rec| {
                    scan_started_ms > rec.updated_at_ms
                        && ((tm.name.is_some() && rec.name != tm.name)
                            || (tm.provider.is_some() && rec.provider != tm.provider))
                });
                if needs_update && (tm.name.is_some() || tm.provider.is_some()) {
                    delta.record_thread(
                        sid.clone(),
                        ThreadRecord {
                            name: tm.name.clone(),
                            provider: tm.provider.clone(),
                            updated_at_ms: scan_started_ms,
                        },
                    );
                }
            }
        }
        (delta, read_error, failed_sessions)
    }
}

/// Deduplicates live Claude/ChatGPT files that share the same opaque key (e.g. two homes or a move in progress),
/// keeping the one with the latest `mtime_ms` (U2, #876).
pub fn dedup_claude_files(files: Vec<ClaudeFile>) -> Vec<ClaudeFile> {
    let mut best: BTreeMap<String, (u64, u64, ClaudeFile)> = BTreeMap::new();
    for file in files {
        let (mtime, size) = file_stamp(&file.path).unwrap_or((0, 0));
        match best.get(&file.key) {
            Some((prev_mtime, prev_size, _)) if (mtime, size) <= (*prev_mtime, *prev_size) => {}
            _ => {
                best.insert(file.key.clone(), (mtime, size, file));
            }
        }
    }
    best.into_values().map(|(_, _, f)| f).collect()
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

/// Collects the conversation ids whose main transcript or Gemini `.db` currently exists on disk (for `gone`, #885).
pub fn live_main_sessions(cfg: &LedgerConfig) -> BTreeSet<String> {
    let mut live = BTreeSet::new();
    for f in list_claude_files(&cfg.homes) {
        if !f.is_subagent {
            live.insert(f.session_id);
        }
    }
    if let Some(agy_home) = &cfg.agy_home {
        for (sid, _) in list_gemini_dbs(agy_home) {
            live.insert(sid);
        }
    }
    live
}

fn file_stamp_io(path: &Path) -> io::Result<(u64, u64)> {
    let meta = fs::metadata(path)?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64);
    Ok((mtime, meta.len()))
}

fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    file_stamp_io(path).ok()
}

/// Checks if a window boundary falls strictly inside an hour already stored in `entry` and has not been applied yet.
fn needs_boundary_resplit(entry: &FileLedger, boundaries: &[i64]) -> Option<i64> {
    let mut earliest: Option<i64> = None;
    for &b in boundaries {
        let hour = b.div_euclid(3600) * 3600;
        if b == hour || entry.boundaries_applied.contains(&b) {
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

/// Replaces applied boundary marks for all rescanned hours (`>= cutoff`) with the boundaries actually used (#883).
fn replace_applied_boundaries(entry: &mut FileLedger, cutoff: i64, boundaries: &[i64]) {
    entry.boundaries_applied.retain(|&b| b.div_euclid(3600) * 3600 < cutoff);
    for &b in boundaries {
        let hour = b.div_euclid(3600) * 3600;
        if b != hour && hour >= cutoff && !entry.boundaries_applied.contains(&b) {
            entry.boundaries_applied.push(b);
        }
    }
}

fn refresh_claude_file(
    base: &Ledger,
    delta: &mut PendingDelta,
    file: &ClaudeFile,
    default_cutoff: i64,
    boundaries: &[i64],
    threads: &ThreadsSnapshot,
    scan_started_ms: i64,
) -> FileRefresh {
    let (mtime_ms, size) = match file_stamp_io(&file.path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return FileRefresh::Unchanged,
        Err(e) => return FileRefresh::Failed(e),
    };
    let (h_mtime, h_size) = history_path(&file.path)
        .as_deref()
        .and_then(file_stamp)
        .unwrap_or((0, 0));
    let (fp, fp_len) = match file_fingerprint(&file.path) {
        Ok(s) => s,
        Err(e) => return FileRefresh::Failed(e),
    };
    let (tail_fp, tail_fp_len) = match file_tail_fingerprint(&file.path, size) {
        Ok(s) => s,
        Err(e) => return FileRefresh::Failed(e),
    };

    let existing = base.files.get(&file.key);
    let resplit = existing.and_then(|e| needs_boundary_resplit(e, boundaries));
    let unchanged = existing.is_some_and(|e| {
        e.mtime_ms == mtime_ms
            && e.size == size
            && e.fingerprint == fp
            && e.fingerprint_len == fp_len
            && e.tail_fingerprint == tail_fp
            && e.tail_fingerprint_len == tail_fp_len
            && e.history_mtime_ms == h_mtime
            && e.history_size == h_size
            && resplit.is_none()
    });
    if unchanged {
        return FileRefresh::Unchanged;
    }

    // Decide scan mode and cutoff (#900, #879):
    // - (a) GrownOnly: strictly grew (`size > prev.size`), start AND previous-end fingerprints match, history unchanged.
    //   Equal size with a new stamp, shrink, or changed start/previous-end is a rewrite.
    // - (b) FullWithHistory: history changed or rewrite; rewrite without history growing restarts from default_cutoff.
    let (mode, cutoff, reset_last_hour) = match existing {
        None => (ScanMode::FullWithHistory, default_cutoff, true),
        Some(prev) => {
            let history_changed = prev.history_mtime_ms != h_mtime || prev.history_size != h_size;
            let history_grew = h_size > prev.history_size;
            let same_start = if prev.fingerprint_len == 0 {
                true
            } else if prev.fingerprint_len == fp_len {
                prev.fingerprint == fp
            } else if size >= prev.fingerprint_len {
                match file_fingerprint_len(&file.path, prev.fingerprint_len) {
                    Ok((pfp, plen)) => pfp == prev.fingerprint && plen == prev.fingerprint_len,
                    Err(e) => return FileRefresh::Failed(e),
                }
            } else {
                false
            };
            let same_prev_end = if size > prev.size && prev.tail_fingerprint_len > 0 {
                match file_tail_fingerprint(&file.path, prev.size) {
                    Ok((tfp, tlen)) => tfp == prev.tail_fingerprint && tlen == prev.tail_fingerprint_len,
                    Err(e) => return FileRefresh::Failed(e),
                }
            } else {
                true
            };
            let grew_only = !history_changed && size > prev.size && same_start && same_prev_end;
            let only_resplit =
                !history_changed && prev.mtime_ms == mtime_ms && prev.size == size && same_start && resplit.is_some();
            if grew_only || only_resplit {
                let base_h = prev.last_hour.unwrap_or(default_cutoff);
                let c = resplit.map_or(base_h, |r| base_h.min(r));
                (ScanMode::GrownOnly, c, false)
            } else if !history_grew {
                (ScanMode::FullWithHistory, default_cutoff, true)
            } else {
                let base_h = prev.last_hour.unwrap_or(default_cutoff);
                let c = resplit.map_or(base_h, |r| base_h.min(r));
                (ScanMode::FullWithHistory, c, false)
            }
        }
    };

    let scan = match scan_claude_transcript(&file.path, cutoff, boundaries, mode) {
        Ok(s) => s,
        Err(e) => return FileRefresh::Failed(e),
    };

    let mut entry = FileLedger {
        provider_hint: file.provider_hint.clone(),
        session_id: file.session_id.clone(),
        is_subagent: file.is_subagent,
        boundaries_applied: existing.map(|e| e.boundaries_applied.clone()).unwrap_or_default(),
        ..FileLedger::default()
    };
    entry.apply_scan(cutoff, scan.buckets);
    entry.last_hour = if reset_last_hour {
        scan.newest_hour
    } else {
        match (existing.and_then(|e| e.last_hour), scan.newest_hour) {
            (Some(p), Some(n)) => Some(p.max(n)),
            (p, n) => n.or(p),
        }
    };
    entry.mtime_ms = mtime_ms;
    entry.size = size;
    entry.fingerprint = fp;
    entry.fingerprint_len = fp_len;
    entry.tail_fingerprint = tail_fp;
    entry.tail_fingerprint_len = tail_fp_len;
    entry.history_mtime_ms = h_mtime;
    entry.history_size = h_size;
    entry.updated_at_ms = scan_started_ms;
    replace_applied_boundaries(&mut entry, cutoff, boundaries);
    delta.record_file(file.key.clone(), entry);

    if !file.is_subagent {
        let prev_rec = base.threads.get(&file.session_id);
        if let Some(tm) = threads.threads.get(&file.session_id) {
            if prev_rec.is_none_or(|r| scan_started_ms > r.updated_at_ms) {
                delta.record_thread(
                    file.session_id.clone(),
                    ThreadRecord {
                        name: tm.name.clone(),
                        provider: tm.provider.clone(),
                        updated_at_ms: scan_started_ms,
                    },
                );
            }
        } else if prev_rec.is_none_or(|r| r.name.is_none()) {
            if let Some(title) = read_transcript_title(&file.path) {
                delta.record_thread(
                    file.session_id.clone(),
                    ThreadRecord {
                        name: Some(title),
                        provider: prev_rec.and_then(|r| r.provider.clone()),
                        updated_at_ms: scan_started_ms,
                    },
                );
            }
        }
    }
    FileRefresh::Changed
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
    base: &Ledger,
    delta: &mut PendingDelta,
    session_id: &str,
    db_path: &Path,
    reader: &dyn GeminiDbReader,
    default_cutoff: i64,
    boundaries: &[i64],
    threads: &ThreadsSnapshot,
    scan_started_ms: i64,
) -> FileRefresh {
    let (mtime_ms, size) = match file_stamp_io(db_path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return FileRefresh::Unchanged,
        Err(e) => return FileRefresh::Failed(e),
    };
    let wal_path = {
        let mut s = db_path.as_os_str().to_os_string();
        s.push("-wal");
        PathBuf::from(s)
    };
    let (w_mtime, w_size) = file_stamp(&wal_path).unwrap_or((0, 0));

    let existing = base.files.get(session_id);
    let resplit = existing.and_then(|e| needs_boundary_resplit(e, boundaries));
    let unchanged = existing.is_some_and(|e| {
        e.mtime_ms == mtime_ms
            && e.size == size
            && e.history_mtime_ms == w_mtime
            && e.history_size == w_size
            && resplit.is_none()
    });
    if unchanged {
        return FileRefresh::Unchanged;
    }

    let cutoff = match (existing.and_then(|e| e.last_hour), resplit) {
        (Some(last), Some(r)) => last.min(r),
        (Some(last), None) => last,
        (None, _) => default_cutoff,
    };

    let scan = match scan_gemini_db(db_path, reader, cutoff, boundaries) {
        Ok(scan) => scan,
        Err(GeminiDbError::Busy) => return FileRefresh::Failed(io::Error::other("gemini database is busy")),
        Err(GeminiDbError::Other(msg)) => return FileRefresh::Failed(io::Error::other(msg)),
    };

    let mut entry = FileLedger {
        provider_hint: "gemini".into(),
        session_id: session_id.to_owned(),
        is_subagent: false,
        boundaries_applied: existing.map(|e| e.boundaries_applied.clone()).unwrap_or_default(),
        ..FileLedger::default()
    };
    entry.apply_scan(cutoff, scan.buckets);
    entry.last_hour = match (existing.and_then(|e| e.last_hour), scan.newest_hour) {
        (Some(p), Some(n)) => Some(p.max(n)),
        (p, n) => n.or(p),
    };
    entry.mtime_ms = mtime_ms;
    entry.size = size;
    entry.history_mtime_ms = w_mtime;
    entry.history_size = w_size;
    entry.updated_at_ms = scan_started_ms;
    replace_applied_boundaries(&mut entry, cutoff, boundaries);
    delta.record_file(session_id.to_owned(), entry);

    let prev_rec = base.threads.get(session_id);
    if prev_rec.is_none_or(|r| scan_started_ms > r.updated_at_ms) {
        delta.record_thread(
            session_id.to_owned(),
            ThreadRecord {
                name: threads
                    .threads
                    .get(session_id)
                    .and_then(|t| t.name.clone())
                    .or_else(|| prev_rec.and_then(|r| r.name.clone())),
                provider: Some("gemini".into()),
                updated_at_ms: scan_started_ms,
            },
        );
    }
    FileRefresh::Changed
}

fn collect_thread_name_updates(
    base: &Ledger,
    delta: &mut PendingDelta,
    threads: &ThreadsSnapshot,
    scan_started_ms: i64,
) {
    for (sid, tm) in &threads.threads {
        if let Some(rec) = base.threads.get(sid) {
            if scan_started_ms > rec.updated_at_ms {
                let name_changed = tm.name.is_some() && rec.name != tm.name;
                let prov_changed = tm.provider.is_some() && rec.provider != tm.provider;
                if name_changed || prov_changed {
                    delta.record_thread(
                        sid.clone(),
                        ThreadRecord {
                            name: tm.name.clone().or_else(|| rec.name.clone()),
                            provider: tm.provider.clone().or_else(|| rec.provider.clone()),
                            updated_at_ms: scan_started_ms,
                        },
                    );
                }
            }
        }
    }
}

pub fn now_unix_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
