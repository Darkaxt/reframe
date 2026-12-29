//! Per-file refresh helpers for Claude/ChatGPT transcripts and Gemini databases.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::backward::history_path;
use crate::titles::latest_title;

use super::claude::{
    file_fingerprint_handle, file_tail_fingerprint_handle, list_claude_files, scan_claude_transcript, ClaudeFile,
    ScanMode, FINGERPRINT_BYTES,
};
use super::gemini::{scan_gemini_db, GeminiDbError, GeminiDbReader};
use super::store::{decode_slice_key, FileLedger, Ledger, PendingDelta, PendingFile, ThreadRecord};
use super::{FileRefresh, LedgerConfig, ThreadsSnapshot};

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

fn file_stamp_meta(meta: &fs::Metadata) -> (u64, u64) {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64);
    (mtime, meta.len())
}

fn file_stamp_io(path: &Path) -> io::Result<(u64, u64)> {
    Ok(file_stamp_meta(&fs::metadata(path)?))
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

struct ClaudeStamp {
    mtime_ms: u64,
    size: u64,
    fp: u64,
    fp_len: u64,
    h_mtime: u64,
    h_size: u64,
}

/// Decides scan mode, cutoff hour, and whether `last_hour` should be reset (#900, #879):
/// - (a) `GrownOnly`: same file identity (when known), strictly grew (`size > prev.size`), start AND previous-end
///   fingerprints match, history unchanged. A different file identity with unchanged history, equal size with a
///   new stamp, shrink, or changed start/previous-end is a rewrite. In-place middle edits of the same file that
///   also grows are not detected (the client only appends; Reframe's move swaps in a new file).
/// - (b) `FullWithHistory`: history changed or rewrite; rewrite without history growing restarts from `default_cutoff`.
fn choose_claude_scan_mode(
    fh: &mut File,
    existing: Option<&FileLedger>,
    stamp: &ClaudeStamp,
    replaced: bool,
    resplit: Option<i64>,
    default_cutoff: i64,
) -> io::Result<(ScanMode, i64, bool)> {
    let Some(prev) = existing else {
        return Ok((ScanMode::FullWithHistory, default_cutoff, true));
    };
    let history_changed = prev.history_mtime_ms != stamp.h_mtime || prev.history_size != stamp.h_size;
    let history_grew = stamp.h_size > prev.history_size;
    let same_start = if prev.fingerprint_len == 0 {
        true
    } else if prev.fingerprint_len == stamp.fp_len {
        prev.fingerprint == stamp.fp
    } else if stamp.size >= prev.fingerprint_len {
        let (pfp, plen) = file_fingerprint_handle(fh, prev.fingerprint_len)?;
        pfp == prev.fingerprint && plen == prev.fingerprint_len
    } else {
        false
    };
    let same_prev_end = if stamp.size > prev.size && prev.tail_fingerprint_len > 0 {
        let (tfp, tlen) = file_tail_fingerprint_handle(fh, prev.size)?;
        tfp == prev.tail_fingerprint && tlen == prev.tail_fingerprint_len
    } else {
        true
    };
    let grew_only = !replaced && !history_changed && stamp.size > prev.size && same_start && same_prev_end;
    let only_resplit = !replaced
        && !history_changed
        && prev.mtime_ms == stamp.mtime_ms
        && prev.size == stamp.size
        && same_start
        && resplit.is_some();
    if grew_only || only_resplit {
        let base_h = prev.last_hour.unwrap_or(default_cutoff);
        let c = resplit.map_or(base_h, |r| base_h.min(r));
        Ok((ScanMode::GrownOnly, c, false))
    } else if !history_grew {
        Ok((ScanMode::FullWithHistory, default_cutoff, true))
    } else {
        let base_h = prev.last_hour.unwrap_or(default_cutoff);
        let c = resplit.map_or(base_h, |r| base_h.min(r));
        Ok((ScanMode::FullWithHistory, c, false))
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn refresh_claude_file(
    base: &Ledger,
    delta: &mut PendingDelta,
    file: &ClaudeFile,
    default_cutoff: i64,
    boundaries: &[i64],
    threads: &ThreadsSnapshot,
    file_identity: fn(&File) -> (u32, u64),
    now_ms: i64,
) -> FileRefresh {
    let mut fh = match File::open(&file.path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return FileRefresh::Gone,
        Err(e) => return FileRefresh::Failed(e),
    };
    let (mtime_ms, size) = match fh.metadata() {
        Ok(m) => file_stamp_meta(&m),
        Err(e) => return FileRefresh::Failed(e),
    };
    let (volume_serial, file_index) = file_identity(&fh);
    let (h_mtime, h_size) = history_path(&file.path)
        .as_deref()
        .and_then(file_stamp)
        .unwrap_or((0, 0));
    let (fp, fp_len) = match file_fingerprint_handle(&mut fh, FINGERPRINT_BYTES) {
        Ok(s) => s,
        Err(e) => return FileRefresh::Failed(e),
    };
    let (tail_fp, tail_fp_len) = match file_tail_fingerprint_handle(&mut fh, size) {
        Ok(s) => s,
        Err(e) => return FileRefresh::Failed(e),
    };

    let existing = base.files.get(&file.key);
    let resplit = existing.and_then(|e| needs_boundary_resplit(e, boundaries));
    let replaced = existing.is_some_and(|e| {
        e.volume_serial != 0
            && e.file_index != 0
            && volume_serial != 0
            && file_index != 0
            && (e.volume_serial != volume_serial || e.file_index != file_index)
    });
    let unchanged = !replaced
        && existing.is_some_and(|e| {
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

    let stamp = ClaudeStamp {
        mtime_ms,
        size,
        fp,
        fp_len,
        h_mtime,
        h_size,
    };
    let (mode, cutoff, reset_last_hour) =
        match choose_claude_scan_mode(&mut fh, existing, &stamp, replaced, resplit, default_cutoff) {
            Ok(v) => v,
            Err(e) => return FileRefresh::Failed(e),
        };
    drop(fh);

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
    entry.volume_serial = volume_serial;
    entry.file_index = file_index;
    entry.fingerprint = fp;
    entry.fingerprint_len = fp_len;
    entry.tail_fingerprint = tail_fp;
    entry.tail_fingerprint_len = tail_fp_len;
    entry.history_mtime_ms = h_mtime;
    entry.history_size = h_size;
    entry.updated_at_ms = now_ms;
    replace_applied_boundaries(&mut entry, cutoff, boundaries);
    let base_revision = existing.and_then(|e| (e.revision > 0).then_some(e.revision));
    let base_pending_seq = existing.map_or(0, |e| e.pending_seq);
    delta.record_file(
        file.key.clone(),
        PendingFile {
            base_revision,
            base_pending_seq,
            seq: 0,
            needs_rescan: false,
            force_if_later_state: false,
            entry,
        },
    );

    if !file.is_subagent {
        let prev_rec = base.threads.get(&file.session_id);
        let list_ms = threads.updated_ms.unwrap_or(0);
        if let Some(tm) = threads.threads.get(&file.session_id) {
            let record = ThreadRecord {
                name: tm.name.clone(),
                provider: tm.provider.clone(),
                updated_at_ms: list_ms,
            };
            let mut merged = prev_rec.cloned().unwrap_or_default();
            if merged.merge_from(&record) || prev_rec.is_none() {
                delta.record_thread(file.session_id.clone(), record);
            }
        } else if prev_rec.is_none_or(|r| r.name.is_none()) {
            if let Some(title) = read_transcript_title(&file.path) {
                delta.record_thread(
                    file.session_id.clone(),
                    ThreadRecord {
                        name: Some(title),
                        provider: prev_rec.and_then(|r| r.provider.clone()),
                        updated_at_ms: 0,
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
pub(super) fn refresh_gemini_file(
    base: &Ledger,
    delta: &mut PendingDelta,
    session_id: &str,
    db_path: &Path,
    reader: &dyn GeminiDbReader,
    default_cutoff: i64,
    boundaries: &[i64],
    threads: &ThreadsSnapshot,
    now_ms: i64,
) -> FileRefresh {
    let (mtime_ms, size) = match file_stamp_io(db_path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return FileRefresh::Gone,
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
    entry.updated_at_ms = now_ms;
    replace_applied_boundaries(&mut entry, cutoff, boundaries);
    let base_revision = existing.and_then(|e| (e.revision > 0).then_some(e.revision));
    let base_pending_seq = existing.map_or(0, |e| e.pending_seq);
    delta.record_file(
        session_id.to_owned(),
        PendingFile {
            base_revision,
            base_pending_seq,
            seq: 0,
            needs_rescan: false,
            force_if_later_state: false,
            entry,
        },
    );

    let prev_rec = base.threads.get(session_id);
    let list_ms = threads.updated_ms.unwrap_or(0);
    let record = ThreadRecord {
        name: threads.threads.get(session_id).and_then(|t| t.name.clone()),
        provider: Some("gemini".into()),
        updated_at_ms: list_ms,
    };
    let mut merged = prev_rec.cloned().unwrap_or_default();
    if merged.merge_from(&record) || prev_rec.is_none() {
        delta.record_thread(session_id.to_owned(), record);
    }
    FileRefresh::Changed
}

pub(super) fn collect_thread_name_updates(base: &Ledger, delta: &mut PendingDelta, threads: &ThreadsSnapshot) {
    let list_ms = threads.updated_ms.unwrap_or(0);
    for (sid, tm) in &threads.threads {
        if let Some(rec) = base.threads.get(sid) {
            let incoming = ThreadRecord {
                name: tm.name.clone(),
                provider: tm.provider.clone(),
                updated_at_ms: list_ms,
            };
            let mut merged = rec.clone();
            if merged.merge_from(&incoming) {
                delta.record_thread(sid.clone(), incoming);
            }
        }
    }
}
