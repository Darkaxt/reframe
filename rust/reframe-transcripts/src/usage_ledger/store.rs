//! Persistent ledger storage, cross-process file locking, atomic writes, merging and 35-day pruning (U6, U8).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Schema version of `quota-usage.json`; v2 uses path-free opaque identity keys (U8, #876, #885).
/// Older schemas are dropped and rebuilt cleanly.
pub const SCHEMA: u32 = 2;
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
    pub mtime_ms: u64,
    pub size: u64,
    pub fingerprint: u64,
    pub fingerprint_len: u64,
    pub history_mtime_ms: u64,
    pub history_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_hour: Option<i64>,
    /// Start hour (UTC unix seconds) of the most recent scan applied to this entry (or earliest unsaved scan).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scanned_from: Option<i64>,
    /// Earliest `cutoff_hour` across consecutive scans whose save has not succeeded yet (in-memory only).
    #[serde(skip)]
    pub unsaved_from: Option<i64>,
    /// Unix milliseconds when the scan that produced this entry STARTED (U6, #880).
    pub updated_at_ms: i64,
    /// In-hour window boundary timestamps already applied to this file so we do not rescan when one side is empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub boundaries_applied: Vec<i64>,
    /// Keyed by encoded `SliceKey` (`"<hour>"` or `"<hour>:<since>"`), then model name.
    pub buckets: BTreeMap<String, BTreeMap<String, Bucket>>,
}

impl FileLedger {
    /// Replaces all slices with `hour >= cutoff_hour` with `scanned`.
    /// Keeps `scanned_from` at the earliest unsaved cutoff until a save succeeds so a later scan cannot hide
    /// unsaved earlier hours during `merge_from`.
    pub fn apply_scan(&mut self, cutoff_hour: i64, scanned: BTreeMap<SliceKey, BTreeMap<String, Bucket>>) {
        let effective = self.unsaved_from.map_or(cutoff_hour, |u| u.min(cutoff_hour));
        self.unsaved_from = Some(effective);
        self.scanned_from = Some(effective);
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

    /// Merges another host's `FileLedger` for the same identity without losing earlier hours or doubling split hours
    /// (U6, #880). Strictly later `updated_at_ms` wins; a tie keeps `self` (what is on disk).
    pub fn merge_from(&mut self, incoming: &FileLedger) {
        if incoming.updated_at_ms > self.updated_at_ms {
            let cutoff = incoming.scanned_from.unwrap_or(i64::MIN);
            self.buckets
                .retain(|k, _| decode_slice_key(k).is_some_and(|(h, _)| h < cutoff));
            // For hours strictly older than `cutoff`, only take whole hours that `self` has no slice of at all.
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
            self.fingerprint = incoming.fingerprint;
            self.fingerprint_len = incoming.fingerprint_len;
            self.history_mtime_ms = incoming.history_mtime_ms;
            self.history_size = incoming.history_size;
            self.updated_at_ms = incoming.updated_at_ms;
            self.scanned_from = incoming.scanned_from;
            self.last_hour = incoming.last_hour;
            self.boundaries_applied.clone_from(&incoming.boundaries_applied);
        } else {
            // `self` is newer or tied (disk wins on tie): only take whole hours strictly older than `self.scanned_from`
            // that `self` has no slice of at all.
            let self_cutoff = self.scanned_from.unwrap_or(i64::MAX);
            let existing_hours: BTreeSet<i64> = self
                .buckets
                .keys()
                .filter_map(|k| decode_slice_key(k).map(|(h, _)| h))
                .collect();
            for (k, models) in &incoming.buckets {
                if let Some((hour, _)) = decode_slice_key(k) {
                    if hour < self_cutoff && !existing_hours.contains(&hour) {
                        self.buckets.insert(k.clone(), models.clone());
                    }
                }
            }
        }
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
    /// Unix milliseconds when this record was read (a name only replaces another when from a strictly later reading).
    pub updated_at_ms: i64,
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
    /// Loads the ledger from `file`.
    /// - Missing file (`NotFound`) or damaged JSON / unknown schema -> `Ok(Ledger::default())` (U6).
    /// - Any other I/O error (transient lock, permissions, etc.) -> `Err(e)` so a good ledger is never wiped (#899).
    pub fn load(file: &Path) -> io::Result<Self> {
        match fs::read(file) {
            Ok(bytes) => Ok(serde_json::from_slice::<Ledger>(&bytes)
                .ok()
                .filter(|l| l.schema == SCHEMA)
                .unwrap_or_default()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    /// Clears in-memory `unsaved_from` markers after a durable save succeeds.
    pub fn clear_unsaved(&mut self) {
        for entry in self.files.values_mut() {
            entry.unsaved_from = None;
        }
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

    /// Merges `incoming` into `self` so concurrent hosts never overwrite newer scans or names (U6, #880).
    pub fn merge_from(&mut self, incoming: &Ledger) {
        self.initial_fill_complete |= incoming.initial_fill_complete;
        self.updated_at = self.updated_at.max(incoming.updated_at);
        for (key, entry) in &incoming.files {
            match self.files.get_mut(key) {
                Some(existing) => existing.merge_from(entry),
                None => {
                    self.files.insert(key.clone(), entry.clone());
                }
            }
        }
        for (sid, rec) in &incoming.threads {
            match self.threads.get_mut(sid) {
                Some(slot) if rec.updated_at_ms > slot.updated_at_ms => {
                    if rec.name.is_some() {
                        slot.name.clone_from(&rec.name);
                    }
                    if rec.provider.is_some() {
                        slot.provider.clone_from(&rec.provider);
                    }
                    slot.updated_at_ms = rec.updated_at_ms;
                }
                None => {
                    self.threads.insert(sid.clone(), rec.clone());
                }
                _ => {}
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

/// Reads `file` under its exclusive lock, applies `change`, prunes to 35 days, and saves atomically (U6).
/// Transient read errors fail without overwriting `file` (#899); missing or damaged files start fresh.
pub fn update_ledger(file: &Path, now_sec: i64, change: impl FnOnce(&mut Ledger)) -> io::Result<Ledger> {
    let _lock = acquire_lock(file.with_extension("json.lock"), LOCK_WAIT)?;
    let mut ledger = Ledger::load(file)?;
    change(&mut ledger);
    ledger.prune(now_sec);
    save_atomic(file, &ledger)?;
    Ok(ledger)
}
