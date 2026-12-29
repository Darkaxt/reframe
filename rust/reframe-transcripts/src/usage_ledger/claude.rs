//! Backward scanning of Claude Code / ChatGPT transcripts, their moved history and subagent files (U1, U2, U4).

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use memchr::memmem;
use serde_json::Value;

use crate::backward::{for_each_line_backward, history_path};
use crate::overview::{parse_timestamp, Home};

use super::store::{slice_key, Bucket, SliceKey};

/// Bytes fingerprinted at the start of a transcript to detect rewrites (same size or larger).
pub const FINGERPRINT_BYTES: u64 = 1024;

/// A JSONL file to scan, with its location-independent ledger key (U8).
#[derive(Debug, Clone)]
pub struct ClaudeFile {
    /// `<session_id>` for a main transcript, `<session_id>/<helper_stem>` for a helper (U8: never a path).
    pub key: String,
    pub provider_hint: String,
    pub session_id: String,
    pub path: PathBuf,
    pub is_subagent: bool,
}

/// Lists every main transcript (`<home>/projects/<project>/<session>.jsonl`) and every subagent transcript
/// (`<home>/projects/<project>/<session>/subagents/**/*.jsonl`), sorted by path.
pub fn list_claude_files(homes: &[Home]) -> Vec<ClaudeFile> {
    let mut files = Vec::new();
    for home in homes {
        let Ok(projects) = std::fs::read_dir(home.home.join("projects")) else {
            continue;
        };
        for project in projects.flatten() {
            let Ok(entries) = std::fs::read_dir(project.path()) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(ft) = entry.file_type() else { continue };
                if ft.is_file() && path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    files.push(ClaudeFile {
                        key: stem.to_owned(),
                        provider_hint: home.provider.clone(),
                        session_id: stem.to_owned(),
                        path,
                        is_subagent: false,
                    });
                } else if ft.is_dir() {
                    let Some(session_id) = path.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let subagents_dir = path.join("subagents");
                    if subagents_dir.is_dir() {
                        collect_subagents(&subagents_dir, &home.provider, session_id, &mut files);
                    }
                }
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

fn collect_subagents(dir: &Path, provider: &str, session_id: &str, out: &mut Vec<ClaudeFile>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            collect_subagents(&path, provider, session_id, out);
        } else if ft.is_file() && path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            out.push(ClaudeFile {
                key: format!("{session_id}/{stem}"),
                provider_hint: provider.to_owned(),
                session_id: session_id.to_owned(),
                path,
                is_subagent: true,
            });
        }
    }
}

/// FNV-1a fingerprint of up to `max_len` bytes from the start of an already-open `file`.
pub fn file_fingerprint_handle(file: &mut File, max_len: u64) -> io::Result<(u64, u64)> {
    let mut buf = Vec::with_capacity(max_len as usize);
    file.seek(SeekFrom::Start(0))?;
    file.take(max_len).read_to_end(&mut buf)?;
    let hash = buf.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    });
    Ok((hash, buf.len() as u64))
}

/// FNV-1a fingerprint of up to `max_len` bytes from the start of `path` to detect rewrites.
pub fn file_fingerprint_len(path: &Path, max_len: u64) -> io::Result<(u64, u64)> {
    let mut file = File::open(path)?;
    file_fingerprint_handle(&mut file, max_len)
}

/// FNV-1a fingerprint of up to the first `FINGERPRINT_BYTES` of `path`.
pub fn file_fingerprint(path: &Path) -> io::Result<(u64, u64)> {
    file_fingerprint_len(path, FINGERPRINT_BYTES)
}

/// FNV-1a fingerprint of up to `FINGERPRINT_BYTES` ending at byte offset `at_end` on an already-open `file` (#879).
pub fn file_tail_fingerprint_handle(file: &mut File, at_end: u64) -> io::Result<(u64, u64)> {
    if at_end == 0 {
        return Ok((0, 0));
    }
    let start = at_end.saturating_sub(FINGERPRINT_BYTES);
    let len = at_end - start;
    let mut buf = Vec::with_capacity(len as usize);
    file.seek(SeekFrom::Start(start))?;
    file.take(len).read_to_end(&mut buf)?;
    let hash = buf.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    });
    Ok((hash, buf.len() as u64))
}

/// FNV-1a fingerprint of up to `FINGERPRINT_BYTES` ending at byte offset `at_end` to detect replaced-end rewrites (#879).
pub fn file_tail_fingerprint(path: &Path, at_end: u64) -> io::Result<(u64, u64)> {
    if at_end == 0 {
        return Ok((0, 0));
    }
    let mut file = File::open(path)?;
    file_tail_fingerprint_handle(&mut file, at_end)
}

/// One deduplicated assistant request across all its JSONL lines.
struct RequestRecord {
    first_ts_sec: i64,
    model: String,
    input: u64,
    cached: u64,
    write_5m: u64,
    write_1h: u64,
    output: u64,
}

