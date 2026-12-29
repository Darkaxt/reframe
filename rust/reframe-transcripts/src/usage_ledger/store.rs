//! Persistent ledger storage, cross-process file locking, atomic writes, pending deltas and 35-day pruning (U6, U8).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Schema version of `quota-usage.json`; v3 adds per-file CAS `revision` and list-stamped thread names (U6, #880).
/// Older schemas are dropped and rebuilt cleanly.
pub const SCHEMA: u32 = 3;
/// Retention window in seconds (U6: 35 days).
pub const RETENTION_SECS: i64 = 35 * 86_400;
/// Initial background backfill window in seconds (U6: 8 days).
pub const INITIAL_FILL_SECS: i64 = 8 * 86_400;
/// How long a writer waits for the ledger's lock file.
const LOCK_WAIT: Duration = Duration::from_secs(2);

/// `(hour_start_utc, slice_start_utc)`: normally `(hour, hour)`; when a window start or end boundary `b` falls
/// strictly inside `(hour, hour + 3600)`, requests at or after `b` use `(hour, b)`.
pub type SliceKey = (i64, i64);

pub fn slice_key(ts_sec: i64, boundaries: &[i64]) -> SliceKey {
    let hour = ts_sec.div_euclid(3600) * 3600;
    let end = hour + 3600;
    let mut best = hour;
    for &b in boundaries {
        if b > hour && b < end && ts_sec >= b && b > best {
            best = b;
        }
    }
    (hour, best)
}

pub fn encode_slice_key((hour, since): SliceKey) -> String {
    if since == hour {
        hour.to_string()
    } else {
        format!("{hour}:{since}")
    }
}

pub fn decode_slice_key(key: &str) -> Option<SliceKey> {
    match key.split_once(':') {
        Some((h, s)) => Some((h.parse().ok()?, s.parse().ok()?)),
        None => {
            let h: i64 = key.parse().ok()?;
            Some((h, h))
        }
    }
}

/// Token and request totals for one `(hour, slice, thread, model)` cell (U1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Bucket {
    pub requests: u64,
    pub input: u64,
    pub cached: u64,
    pub write_5m: u64,
    pub write_1h: u64,
    pub output: u64,
}

impl Bucket {
    pub fn add(&mut self, other: &Bucket) {
        self.requests += other.requests;
        self.input += other.input;
        self.cached += other.cached;
        self.write_5m += other.write_5m;
        self.write_1h += other.write_1h;
        self.output += other.output;
    }

    pub fn is_empty(&self) -> bool {
        self.requests == 0
            && self.input == 0
            && self.cached == 0
            && self.write_5m == 0
            && self.write_1h == 0
            && self.output == 0
    }
}

/// What was read of one transcript or Gemini `.db` file (keyed by opaque identity, never a path).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileLedger {
    pub provider_hint: String,
    pub session_id: String,
    pub is_subagent: bool,
    /// Monotonic non-repeating revision set under the lock file on every write of this entry; used for CAS (#880).
    pub revision: u64,
    /// Host-local generation of the pending entry that produced this in-memory view (`0` = came from `saved`).
    #[serde(skip)]
    pub(crate) pending_seq: u64,
    pub mtime_ms: u64,
    pub size: u64,
    /// Windows file identity from `GetFileInformationByHandle` (`0` when unavailable or from an older ledger, #879).
    pub volume_serial: u32,
    pub file_index: u64,
    pub fingerprint: u64,
    pub fingerprint_len: u64,
    /// FNV-1a fingerprint of up to the last KiB ending at `size`, to catch replaced-end rewrites (#879).
    pub tail_fingerprint: u64,
    pub tail_fingerprint_len: u64,
    pub history_mtime_ms: u64,
    pub history_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_hour: Option<i64>,
    /// Start hour (UTC unix seconds) of the authoritative range of this entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scanned_from: Option<i64>,
    /// Unix milliseconds for 35-day pruning of empty entries only (never used to order readings, #880).
    pub updated_at_ms: i64,
    /// In-hour window boundary timestamps applied to this file's hours.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub boundaries_applied: Vec<i64>,
    /// Keyed by encoded `SliceKey` (`"<hour>"` or `"<hour>:<since>"`), then model name.
    pub buckets: BTreeMap<String, BTreeMap<String, Bucket>>,
}

