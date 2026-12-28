//! Per-thread compaction log (`<profile>/thread-facts/<thread id>.json`), written with atomic replace.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub(crate) const RETENTION_MS: i64 = 7 * 86_400_000;
pub(crate) const MAX_ENTRIES: usize = 500;
const DEDUP_WINDOW_MS: i64 = 2_000;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct ThreadLog {
    /// UTC milliseconds of recorded compactions, sorted ascending.
    pub compactions: Vec<i64>,
    /// True once the initial bounded tail scan of the transcript (and moved history) completed.
    pub seeded: bool,
    /// UTC milliseconds from which this log started counting (shown until `seeded` is true).
    pub counting_since_ms: Option<i64>,
    /// Last known transcript path seen from a hook, used when the MCP tool inspects the thread.
    pub transcript_path: Option<String>,
}

pub(crate) fn dir(profile: &Path) -> PathBuf {
    profile.join("thread-facts")
}

pub(crate) fn path(profile: &Path, id: &str) -> io::Result<PathBuf> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid thread ID"));
    }
    Ok(dir(profile).join(format!("{id}.json")))
}

pub(crate) fn read(profile: &Path, id: &str) -> io::Result<ThreadLog> {
    match std::fs::read(path(profile, id)?) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(ThreadLog::default()),
        Err(error) => Err(error),
    }
}

pub(crate) fn save(profile: &Path, id: &str, log: &ThreadLog) -> io::Result<()> {
    let target = path(profile, id)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec(log)?;
    replace(&target, &bytes)
}

fn replace(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let scratch = target.with_extension(format!("pending-{}", std::process::id()));
    let mut file = File::create(&scratch)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&scratch, target).inspect_err(|_| {
        let _ = std::fs::remove_file(&scratch);
    })
}

/// Appends one compaction timestamp, prunes old entries, and returns `(updated_log, needs_seed)`.
pub(crate) fn record_compaction(
    profile: &Path,
    id: &str,
    at_ms: i64,
    transcript_path: Option<&str>,
) -> io::Result<(ThreadLog, bool)> {
    let mut log = read(profile, id)?;
    if log.counting_since_ms.is_none() {
        log.counting_since_ms = Some(at_ms);
    }
    if let Some(path) = transcript_path.filter(|p| !p.is_empty()) {
        log.transcript_path = Some(path.to_owned());
    }
    merge_times(&mut log.compactions, &[at_ms]);
    prune(&mut log.compactions, at_ms);
    let needs_seed = !log.seeded;
    save(profile, id, &log)?;
    Ok((log, needs_seed))
}

/// Records the last seen transcript path without adding a compaction.
pub(crate) fn remember_transcript(profile: &Path, id: &str, transcript_path: &str) {
    if transcript_path.is_empty() {
        return;
    }
    if let Ok(mut log) = read(profile, id) {
        if log.transcript_path.as_deref() != Some(transcript_path) {
            log.transcript_path = Some(transcript_path.to_owned());
            let _ = save(profile, id, &log);
        }
    }
}

/// Merges seeded compaction timestamps from a transcript scan and marks the log as seeded.
pub(crate) fn apply_seed(profile: &Path, id: &str, seeded_times: &[i64], now_ms: i64) -> io::Result<ThreadLog> {
    let mut log = read(profile, id)?;
    merge_times(&mut log.compactions, seeded_times);
    prune(&mut log.compactions, now_ms);
    log.seeded = true;
    save(profile, id, &log)?;
    Ok(log)
}

/// Counts compactions within `[now_ms - hours * 3600_000, now_ms]` and returns `(count, last_five_ascending)`.
pub(crate) fn window_stats(compactions: &[i64], now_ms: i64, hours: u64) -> (usize, Vec<i64>) {
    let cutoff = now_ms.saturating_sub((hours as i64).saturating_mul(3_600_000));
    let recent: Vec<i64> = compactions
        .iter()
        .copied()
        .filter(|&t| t >= cutoff && t <= now_ms + 60_000)
        .collect();
    let count = recent.len();
    let start = count.saturating_sub(5);
    (count, recent[start..].to_vec())
}

fn merge_times(existing: &mut Vec<i64>, added: &[i64]) {
    existing.extend_from_slice(added);
    existing.sort_unstable();
    let mut deduped: Vec<i64> = Vec::with_capacity(existing.len());
    for &ts in existing.iter() {
        if deduped
            .last()
            .is_none_or(|&prev| ts.saturating_sub(prev) > DEDUP_WINDOW_MS)
        {
            deduped.push(ts);
        }
    }
    *existing = deduped;
}

fn prune(times: &mut Vec<i64>, now_ms: i64) {
    let cutoff = now_ms.saturating_sub(RETENTION_MS);
    times.retain(|&ts| ts >= cutoff);
    if times.len() > MAX_ENTRIES {
        let drop = times.len() - MAX_ENTRIES;
        times.drain(..drop);
    }
}
