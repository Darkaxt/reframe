//! Per-hour, per-thread, per-model quota usage ledger and `overview.usage` query engine (U1–U10).

pub mod claude;
pub mod gemini;
pub mod pricing;
pub mod store;
pub mod windows;

#[cfg(test)]
mod audit_tests;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::backward::history_path;
use crate::overview::Home;
use crate::titles::latest_title;

use claude::{file_fingerprint, list_claude_files, scan_claude_transcript, ClaudeFile, ScanMode};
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
    ledger: Ledger,
    filling: bool,
    /// True when a scan produced updates that have not yet been durably saved to disk (#899).
    dirty: bool,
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
                    dirty: false,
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
        let loaded = Ledger::load(&config.ledger_file).unwrap_or_default();
        state.filling = !loaded.initial_fill_complete;
        state.dirty = false;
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
        self.inner.wake.notify_all();
    }

    /// Synchronously reads and durably saves one conversation's usage (`overview.capture`, U5, #884).
    /// Returns `Ok(true)` once written, `Ok(false)` if unconfigured, or `Err` if saving failed (#899).
    pub fn capture_session(
        &self,
        session_id: &str,
        readings: &ProviderQuotaReadings,
        threads: &ThreadsSnapshot,
        now_ms: i64,
    ) -> io::Result<bool> {
        let cfg = match self.lock().config.clone() {
            Some(cfg) => cfg,
            None => return Ok(false),
        };
        let boundaries = readings.all_boundaries(now_ms.div_euclid(1000));
        let (saved, _, _) =
            self.refresh_sessions_inner(&cfg, &[session_id.to_owned()], &boundaries, threads, now_ms)?;
        let mut state = self.lock();
        if state.config.as_ref() == Some(&cfg) {
            state.ledger = saved;
            state.dirty = false;
        }
        Ok(true)
    }

    pub fn stop(&self) {
        self.lock().stop = true;
        self.inner.wake.notify_all();
    }

    /// Answers `overview.usage { hours }`: returns immediately with `filling: true` during the initial 8-day fill;
    /// otherwise refreshes changed files incrementally (and retries any dirty save) before building the response.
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
            let live_main = config.as_ref().map(live_main_sessions).unwrap_or_default();
            return build_usage_response(&snapshot, hours, true, readings, threads, &live_main, now_sec);
        }
        let (ledger, live_main) = match config {
            Some(cfg) => {
                let boundaries = readings.all_boundaries(now_sec);
                let scan_started_ms = now_sec * 1000;
                let (updated, saved_ok) = self.refresh_all(&cfg, &boundaries, threads, scan_started_ms, false);
                let mut state = self.lock();
                if state.config.as_ref() == Some(&cfg) {
                    state.ledger = updated.clone();
                    state.dirty = !saved_ok;
                }
                (updated, live_main_sessions(&cfg))
            }
            None => (snapshot, BTreeSet::new()),
        };
        build_usage_response(&ledger, hours, false, readings, threads, &live_main, now_sec)
    }

    fn run_worker(self) {
        (self.inner.on_start)();
        loop {
            let (cfg, do_fill, was_dirty, sessions) = {
                let mut state = self.lock();
                loop {
                    if state.stop {
                        return;
                    }
                    let has_work =
                        state.config.is_some() && (state.filling || state.dirty || !state.pending_sessions.is_empty());
                    if has_work {
                        break;
                    }
                    state = self.inner.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                let cfg = state.config.clone().expect("config checked");
                let do_fill = state.filling;
                let was_dirty = state.dirty;
                let sessions: Vec<String> = std::mem::take(&mut state.pending_sessions).into_iter().collect();
                (cfg, do_fill, was_dirty, sessions)
            };

            let now_ms = now_unix_ms();
            let now_sec = now_ms.div_euclid(1000);
            let threads = (self.inner.threads_loader)();
            let boundaries = (self.inner.quota_loader)().all_boundaries(now_sec);

            if do_fill {
                let (updated, saved_ok) = self.refresh_all(&cfg, &boundaries, &threads, now_ms, true);
                let mut state = self.lock();
                if state.config.as_ref() == Some(&cfg) {
                    state.ledger = updated;
                    state.dirty = !saved_ok;
                    if saved_ok {
                        state.filling = false;
                    }
                }
            } else if !sessions.is_empty() {
                match self.refresh_sessions_inner(&cfg, &sessions, &boundaries, &threads, now_ms) {
                    Ok((updated, _, _)) => {
                        let mut state = self.lock();
                        if state.config.as_ref() == Some(&cfg) {
                            state.ledger = updated;
                            state.dirty = false;
                        }
                    }
                    Err(_) => {
                        let mut state = self.lock();
                        if state.config.as_ref() == Some(&cfg) {
                            state.dirty = true;
                        }
                    }
                }
            } else if was_dirty {
                let (updated, saved_ok) = self.refresh_all(&cfg, &boundaries, &threads, now_ms, false);
                let mut state = self.lock();
                if state.config.as_ref() == Some(&cfg) {
                    state.ledger = updated;
                    state.dirty = !saved_ok;
                }
            }
        }
    }

    /// Scans all Claude/ChatGPT and Gemini files incrementally (or back 8 days on initial fill) and saves under lock.
    /// Returns `(ledger, saved_ok)`; on save error `saved_ok` is false so the caller keeps `dirty = true` (#899).
    fn refresh_all(
        &self,
        cfg: &LedgerConfig,
        boundaries: &[i64],
        threads: &ThreadsSnapshot,
        scan_started_ms: i64,
        mark_initial_complete: bool,
    ) -> (Ledger, bool) {
        let now_sec = scan_started_ms.div_euclid(1000);
        let (mut working, was_dirty) = {
            let state = self.lock();
            (state.ledger.clone(), state.dirty)
        };
        let mut changed = false;
        let default_cutoff = (now_sec - INITIAL_FILL_SECS).div_euclid(3600) * 3600;

        for file in dedup_claude_files(list_claude_files(&cfg.homes)) {
            if refresh_claude_file(
                &mut working,
                &file,
                default_cutoff,
                boundaries,
                threads,
                scan_started_ms,
            ) {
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
                    boundaries,
                    threads,
                    scan_started_ms,
                ) {
                    changed = true;
                }
            }
        }
        if update_thread_names(&mut working, threads, scan_started_ms) {
            changed = true;
        }
        if mark_initial_complete && !working.initial_fill_complete {
            working.initial_fill_complete = true;
            changed = true;
        }
        if changed || was_dirty {
            working.updated_at = now_sec;
            match update_ledger(&cfg.ledger_file, now_sec, |disk| {
                disk.merge_from(&working);
            }) {
                Ok(saved) => (saved, true),
                Err(_) => {
                    working.prune(now_sec);
                    (working, false)
                }
            }
        } else {
            (working, true)
        }
    }

    /// Refreshes only the files belonging to `sessions` (U5) and durably persists via `update_ledger`.
    fn refresh_sessions_inner(
        &self,
        cfg: &LedgerConfig,
        sessions: &[String],
        boundaries: &[i64],
        threads: &ThreadsSnapshot,
        scan_started_ms: i64,
    ) -> io::Result<(Ledger, bool, bool)> {
        let now_sec = scan_started_ms.div_euclid(1000);
        let wanted: BTreeSet<&str> = sessions.iter().map(String::as_str).collect();
        let (mut working, was_dirty) = {
            let state = self.lock();
            (state.ledger.clone(), state.dirty)
        };
        let mut changed = false;
        let default_cutoff = (now_sec - INITIAL_FILL_SECS).div_euclid(3600) * 3600;

        for file in dedup_claude_files(list_claude_files(&cfg.homes)) {
            if wanted.contains(file.session_id.as_str())
                && refresh_claude_file(
                    &mut working,
                    &file,
                    default_cutoff,
                    boundaries,
                    threads,
                    scan_started_ms,
                )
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
                        boundaries,
                        threads,
                        scan_started_ms,
                    )
                {
                    changed = true;
                }
            }
        }
        if update_thread_names(&mut working, threads, scan_started_ms) {
            changed = true;
        }
        if changed || was_dirty {
            working.updated_at = now_sec;
            let saved = update_ledger(&cfg.ledger_file, now_sec, |disk| {
                disk.merge_from(&working);
            })?;
            Ok((saved, changed, true))
        } else {
            Ok((working, false, false))
        }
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

fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64);
    Some((mtime, meta.len()))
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

fn record_applied_boundaries(entry: &mut FileLedger, cutoff: i64, boundaries: &[i64]) {
    for &b in boundaries {
        let hour = b.div_euclid(3600) * 3600;
        if b != hour && hour >= cutoff && !entry.boundaries_applied.contains(&b) {
            entry.boundaries_applied.push(b);
        }
    }
}

fn refresh_claude_file(
    ledger: &mut Ledger,
    file: &ClaudeFile,
    default_cutoff: i64,
    boundaries: &[i64],
    threads: &ThreadsSnapshot,
    scan_started_ms: i64,
) -> bool {
    let Some((mtime_ms, size)) = file_stamp(&file.path) else {
        return false;
    };
    let (h_mtime, h_size) = history_path(&file.path)
        .as_deref()
        .and_then(file_stamp)
        .unwrap_or((0, 0));
    let Ok((fp, fp_len)) = file_fingerprint(&file.path) else {
        return false;
    };

    let existing = ledger.files.get(&file.key);
    let resplit = existing.and_then(|e| needs_boundary_resplit(e, boundaries));
    let unchanged = existing.is_some_and(|e| {
        e.mtime_ms == mtime_ms
            && e.size == size
            && e.fingerprint == fp
            && e.fingerprint_len == fp_len
            && e.history_mtime_ms == h_mtime
            && e.history_size == h_size
            && resplit.is_none()
    });
    if unchanged {
        return false;
    }

    // Decide scan mode and cutoff (#900, #879):
    // - (a) GrownOnly: transcript only grew (size >= prev, same start fingerprint) and history unchanged.
    // - (b) FullWithHistory: history changed, file shrank, or fingerprint changed.
    //   When rewritten/shrank without history growing, restart from default_cutoff and let last_hour move back.
    let (mode, cutoff, reset_last_hour) = match existing {
        None => (ScanMode::FullWithHistory, default_cutoff, true),
        Some(prev) => {
            let history_changed = prev.history_mtime_ms != h_mtime || prev.history_size != h_size;
            let history_grew = h_size > prev.history_size;
            let same_start = prev.fingerprint_len == 0 || (fp_len >= prev.fingerprint_len && prev.fingerprint == fp);
            let grew_only = !history_changed && size >= prev.size && same_start;
            if grew_only {
                let base = prev.last_hour.unwrap_or(default_cutoff);
                let c = resplit.map_or(base, |r| base.min(r));
                (ScanMode::GrownOnly, c, false)
            } else if !history_grew {
                (ScanMode::FullWithHistory, default_cutoff, true)
            } else {
                let base = prev.last_hour.unwrap_or(default_cutoff);
                let c = resplit.map_or(base, |r| base.min(r));
                (ScanMode::FullWithHistory, c, false)
            }
        }
    };

    let Ok(scan) = scan_claude_transcript(&file.path, cutoff, boundaries, mode) else {
        return false;
    };

    let entry = ledger.files.entry(file.key.clone()).or_insert_with(|| FileLedger {
        provider_hint: file.provider_hint.clone(),
        session_id: file.session_id.clone(),
        is_subagent: file.is_subagent,
        ..FileLedger::default()
    });
    entry.apply_scan(cutoff, scan.buckets);
    if reset_last_hour {
        entry.last_hour = scan.newest_hour;
    } else if let Some(newest) = scan.newest_hour {
        entry.last_hour = Some(entry.last_hour.map_or(newest, |prev| prev.max(newest)));
    }
    entry.mtime_ms = mtime_ms;
    entry.size = size;
    entry.fingerprint = fp;
    entry.fingerprint_len = fp_len;
    entry.history_mtime_ms = h_mtime;
    entry.history_size = h_size;
    entry.updated_at_ms = scan_started_ms;
    record_applied_boundaries(entry, cutoff, boundaries);

    if !file.is_subagent {
        let rec = ledger.threads.entry(file.session_id.clone()).or_default();
        if let Some(tm) = threads.threads.get(&file.session_id) {
            if scan_started_ms > rec.updated_at_ms {
                if tm.name.is_some() {
                    rec.name.clone_from(&tm.name);
                }
                if tm.provider.is_some() {
                    rec.provider.clone_from(&tm.provider);
                }
                rec.updated_at_ms = scan_started_ms;
            }
        } else if rec.name.is_none() {
            if let Some(title) = read_transcript_title(&file.path) {
                rec.name = Some(title);
                rec.updated_at_ms = scan_started_ms;
            }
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
    boundaries: &[i64],
    threads: &ThreadsSnapshot,
    scan_started_ms: i64,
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

    let existing = ledger.files.get(session_id);
    let resplit = existing.and_then(|e| needs_boundary_resplit(e, boundaries));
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

    let scan = match scan_gemini_db(db_path, reader, cutoff, boundaries) {
        Ok(scan) => scan,
        Err(GeminiDbError::Busy) | Err(GeminiDbError::Other(_)) => return false,
    };

    let entry = ledger.files.entry(session_id.to_owned()).or_insert_with(|| FileLedger {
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
    entry.updated_at_ms = scan_started_ms;
    record_applied_boundaries(entry, cutoff, boundaries);

    let rec = ledger.threads.entry(session_id.to_owned()).or_default();
    if scan_started_ms > rec.updated_at_ms {
        rec.provider = Some("gemini".into());
        if let Some(tm) = threads.threads.get(session_id) {
            if tm.name.is_some() {
                rec.name.clone_from(&tm.name);
            }
        }
        rec.updated_at_ms = scan_started_ms;
    }
    true
}

fn update_thread_names(ledger: &mut Ledger, threads: &ThreadsSnapshot, scan_started_ms: i64) -> bool {
    let mut changed = false;
    for (sid, tm) in &threads.threads {
        if let Some(rec) = ledger.threads.get_mut(sid) {
            if scan_started_ms > rec.updated_at_ms {
                let mut updated = false;
                if tm.name.is_some() && rec.name != tm.name {
                    rec.name.clone_from(&tm.name);
                    updated = true;
                }
                if tm.provider.is_some() && rec.provider != tm.provider {
                    rec.provider.clone_from(&tm.provider);
                    updated = true;
                }
                if updated {
                    rec.updated_at_ms = scan_started_ms;
                    changed = true;
                }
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

type CellKey = (&'static str, i64, i64, String, String);

/// Aggregates buckets across all ledger files (main + subagents) by `(provider, hour, since, session_id, model)`.
fn aggregate_cells(ledger: &Ledger, threads: &ThreadsSnapshot) -> BTreeMap<CellKey, Bucket> {
    let mut all_cells: BTreeMap<CellKey, Bucket> = BTreeMap::new();
    for file in ledger.files.values() {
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
    all_cells
}

/// Builds one provider's entry in the `overview.usage` response (#883, #886, #895).
#[allow(clippy::too_many_arguments)]
fn build_provider_usage(
    prov_id: &str,
    all_cells: &BTreeMap<CellKey, Bucket>,
    ledger: &Ledger,
    readings: &ProviderQuotaReadings,
    threads: &ThreadsSnapshot,
    live_main: &BTreeSet<String>,
    from: i64,
    to: i64,
    now_sec: i64,
) -> Value {
    let pw = build_windows(readings.for_provider(prov_id), WEEKLY_WINDOW_SECS, now_sec);
    let mut seg_units = vec![0.0_f64; pw.segments.len()];
    let mut unknown_models: BTreeSet<String> = BTreeSet::new();

    for ((p, _hour, since, _sid, model), bucket) in all_cells {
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
    for ((p, hour, since, sid, model), bucket) in all_cells {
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
            let gone = live.is_none() && !live_main.contains(sid);
            json!({ "name": name, "sessionId": sid, "gone": gone })
        });

        let mut cell = json!({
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
        });
        if since != hour {
            cell["since"] = json!(since);
        }
        cells_out.push(cell);
    }

    let window_json = match pw.current {
        Some(seg) => json!({ "start": seg.start, "reset": seg.reset, "used": seg.used, "at": seg.at }),
        None => Value::Null,
    };
    let resets_in_range: Vec<i64> = pw.resets.into_iter().filter(|&r| r >= from && r < to).collect();

    json!({
        "id": prov_id,
        "window": window_json,
        "resets": resets_in_range,
        "unknownModels": unknown_models.into_iter().collect::<Vec<_>>(),
        "threads": provider_threads,
        "cells": cells_out,
    })
}

/// Builds the exact `overview.usage` JSON response for `hours` (1..=840) at `now_sec`.
pub fn build_usage_response(
    ledger: &Ledger,
    hours: u32,
    filling: bool,
    readings: &ProviderQuotaReadings,
    threads: &ThreadsSnapshot,
    live_main: &BTreeSet<String>,
    now_sec: i64,
) -> Value {
    let hours = i64::from(hours.clamp(1, 840));
    let current_hour = now_sec.div_euclid(3600) * 3600;
    let to = current_hour + 3600;
    let from = to - hours * 3600;

    let all_cells = aggregate_cells(ledger, threads);
    let providers_out: Vec<Value> = PROVIDERS
        .iter()
        .map(|&id| build_provider_usage(id, &all_cells, ledger, readings, threads, live_main, from, to, now_sec))
        .collect();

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

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
