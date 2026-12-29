//! Per-hour, per-thread, per-model quota usage ledger and `overview.usage` query engine (U1–U10).

pub mod claude;
pub mod gemini;
pub mod pricing;
mod refresh;
mod response;
pub mod store;
pub mod windows;

pub use refresh::{dedup_claude_files, list_gemini_dbs, live_main_sessions};
pub use response::build_usage_response;

#[cfg(test)]
mod audit_tests;
#[cfg(test)]
mod round2_tests;
#[cfg(test)]
mod round3_tests;
#[cfg(test)]
mod round5_tests;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::overview::Home;

use claude::list_claude_files;
use gemini::GeminiDbReader;
use refresh::{collect_thread_name_updates, refresh_claude_file, refresh_gemini_file};
use store::{next_pending_seq, update_ledger_delta, Ledger, PendingDelta, ThreadRecord, INITIAL_FILL_SECS};
use windows::{build_windows, QuotaReading, WEEKLY_WINDOW_SECS};

/// File name of the usage ledger in the profile folder.
pub const LEDGER_FILE: &str = "quota-usage.json";
/// Providers always returned by `overview.usage`, in display order.
pub(crate) const PROVIDERS: [&str; 3] = ["openai", "claude", "gemini"];
/// Backoff before the background worker retries a failed save on its own.
const SAVE_RETRY_BACKOFF: Duration = Duration::from_secs(60);
/// Maximum CAS commit/rescan attempts per call before deferring remaining conflicts to the worker retry (#880).
const MAX_CAS_ATTEMPTS: usize = 4;

/// Homes passed from `overview.configure` (plus agy home). The ledger file path is bound to the profile at startup
/// and never changes (#899).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerConfig {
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

/// Snapshot of `<profile>/threads.json` keyed by conversation id, with the list's own `updated` timestamp (#880).
#[derive(Debug, Clone, Default)]
pub struct ThreadsSnapshot {
    pub threads: BTreeMap<String, ThreadMetaInput>,
    pub has_wsl: bool,
    pub updated_ms: Option<i64>,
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
        combined.apply_pending_in_memory(&self.pending);
        combined
    }
}

struct Inner {
    /// Bound once to the host's profile folder at startup; never switched (#899).
    ledger_file: PathBuf,
    state: Mutex<State>,
    /// Serializes disk flushes (`pending` clone -> CAS write -> `saved` update) so `saved` never goes backwards
    /// (#899). Always acquired outside `state` lock; `state` lock is never held during file I/O.
    flush: Mutex<()>,
    wake: Condvar,
    gemini_reader: Arc<dyn GeminiDbReader>,
    threads_loader: Arc<dyn Fn() -> ThreadsSnapshot + Send + Sync>,
    quota_loader: Arc<dyn Fn() -> ProviderQuotaReadings + Send + Sync>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    file_identity: fn(&File) -> (u32, u64),
    on_start: fn(),
    retry_backoff: Duration,
    worker_passes: AtomicU64,
}

/// Outcome of refreshing one transcript or database file.
enum FileRefresh {
    Unchanged,
    Changed,
    Gone,
    Failed(io::Error),
}

/// Manages the quota usage ledger, its background initial fill and U5 session refreshes.
#[derive(Clone)]
pub struct UsageLedger {
    inner: Arc<Inner>,
}