/// Result of scanning a transcript (and its moved history if needed) back to `cutoff_sec`.
#[derive(Debug, Default)]
pub struct ClaudeScan {
    pub buckets: BTreeMap<SliceKey, BTreeMap<String, Bucket>>,
    pub newest_hour: Option<i64>,
}

/// How to scan a transcript/history pair (U4, #900, #879).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanMode {
    /// Transcript only grew and history is unchanged: read backwards to `cutoff_sec`, stopping at an old usage line
    /// when no compaction occurred at or after `cutoff_sec`; if a `compact_boundary >= cutoff_sec` is seen, tolerate
    /// preserved old lines before it and also scan `history.jsonl`.
    GrownOnly,
    /// History changed, file shrank, or file was rewritten: read the whole transcript (tolerating preserved old lines)
    /// and scan `history.jsonl` backwards until a `compact_boundary` older than `cutoff_sec`.
    FullWithHistory,
}

/// Scans `transcript` (and `history/history.jsonl` when needed) backwards for requests with `first_ts_sec >= cutoff_sec`.
///
/// Stopping rule in `history.jsonl` (from `TranscriptKeep.cs` and `TranscriptImages.MoveNow`):
/// `MoveNow` only moves lines strictly before the last `compact_boundary` in transcript order and appends each move to
/// `history.jsonl`. Preserved old lines stay before the boundary and may be moved by a *later* compaction behind newer
/// lines, so a single old usage line cannot stop the scan. However, a `compact_boundary` line `B` at time `T_b` stays
/// in the live transcript until a later compaction moves it, and every line before `B` in `history.jsonl` came either
/// from an earlier move (`ts <= T_b`) or from before `B` in the same move (`ts <= T_b`). Therefore, once a
/// `compact_boundary` with `T_b < cutoff_sec` is reached while scanning backwards, no earlier line can be `>= cutoff_sec`.
pub fn scan_claude_transcript(
    transcript: &Path,
    cutoff_sec: i64,
    boundaries: &[i64],
    mode: ScanMode,
) -> io::Result<ClaudeScan> {
    let mut records: HashMap<String, RequestRecord> = HashMap::new();
    let mut unnamed_seq: u64 = 0;

    let read_history = match mode {
        ScanMode::GrownOnly => {
            let outcome = scan_one_file(transcript, cutoff_sec, true, &mut records, &mut unnamed_seq)?;
            // If we reached the start of the transcript without stopping on an old line or old boundary, or if we
            // crossed a compaction boundary at/after cutoff_sec, history.jsonl may hold lines in cutoff_sec's hour.
            !outcome.stopped_before_boundary && (outcome.saw_recent_boundary || !outcome.stopped_on_old_usage)
        }
        ScanMode::FullWithHistory => {
            // Read the whole transcript without stopping early so preserved old lines never hide newer ones.
            scan_one_file(transcript, cutoff_sec, false, &mut records, &mut unnamed_seq)?;
            true
        }
    };

    if read_history {
        if let Some(history) = history_path(transcript) {
            match scan_history_file(&history, cutoff_sec, &mut records, &mut unnamed_seq) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }

    let mut scan = ClaudeScan::default();
    for rec in records.into_values() {
        if rec.first_ts_sec < cutoff_sec {
            continue;
        }
        let hour = rec.first_ts_sec.div_euclid(3600) * 3600;
        if scan.newest_hour.is_none_or(|prev| hour > prev) {
            scan.newest_hour = Some(hour);
        }
        let key = slice_key(rec.first_ts_sec, boundaries);
        let bucket = scan.buckets.entry(key).or_default().entry(rec.model).or_default();
        bucket.requests += 1;
        bucket.input += rec.input;
        bucket.cached += rec.cached;
        bucket.write_5m += rec.write_5m;
        bucket.write_1h += rec.write_1h;
        bucket.output += rec.output;
    }
    Ok(scan)
}

#[derive(Default)]
struct FileScanOutcome {
    stopped_on_old_usage: bool,
    stopped_before_boundary: bool,
    saw_recent_boundary: bool,
}

fn scan_one_file(
    path: &Path,
    cutoff_sec: i64,
    stop_early: bool,
    records: &mut HashMap<String, RequestRecord>,
    unnamed_seq: &mut u64,
) -> io::Result<FileScanOutcome> {
    let mut file = File::open(path)?;
    let usage_finder = memmem::Finder::new(b"\"usage\"");
    let boundary_finder = memmem::Finder::new(b"compact_boundary");
    let mut outcome = FileScanOutcome::default();

    for_each_line_backward(&mut file, u64::MAX, |line| {
        let has_usage = usage_finder.find(line).is_some();
        let has_boundary = boundary_finder.find(line).is_some();
        if !has_usage && !has_boundary {
            return true;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        if has_boundary && is_compact_boundary(&v) {
            if let Some(ts_sec) = line_timestamp_sec(&v) {
                if ts_sec < cutoff_sec {
                    if stop_early {
                        outcome.stopped_before_boundary = true;
                        return false;
                    }
                } else {
                    outcome.saw_recent_boundary = true;
                }
            }
            return true;
        }
        if !has_usage {
            return true;
        }
        let stop = take_assistant_line(&v, cutoff_sec, records, unnamed_seq);
        if stop && stop_early && !outcome.saw_recent_boundary {
            outcome.stopped_on_old_usage = true;
            return false;
        }
        true
    })?;
    Ok(outcome)
}

/// Scans `history.jsonl` backwards, tolerating preserved old usage lines and stopping only at a `compact_boundary`
/// older than `cutoff_sec` (or the start of the file).
fn scan_history_file(
    path: &Path,
    cutoff_sec: i64,
    records: &mut HashMap<String, RequestRecord>,
    unnamed_seq: &mut u64,
) -> io::Result<()> {
    let mut file = File::open(path)?;
    let usage_finder = memmem::Finder::new(b"\"usage\"");
    let boundary_finder = memmem::Finder::new(b"compact_boundary");

    for_each_line_backward(&mut file, u64::MAX, |line| {
        let has_usage = usage_finder.find(line).is_some();
        let has_boundary = boundary_finder.find(line).is_some();
        if !has_usage && !has_boundary {
            return true;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        if has_boundary && is_compact_boundary(&v) {
            if let Some(ts_sec) = line_timestamp_sec(&v) {
                if ts_sec < cutoff_sec {
                    return false;
                }
            }
            return true;
        }
        if has_usage {
            let _ = take_assistant_line(&v, cutoff_sec, records, unnamed_seq);
        }
        true
    })?;
    Ok(())
}

fn is_compact_boundary(v: &Value) -> bool {
    v.get("type").and_then(Value::as_str) == Some("system")
        && v.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
        && v.get("isSidechain").and_then(Value::as_bool) != Some(true)
}

fn line_timestamp_sec(v: &Value) -> Option<i64> {
    v.get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_timestamp)
        .map(|ms| ms.div_euclid(1000))
}

/// Processes one assistant JSON line read in reverse order.
/// Returns `true` if the line's timestamp is strictly before `cutoff_sec`.
fn take_assistant_line(
    v: &Value,
    cutoff_sec: i64,
    records: &mut HashMap<String, RequestRecord>,
    unnamed_seq: &mut u64,
) -> bool {
    if v.get("type").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    // Skip lines copied from another conversation by a fork (U2, #877).
    if v.get("forkedFrom")
        .is_some_and(|f| !f.is_null() && f != &Value::Bool(false))
    {
        return false;
    }
    let Some(ts_sec) = line_timestamp_sec(v) else {
        return false;
    };
    let Some(message) = v.get("message") else {
        return false;
    };
    let Some(usage) = message.get("usage").filter(|u| u.is_object()) else {
        return false;
    };
    let msg_id = message.get("id").and_then(Value::as_str).filter(|s| !s.is_empty());

    if ts_sec < cutoff_sec {
        // Pull the start time back if this older line belongs to a message already seen at or after cutoff_sec.
        if let Some(id) = msg_id {
            if let Some(existing) = records.get_mut(id) {
                existing.first_ts_sec = existing.first_ts_sec.min(ts_sec);
            }
        }
        return true;
    }

    let Some(model) = message
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty() && !m.starts_with('<'))
    else {
        return false;
    };

    let key = match msg_id {
        Some(id) => id.to_owned(),
        None => {
            *unnamed_seq += 1;
            format!("__anon_{}", *unnamed_seq)
        }
    };

    // Reading backwards: the first valid usage seen for a message id is its final one; older lines only move
    // `first_ts_sec` back (U1, #878).
    match records.get_mut(&key) {
        Some(existing) => {
            existing.first_ts_sec = existing.first_ts_sec.min(ts_sec);
        }
        None => {
            let input = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
            let cached = usage
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
            let (write_5m, write_1h) = cache_writes(usage);
            records.insert(
                key,
                RequestRecord {
                    first_ts_sec: ts_sec,
                    model: model.to_owned(),
                    input,
                    cached,
                    write_5m,
                    write_1h,
                    output,
                },
            );
        }
    }
    false
}

fn cache_writes(usage: &Value) -> (u64, u64) {
    if let Some(cc) = usage.get("cache_creation").and_then(Value::as_object) {
        let w5 = cc.get("ephemeral_5m_input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let w1 = cc.get("ephemeral_1h_input_tokens").and_then(Value::as_u64).unwrap_or(0);
        if w5 > 0 || w1 > 0 {
            return (w5, w1);
        }
    }
    let fallback = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    (fallback, 0)
}