impl FileLedger {
    /// Replaces all slices with `hour >= cutoff_hour` with `scanned`.
    pub fn apply_scan(&mut self, cutoff_hour: i64, scanned: BTreeMap<SliceKey, BTreeMap<String, Bucket>>) {
        self.scanned_from = Some(cutoff_hour);
        self.buckets
            .retain(|k, _| decode_slice_key(k).is_some_and(|(h, _)| h < cutoff_hour));
        for (slice, models) in scanned {
            if !models.is_empty() {
                self.buckets.insert(encode_slice_key(slice), models);
            }
        }
    }

    /// Drops slices whose hour is strictly before `min_hour`.
    pub fn prune(&mut self, min_hour: i64) {
        self.buckets
            .retain(|k, _| decode_slice_key(k).is_some_and(|(h, _)| h >= min_hour));
    }

    /// Whether `self` and `other` describe the exact same observed file state and applied boundaries (#880).
    pub(crate) fn same_file_state(&self, other: &FileLedger) -> bool {
        self.volume_serial == other.volume_serial
            && self.file_index == other.file_index
            && self.mtime_ms == other.mtime_ms
            && self.size == other.size
            && self.fingerprint == other.fingerprint
            && self.fingerprint_len == other.fingerprint_len
            && self.tail_fingerprint == other.tail_fingerprint
            && self.tail_fingerprint_len == other.tail_fingerprint_len
            && self.history_mtime_ms == other.history_mtime_ms
            && self.history_size == other.history_size
            && self.boundaries_applied == other.boundaries_applied
    }

    /// File's own progress order used ONLY when a conflicting file is gone at retry time:
    /// main file mtime then size, then history/wal mtime then size (#880).
    pub(crate) fn file_progress_key(&self) -> (u64, u64, u64, u64) {
        (self.mtime_ms, self.size, self.history_mtime_ms, self.history_size)
    }

    /// Applies an authoritative delta (`incoming`, covering `hour >= incoming.scanned_from`) onto `self`.
    /// Callers gate this via CAS on `revision` (or gone-file state order); `self.revision` is bumped by the
    /// disk writer on commit, never here (#880). Hours strictly before `incoming.scanned_from` are never injected.
    pub fn apply_delta(&mut self, incoming: &FileLedger) {
        let cutoff = incoming.scanned_from.unwrap_or(i64::MIN);
        self.buckets
            .retain(|k, _| decode_slice_key(k).is_some_and(|(h, _)| h < cutoff));
        for (k, models) in &incoming.buckets {
            if let Some((hour, _)) = decode_slice_key(k) {
                if hour >= cutoff {
                    self.buckets.insert(k.clone(), models.clone());
                }
            }
        }
        self.mtime_ms = incoming.mtime_ms;
        self.size = incoming.size;
        self.volume_serial = incoming.volume_serial;
        self.file_index = incoming.file_index;
        self.fingerprint = incoming.fingerprint;
        self.fingerprint_len = incoming.fingerprint_len;
        self.tail_fingerprint = incoming.tail_fingerprint;
        self.tail_fingerprint_len = incoming.tail_fingerprint_len;
        self.history_mtime_ms = incoming.history_mtime_ms;
        self.history_size = incoming.history_size;
        self.updated_at_ms = incoming.updated_at_ms;
        self.scanned_from = incoming.scanned_from;
        self.last_hour = incoming.last_hour;
        self.boundaries_applied.clone_from(&incoming.boundaries_applied);
    }