impl UsageLedger {
    pub fn new(
        ledger_file: PathBuf,
        gemini_reader: Arc<dyn GeminiDbReader>,
        threads_loader: Arc<dyn Fn() -> ThreadsSnapshot + Send + Sync>,
        quota_loader: Arc<dyn Fn() -> ProviderQuotaReadings + Send + Sync>,
        on_start: fn(),
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                ledger_file,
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
                file_identity: |_| (0, 0),
                on_start,
                retry_backoff: SAVE_RETRY_BACKOFF,
                worker_passes: AtomicU64::new(0),
            }),
        }
    }

    /// Configures a platform file-identity reader (e.g. `GetFileInformationByHandle` on Windows, #879).
    pub fn with_file_identity(mut self, file_identity: fn(&File) -> (u32, u64)) -> Self {
        Arc::get_mut(&mut self.inner).expect("unique").file_identity = file_identity;
        self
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

    /// Configures the transcript homes. On the first call, loads the host's profile ledger and starts the background
    /// worker (U6); subsequent calls update homes only and keep all unsaved state intact (#899).
    pub fn configure(&self, config: LedgerConfig) {
        {
            let mut state = self.lock();
            if state.config.as_ref() == Some(&config) {
                return;
            }
            if state.config.is_some() {
                state.config = Some(config);
                self.inner.wake.notify_all();
                return;
            }
        }
        let loaded = Ledger::load(&self.inner.ledger_file).unwrap_or_default();
        let mut state = self.lock();
        if state.config.as_ref() == Some(&config) {
            return;
        }
        if state.config.is_some() {
            state.config = Some(config);
            self.inner.wake.notify_all();
            return;
        }
        state.filling = !loaded.initial_fill_complete;
        state.saved = loaded;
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
    /// Never holds the state lock during file I/O; resolves CAS conflicts by re-scanning outside the lock (#880)
    /// and returns `Ok(true)` only once the entry is settled on disk with no read or commit errors.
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
        self.commit_delta(&cfg, delta, &boundaries, threads, now_sec)?;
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
    /// otherwise scans changed files into `pending`, flushes via CAS (waking the worker on failure), and responds.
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
                let delta = self.scan_all(&cfg, &base, &boundaries, threads, now_sec * 1000, now_sec, false);
                let _ = self.commit_delta(&cfg, delta, &boundaries, threads, now_sec);
                let effective = self.lock().effective_ledger();
                (effective, live_main_sessions(&cfg))
            }
            None => (base, BTreeSet::new()),
        };
        build_usage_response(&ledger, hours, false, readings, threads, &live_main, now_sec)
    }

    /// Merges `pass_delta` into `state.pending`, then serializes CAS flushes under `self.inner.flush` (never holding
    /// `state` or the disk lock while reading transcripts, #880, #899). On conflict, releases the disk lock, re-scans
    /// only the conflicted files from the current on-disk record (or marks gone files for state-order resolution), and
    /// retries up to `MAX_CAS_ATTEMPTS`.
    fn commit_delta(
        &self,
        cfg: &LedgerConfig,
        pass_delta: PendingDelta,
        boundaries: &[i64],
        threads: &ThreadsSnapshot,
        now_sec: i64,
    ) -> io::Result<()> {
        if !pass_delta.is_empty() {
            self.lock().pending.merge_from(pass_delta);
        }

        let _flush = self.inner.flush.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..MAX_CAS_ATTEMPTS {
            let (to_flush, fallback) = {
                let state = self.lock();
                if state.pending.is_empty() {
                    return Ok(());
                }
                (state.pending.clone(), state.saved.clone())
            };

            let outcome = match update_ledger_delta(&self.inner.ledger_file, now_sec, &to_flush, &fallback) {
                Ok(o) => o,
                Err(err) => {
                    let mut state = self.lock();
                    state.retry_after = Some(Instant::now() + self.inner.retry_backoff);
                    self.inner.wake.notify_all();
                    return Err(err);
                }
            };

            {
                let mut state = self.lock();
                state.saved = outcome.disk.clone();
                state
                    .pending
                    .remove_settled(&to_flush, &outcome.settled_files, &outcome.disk);
                if to_flush.initial_fill_complete {
                    state.filling = false;
                }
                if state.pending.is_empty() {
                    state.retry_after = None;
                }
            }

            if outcome.conflicts.is_empty() {
                return Ok(());
            }
            if attempt + 1 == MAX_CAS_ATTEMPTS {
                let mut state = self.lock();
                state.retry_after = Some(Instant::now() + self.inner.retry_backoff);
                self.inner.wake.notify_all();
                return Err(io::Error::other("ledger conflict after retries"));
            }

            let cur_cfg = self.lock().config.clone().unwrap_or_else(|| cfg.clone());
            self.resolve_conflicts(
                &cur_cfg,
                &outcome.disk,
                &outcome.conflicts,
                &to_flush,
                boundaries,
                threads,
                now_sec,
            )?;
        }
        Ok(())
    }

    /// Re-scans only conflicted file keys against `disk` outside both `state` and disk locks (#880).
    /// Acts on `state.pending` only when the entry's host-local `seq` still matches `flushed`; if another in-host
    /// pass updated `key` meanwhile, leaves that newer entry for the next attempt. Vanished files (`None` or
    /// `FileRefresh::Gone`) are marked `force_if_later_state` so the next commit settles them by file state order.
    #[allow(clippy::too_many_arguments)]
    fn resolve_conflicts(
        &self,
        cfg: &LedgerConfig,
        disk: &Ledger,
        conflicts: &[String],
        flushed: &PendingDelta,
        boundaries: &[i64],
        threads: &ThreadsSnapshot,
        now_sec: i64,
    ) -> io::Result<()> {
        let now_ms = now_sec * 1000;
        let default_cutoff = (now_sec - INITIAL_FILL_SECS).div_euclid(3600) * 3600;
        let wanted: BTreeSet<&str> = conflicts.iter().map(String::as_str).collect();
        let claude_by_key: BTreeMap<String, claude::ClaudeFile> = dedup_claude_files(list_claude_files(&cfg.homes))
            .into_iter()
            .filter(|f| wanted.contains(f.key.as_str()))
            .map(|f| (f.key.clone(), f))
            .collect();

        for key in conflicts {
            let Some(flushed_seq) = flushed.files.get(key).map(|f| f.seq) else {
                continue;
            };
            let mut rescanned = PendingDelta::default();
            let outcome = if let Some(file) = claude_by_key.get(key) {
                Some(refresh_claude_file(
                    disk,
                    &mut rescanned,
                    file,
                    default_cutoff,
                    boundaries,
                    threads,
                    self.inner.file_identity,
                    now_ms,
                ))
            } else {
                cfg.agy_home
                    .as_ref()
                    .map(|h| h.join("conversations").join(format!("{key}.db")))
                    .filter(|p| p.is_file())
                    .map(|db_path| {
                        refresh_gemini_file(
                            disk,
                            &mut rescanned,
                            key,
                            &db_path,
                            self.inner.gemini_reader.as_ref(),
                            default_cutoff,
                            boundaries,
                            threads,
                            now_ms,
                        )
                    })
            };

            let mut state = self.lock();
            if state.pending.files.get(key).is_none_or(|cur| cur.seq != flushed_seq) {
                continue;
            }
            match outcome {
                Some(FileRefresh::Unchanged) => {
                    state.pending.files.remove(key);
                }
                Some(FileRefresh::Changed) => {
                    if let Some(pf) = rescanned.files.remove(key) {
                        state.pending.replace_file(key.clone(), pf);
                    }
                    for (sid, rec) in rescanned.threads {
                        state.pending.record_thread(sid, rec);
                    }
                }
                Some(FileRefresh::Failed(err)) => {
                    state.retry_after = Some(Instant::now() + self.inner.retry_backoff);
                    self.inner.wake.notify_all();
                    return Err(err);
                }
                Some(FileRefresh::Gone) | None => {
                    if let Some(cur) = state.pending.files.get_mut(key) {
                        cur.force_if_later_state = true;
                        cur.needs_rescan = false;
                        cur.seq = next_pending_seq();
                    }
                }
            }
        }
        Ok(())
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
                let _ = self.commit_delta(&cfg, delta, &boundaries, &threads, now_sec);
            } else if !sessions.is_empty() {
                let (delta, read_err, failed_sessions) =
                    self.scan_sessions(&cfg, &base, &sessions, &boundaries, &threads, now_ms);
                let _ = self.commit_delta(&cfg, delta, &boundaries, &threads, now_sec);
                if !failed_sessions.is_empty() || read_err.is_some() {
                    let mut state = self.lock();
                    for sid in failed_sessions {
                        state.pending_sessions.insert(sid);
                    }
                    state.retry_after = Some(Instant::now() + self.inner.retry_backoff);
                }
            } else if has_pending_delta {
                // Retry flushing pending unsaved deltas (from an earlier failed query, capture or worker pass).
                let _ = self.commit_delta(&cfg, PendingDelta::default(), &boundaries, &threads, now_sec);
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
        now_ms: i64,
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
                self.inner.file_identity,
                now_ms,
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
                    now_ms,
                );
            }
        }
        collect_thread_name_updates(base, &mut delta, threads);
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
        now_ms: i64,
    ) -> (PendingDelta, Option<io::Error>, Vec<String>) {
        let now_sec = now_ms.div_euclid(1000);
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
                self.inner.file_identity,
                now_ms,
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
                    now_ms,
                ) {
                    if read_error.is_none() {
                        read_error = Some(e);
                    }
                    failed_sessions.push(sid.clone());
                }
            }
        }
        let list_ms = threads.updated_ms.unwrap_or(0);
        for sid in sessions {
            if let Some(tm) = threads.threads.get(sid) {
                if tm.name.is_none() && tm.provider.is_none() {
                    continue;
                }
                let incoming = ThreadRecord {
                    name: tm.name.clone(),
                    provider: tm.provider.clone(),
                    updated_at_ms: list_ms,
                };
                let mut merged = base.threads.get(sid).cloned().unwrap_or_default();
                if merged.merge_from(&incoming) || !base.threads.contains_key(sid) {
                    delta.record_thread(sid.clone(), incoming);
                }
            }
        }
        (delta, read_error, failed_sessions)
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
