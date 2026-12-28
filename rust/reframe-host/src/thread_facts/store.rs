//! Per-thread compaction log (`<profile>/thread-facts/<thread id>.json`), written with atomic replace.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::transcript::Seed;

pub(crate) const RETENTION_MS: i64 = 7 * 86_400_000;
pub(crate) const MAX_ENTRIES: usize = 500;
/// The hook runs before the client writes the compaction's line (up to 2 s apart in real transcripts): one compaction
/// is not counted twice when the transcript is read later. No thread compacts twice within this time.
const DEDUP_WINDOW_MS: i64 = 30_000;
/// One change at a time in this process: hooks of one compaction, a seed and a move come in parallel. The thread tools
/// run in a process of their own: see [`exclusive`].
static CHANGES: Mutex<()> = Mutex::new(());
/// A change takes a few milliseconds.
const LOCK_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct ThreadLog {
    /// UTC milliseconds of recorded compactions, sorted ascending.
    pub compactions: Vec<i64>,
    /// True once the transcript and its moved history were read back over the whole time kept.
    pub seeded: bool,
    /// UTC milliseconds since when every compaction is counted (told until `seeded` is true).
    pub counting_since_ms: Option<i64>,
    /// Last known transcript path seen from a hook, used when the MCP tool inspects the thread.
    pub transcript_path: Option<String>,
    /// The latest checkpoint seen in an agy transcript; None before the first look.
    pub agy_checkpoint: Option<AgyCheckpoint>,
    /// Where the thread stood in the sidebar when it was last told (or first seen).
    pub listed: Option<Listed>,
    /// The skills with projects of their own that the thread opened, each with its file. Kept, as the client drops copies when
    /// they take too much room.
    pub project_skills: BTreeSet<String>,
}

/// `step` is None while the conversation has no checkpoint.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct AgyCheckpoint {
    pub step: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Listed {
    pub parent: Option<String>,
    pub parent_name: Option<String>,
    pub role: String,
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

/// Where the whole lists of skills are written that a note has no room for.
pub(crate) fn skill_list_path(profile: &Path, id: &str) -> PathBuf {
    let id: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    dir(profile).join(format!("{id}-skills.md"))
}

pub(crate) fn read(profile: &Path, id: &str) -> io::Result<ThreadLog> {
    match std::fs::read(path(profile, id)?) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(ThreadLog::default()),
        Err(error) => Err(error),
    }
}

/// Reads the thread's log, changes it and writes it when it changed.
pub(crate) fn update(profile: &Path, id: &str, change: impl FnOnce(&mut ThreadLog)) -> io::Result<ThreadLog> {
    let _one = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let _alone = exclusive(profile)?;
    let before = read(profile, id)?;
    let mut log = before.clone();
    change(&mut log);
    if log != before {
        save(profile, id, &log)?;
    }
    Ok(log)
}

/// Keeps the other processes that change these files out until it is dropped: a file nobody else can open meanwhile. Windows
/// closes it when a process dies.
pub(crate) fn exclusive(profile: &Path) -> io::Result<File> {
    let dir = dir(profile);
    std::fs::create_dir_all(&dir)?;
    let until = Instant::now() + LOCK_WAIT;
    loop {
        let lock = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .share_mode(0)
            .open(dir.join("changes.lock"));
        match lock {
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            other => return other,
        }
    }
}

fn save(profile: &Path, id: &str, log: &ThreadLog) -> io::Result<()> {
    let target = path(profile, id)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec(log)?;
    replace(&target, &bytes)
}

pub(crate) fn replace(target: &Path, bytes: &[u8]) -> io::Result<()> {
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
    let log = update(profile, id, |log| {
        log.counting_since_ms.get_or_insert(at_ms);
        if let Some(path) = transcript_path.filter(|p| !p.is_empty()) {
            log.transcript_path = Some(path.to_owned());
        }
        merge_times(&mut log.compactions, &[at_ms]);
        prune(&mut log.compactions, at_ms);
    })?;
    let needs_seed = !log.seeded;
    Ok((log, needs_seed))
}

/// Records the last seen transcript path without adding a compaction.
pub(crate) fn remember_transcript(profile: &Path, id: &str, transcript_path: &str) {
    if transcript_path.is_empty() {
        return;
    }
    let _ = update(profile, id, |log| {
        log.transcript_path = Some(transcript_path.to_owned())
    });
}

/// Adds the compactions found in the transcript. The log counts as seeded only when all of the time kept was read;
/// otherwise it says since when it is whole.
pub(crate) fn apply_seed(profile: &Path, id: &str, seed: &Seed, now_ms: i64) -> io::Result<ThreadLog> {
    update(profile, id, |log| {
        merge_times(&mut log.compactions, &seed.times);
        prune(&mut log.compactions, now_ms);
        log.seeded |= seed.complete;
        if !log.seeded {
            let since = log.counting_since_ms.unwrap_or(now_ms);
            log.counting_since_ms = Some(seed.since.map_or(since, |first| first.min(since)));
        }
    })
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