    /// Merges a later unsaved scan (`incoming`) from this same host onto an earlier unsaved entry (`self`),
    /// preserving the earliest unsaved `scanned_from` and its earlier unsaved hours (#899, #880).
    pub fn merge_pending(&mut self, incoming: &FileLedger) {
        let earliest = match (self.scanned_from, incoming.scanned_from) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let cutoff = incoming.scanned_from.unwrap_or(i64::MIN);
        self.buckets
            .retain(|k, _| decode_slice_key(k).is_some_and(|(h, _)| h < cutoff));
        let kept_hours: BTreeSet<i64> = self
            .buckets
            .keys()
            .filter_map(|k| decode_slice_key(k).map(|(h, _)| h))
            .collect();
        for (k, models) in &incoming.buckets {
            if let Some((hour, _)) = decode_slice_key(k) {
                if hour >= cutoff || !kept_hours.contains(&hour) {
                    self.buckets.insert(k.clone(), models.clone());
                }
            }
        }
        self.mtime_ms = incoming.mtime_ms;
        self.size = incoming.size;
        self.volume_serial = incoming.volume_serial;
        self.file_index = incoming.file_index;
        self.fingerprint = incoming.fingerprint;
        self.fingerprint_len = incoming.fingerprint_len;
        self.tail_fingerprint = incoming.tail_fingerprint;
        self.tail_fingerprint_len = incoming.tail_fingerprint_len;
        self.history_mtime_ms = incoming.history_mtime_ms;
        self.history_size = incoming.history_size;
        self.updated_at_ms = incoming.updated_at_ms;
        self.last_hour = incoming.last_hour;
        self.boundaries_applied.clone_from(&incoming.boundaries_applied);
        self.scanned_from = earliest;
    }
}

/// Last known display name and provider of a conversation id (survives thread deletion, U5, #880).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Unix milliseconds from `threads.json`'s own `updated` timestamp (`0` when unreadable or from transcript title).
    pub updated_at_ms: i64,
}

impl ThreadRecord {
    /// Merges `incoming`: a strictly later `threads.json` timestamp replaces name/provider; `updated_at_ms == 0`
    /// only fills missing fields (#880). Returns whether `self` changed.
    pub fn merge_from(&mut self, incoming: &ThreadRecord) -> bool {
        if incoming.updated_at_ms > 0 && incoming.updated_at_ms > self.updated_at_ms {
            if incoming.name.is_some() {
                self.name.clone_from(&incoming.name);
            }
            if incoming.provider.is_some() {
                self.provider.clone_from(&incoming.provider);
            }
            self.updated_at_ms = incoming.updated_at_ms;
            return true;
        }
        let mut changed = false;
        if incoming.updated_at_ms == 0 {
            if self.name.is_none() && incoming.name.is_some() {
                self.name.clone_from(&incoming.name);
                changed = true;
            }
            if self.provider.is_none() && incoming.provider.is_some() {
                self.provider.clone_from(&incoming.provider);
                changed = true;
            }
        }
        changed
    }

    fn is_covered_by(&self, flushed: &ThreadRecord) -> bool {
        self.updated_at_ms < flushed.updated_at_ms
            || (self.updated_at_ms == flushed.updated_at_ms
                && (self.name.is_none() || flushed.name.is_some())
                && (self.provider.is_none() || flushed.provider.is_some()))
    }
}

/// Generates a non-zero revision that does not repeat across process restarts, pruned entries, or rebuilt ledgers
/// by mixing process id, nanosecond timestamp and an atomic counter (SplitMix64 finalizer, #880).
pub(crate) fn next_revision(prev: u64) -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let pid = u64::from(std::process::id());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut x = nanos ^ pid.rotate_left(32) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    if x == 0 || x == prev {
        x = prev.wrapping_add(1).max(1);
    }
    x
}

/// Host-local monotonic generation for `PendingFile` entries (never 0, #880).
pub(crate) fn next_pending_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// One unsaved file reading together with the on-disk revision and host-local pending generation it started from (#880).
#[derive(Debug, Clone)]
pub struct PendingFile {
    /// Revision of the on-disk `FileLedger` that this scan started from (`None` = no entry existed).
    pub base_revision: Option<u64>,
    /// Host-local `pending_seq` of the pending entry this scan started from (`0` = started from `saved`).
    pub base_pending_seq: u64,
    /// Unique host-local generation assigned on every change to this pending entry.
    pub seq: u64,
    /// Set when two in-host passes raced on the same key without one being built from the other; forces a conflict
    /// re-scan on commit before settling (#880).
    pub needs_rescan: bool,
    /// Set only when a conflict occurred and the source file was already deleted; settled under the lock by
    /// `file_progress_key` instead of CAS (#880).
    pub force_if_later_state: bool,
    pub entry: FileLedger,
}

/// Per-file and per-thread readings produced by this host since its last successful disk write (#899, #880).
#[derive(Debug, Clone, Default)]
pub struct PendingDelta {
    pub initial_fill_complete: bool,
    pub files: BTreeMap<String, PendingFile>,
    pub threads: BTreeMap<String, ThreadRecord>,
}

impl PendingDelta {
    pub fn is_empty(&self) -> bool {
        !self.initial_fill_complete && self.files.is_empty() && self.threads.is_empty()
    }

    /// Records a file scan from this host. Merging a scan built from `existing` (`base_pending_seq == existing.seq`)
    /// keeps the FIRST `base_revision`; an unrelated in-host pass (`base_pending_seq != existing.seq`) never blindly
    /// overwrites `existing`—it keeps the later `file_progress_key` (for the gone-file case) and flags `needs_rescan`
    /// so commit re-scans before settling (#880).
    pub fn record_file(&mut self, key: String, mut pf: PendingFile) {
        match self.files.get_mut(&key) {
            Some(existing) => {
                if pf.base_pending_seq == existing.seq {
                    existing.force_if_later_state = pf.force_if_later_state;
                    existing.entry.merge_pending(&pf.entry);
                    existing.seq = next_pending_seq();
                } else if !existing.entry.same_file_state(&pf.entry) {
                    if pf.entry.file_progress_key() > existing.entry.file_progress_key() {
                        existing.entry.merge_pending(&pf.entry);
                    }
                    existing.needs_rescan = true;
                    existing.force_if_later_state = false;
                    existing.seq = next_pending_seq();
                }
            }
            None => {
                if pf.seq == 0 {
                    pf.seq = next_pending_seq();
                }
                self.files.insert(key, pf);
            }
        }
    }

    /// Replaces a conflicted file entry after re-scanning from the current on-disk record (#880).
    pub fn replace_file(&mut self, key: String, mut pf: PendingFile) {
        pf.seq = next_pending_seq();
        pf.needs_rescan = false;
        self.files.insert(key, pf);
    }

    pub fn record_thread(&mut self, sid: String, rec: ThreadRecord) {
        match self.threads.get_mut(&sid) {
            Some(existing) => {
                existing.merge_from(&rec);
            }
            None => {
                self.threads.insert(sid, rec);
            }
        }
    }

    pub fn merge_from(&mut self, other: PendingDelta) {
        self.initial_fill_complete |= other.initial_fill_complete;
        for (k, pf) in other.files {
            self.record_file(k, pf);
        }
        for (sid, t) in other.threads {
            self.record_thread(sid, t);
        }
    }

    /// Removes only entries whose host-local `seq` still matches what `flushed` settled; conflicts and newer readings
    /// that arrived during the flush stay pending. A pending thread name is settled only when `disk` (after `prune`)
    /// actually holds it at this time or later; otherwise it stays pending while any pending or saved file backs that
    /// session, and is dropped when no file backs it so `pending` cannot loop forever (#880, #899).
    pub fn remove_settled(&mut self, flushed: &PendingDelta, settled_files: &BTreeSet<String>, disk: &Ledger) {
        if flushed.initial_fill_complete {
            self.initial_fill_complete = false;
        }
        for k in settled_files {
            let remove = flushed
                .files
                .get(k)
                .is_some_and(|f| self.files.get(k).is_some_and(|cur| cur.seq == f.seq));
            if remove {
                self.files.remove(k);
            }
        }
        let pending_sessions: BTreeSet<&str> = self.files.values().map(|pf| pf.entry.session_id.as_str()).collect();
        let saved_sessions: BTreeSet<&str> = disk.files.values().map(|f| f.session_id.as_str()).collect();
        for sid in flushed.threads.keys() {
            let drop_thread = self.threads.get(sid).is_some_and(|cur| {
                let persisted = disk.threads.get(sid).is_some_and(|saved| cur.is_covered_by(saved));
                let has_file = pending_sessions.contains(sid.as_str()) || saved_sessions.contains(sid.as_str());
                persisted || !has_file
            });
            if drop_thread {
                self.threads.remove(sid);
            }
        }
    }
}

/// Result of one locked CAS commit attempt (`update_ledger_delta`, #880).
pub struct CommitOutcome {
    /// Full ledger currently on disk after applying all non-conflicting entries.
    pub disk: Ledger,
    /// Keys from `delta.files` that were settled (written, identical state, or gone-file resolved).
    pub settled_files: BTreeSet<String>,
    /// Keys from `delta.files` whose on-disk revision no longer matched `base_revision` and whose state differed.
    pub conflicts: Vec<String>,
}

/// The profile's quota-usage ledger (`<profile>/quota-usage.json`).
/// Holds only opaque identity keys, counts, model ids and thread names: never prompt text, account identity or paths (U8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ledger {
    pub schema: u32,
    pub initial_fill_complete: bool,
    pub updated_at: i64,
    pub files: BTreeMap<String, FileLedger>,
    pub threads: BTreeMap<String, ThreadRecord>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            initial_fill_complete: false,
            updated_at: 0,
            files: BTreeMap::new(),
            threads: BTreeMap::new(),
        }
    }
}

impl Ledger {
    /// Loads the ledger from `file`, also returning whether the file was missing or damaged.
    /// Any I/O error other than `NotFound` returns `Err(e)` so a good ledger is never wiped (#899).
    pub fn load_with_status(file: &Path) -> io::Result<(Self, bool)> {
        match fs::read(file) {
            Ok(bytes) => match serde_json::from_slice::<Ledger>(&bytes)
                .ok()
                .filter(|l| l.schema == SCHEMA)
            {
                Some(ledger) => Ok((ledger, false)),
                None => Ok((Self::default(), true)),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((Self::default(), true)),
            Err(e) => Err(e),
        }
    }

    /// Loads the ledger from `file`; missing or damaged files return `Ok(Ledger::default())`, transient I/O errors `Err`.
    pub fn load(file: &Path) -> io::Result<Self> {
        Self::load_with_status(file).map(|(l, _)| l)
    }

    /// Drops data older than 35 days (U6).
    pub fn prune(&mut self, now_sec: i64) {
        let min_hour = (now_sec - RETENTION_SECS).div_euclid(3600) * 3600;
        let min_ms = min_hour * 1000;
        for entry in self.files.values_mut() {
            entry.prune(min_hour);
        }
        self.files
            .retain(|_, entry| !entry.buckets.is_empty() || entry.updated_at_ms >= min_ms);
        let active_sessions: BTreeSet<&str> = self.files.values().map(|f| f.session_id.as_str()).collect();
        self.threads.retain(|sid, _| active_sessions.contains(sid.as_str()));
    }

    /// Applies this host's unsaved `delta` onto an in-memory `saved` clone for queries and incremental scans,
    /// tagging overlaid entries with their host-local `pending_seq` (#880).
    pub fn apply_pending_in_memory(&mut self, delta: &PendingDelta) {
        self.initial_fill_complete |= delta.initial_fill_complete;
        for (key, pf) in &delta.files {
            match self.files.get_mut(key) {
                Some(existing) => {
                    existing.apply_delta(&pf.entry);
                    existing.pending_seq = pf.seq;
                }
                None => {
                    let mut inserted = pf.entry.clone();
                    inserted.pending_seq = pf.seq;
                    self.files.insert(key.clone(), inserted);
                }
            }
        }
        for (sid, rec) in &delta.threads {
            match self.threads.get_mut(sid) {
                Some(slot) => {
                    slot.merge_from(rec);
                }
                None => {
                    self.threads.insert(sid.clone(), rec.clone());
                }
            }
        }
    }
}

/// Sidecar exclusive lock file (same mechanism as `reframe_services::usage`).
#[derive(Debug)]
struct Lock(#[allow(dead_code)] fs::File);

fn acquire_lock(path: PathBuf, wait: Duration) -> io::Result<Lock> {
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
            Err(e) if matches!(e.raw_os_error(), Some(32 | 5)) && Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Writes `ledger` whole via a unique temporary file beside `file`, then renames it over `file` (U6).
fn save_atomic(file: &Path, ledger: &Ledger) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = file.with_extension(format!(
        "json.{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let bytes = serde_json::to_vec(ledger).map_err(io::Error::other)?;
    let written = fs::write(&temp, bytes).and_then(|_| fs::rename(&temp, file));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// Reads `file` under its exclusive lock and applies `delta` using per-file CAS on `revision` (U6, #880, #899).
/// Non-conflicting entries (and identical states or gone-file resolutions) are settled and written atomically;
/// conflicting keys are returned in `CommitOutcome::conflicts` so the caller can re-scan them outside the lock.
pub fn update_ledger_delta(
    file: &Path,
    now_sec: i64,
    delta: &PendingDelta,
    fallback: &Ledger,
) -> io::Result<CommitOutcome> {
    let _lock = acquire_lock(file.with_extension("json.lock"), LOCK_WAIT)?;
    let (mut disk, missing_or_damaged) = Ledger::load_with_status(file)?;
    if missing_or_damaged {
        disk = fallback.clone();
    }

    let mut dirty = missing_or_damaged || (delta.initial_fill_complete && !disk.initial_fill_complete);
    disk.initial_fill_complete |= delta.initial_fill_complete;

    for (sid, rec) in &delta.threads {
        match disk.threads.get_mut(sid) {
            Some(slot) => dirty |= slot.merge_from(rec),
            None => {
                disk.threads.insert(sid.clone(), rec.clone());
                dirty = true;
            }
        }
    }

    let mut settled_files = BTreeSet::new();
    let mut conflicts = Vec::new();
    for (key, pf) in &delta.files {
        if pf.needs_rescan && !pf.force_if_later_state {
            conflicts.push(key.clone());
            continue;
        }
        match disk.files.get_mut(key) {
            Some(existing) => {
                if existing.same_file_state(&pf.entry) {
                    settled_files.insert(key.clone());
                } else if pf.force_if_later_state {
                    if pf.entry.file_progress_key() > existing.file_progress_key() {
                        existing.apply_delta(&pf.entry);
                        existing.revision = next_revision(existing.revision);
                        dirty = true;
                    }
                    settled_files.insert(key.clone());
                } else if pf.base_revision == Some(existing.revision) {
                    existing.apply_delta(&pf.entry);
                    existing.revision = next_revision(existing.revision);
                    dirty = true;
                    settled_files.insert(key.clone());
                } else {
                    conflicts.push(key.clone());
                }
            }
            None => {
                if pf.base_revision.is_none() || pf.force_if_later_state || missing_or_damaged {
                    let mut inserted = pf.entry.clone();
                    if let Some(prev) = fallback.files.get(key) {
                        let cutoff = inserted.scanned_from.unwrap_or(i64::MIN);
                        for (k, models) in &prev.buckets {
                            if decode_slice_key(k).is_some_and(|(h, _)| h < cutoff) {
                                inserted.buckets.entry(k.clone()).or_insert_with(|| models.clone());
                            }
                        }
                    }
                    inserted.revision = next_revision(0);
                    disk.files.insert(key.clone(), inserted);
                    dirty = true;
                    settled_files.insert(key.clone());
                } else {
                    conflicts.push(key.clone());
                }
            }
        }
    }

    if dirty {
        disk.updated_at = disk.updated_at.max(now_sec);
        disk.prune(now_sec);
        save_atomic(file, &disk)?;
    }
    Ok(CommitOutcome {
        disk,
        settled_files,
        conflicts,
    })
}

/// Direct locked update helper (used in unit tests).
#[cfg(test)]
pub fn update_ledger(file: &Path, now_sec: i64, change: impl FnOnce(&mut Ledger)) -> io::Result<Ledger> {
    let _lock = acquire_lock(file.with_extension("json.lock"), LOCK_WAIT)?;
    let mut ledger = Ledger::load(file)?;
    change(&mut ledger);
    ledger.prune(now_sec);
    save_atomic(file, &ledger)?;
    Ok(ledger)
}
