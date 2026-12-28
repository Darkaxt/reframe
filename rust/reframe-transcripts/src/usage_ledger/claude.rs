//! Backward scanning of Claude Code / ChatGPT transcripts, their moved history and subagent files (U1, U2, U4).

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::backward::{for_each_line_backward, history_path};
use crate::overview::{parse_timestamp, Home};

use super::store::{slice_key, Bucket, SliceKey};

/// A JSONL file to scan, with the session id of the thread it belongs to.
#[derive(Debug, Clone)]
pub struct ClaudeFile {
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
            out.push(ClaudeFile {
                provider_hint: provider.to_owned(),
                session_id: session_id.to_owned(),
                path,
                is_subagent: true,
            });
        }
    }
}

/// One deduplicated assistant request across all its JSONL lines.
struct RequestRecord {
    first_ts_sec: i64,
    best_ts_sec: i64,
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

/// Scans `transcript` backwards from its end until timestamps fall below `cutoff_sec`; if the start of `transcript`
/// is reached without hitting `cutoff_sec`, continues into `history/history.jsonl` so lines moved by compaction are
/// never lost or double-counted (U4).
pub fn scan_claude_transcript(transcript: &Path, cutoff_sec: i64, resets: &[i64]) -> io::Result<ClaudeScan> {
    let mut records: HashMap<String, RequestRecord> = HashMap::new();
    let mut unnamed_seq: u64 = 0;

    let hit_cutoff = scan_one_file(transcript, cutoff_sec, &mut records, &mut unnamed_seq)?;
    if !hit_cutoff {
        if let Some(history) = history_path(transcript) {
            if history.is_file() {
                let _ = scan_one_file(&history, cutoff_sec, &mut records, &mut unnamed_seq);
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
        let key = slice_key(rec.first_ts_sec, resets);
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

/// Returns `true` if scanning stopped because a line older than `cutoff_sec` was encountered.
fn scan_one_file(
    path: &Path,
    cutoff_sec: i64,
    records: &mut HashMap<String, RequestRecord>,
    unnamed_seq: &mut u64,
) -> io::Result<bool> {
    let mut file = File::open(path)?;
    let mut hit_cutoff = false;
    for_each_line_backward(&mut file, u64::MAX, |line| {
        if !contains_usage(line) {
            return true;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            return true;
        }
        let Some(ts_ms) = v.get("timestamp").and_then(Value::as_str).and_then(parse_timestamp) else {
            return true;
        };
        let ts_sec = ts_ms.div_euclid(1000);
        let Some(message) = v.get("message") else {
            return true;
        };
        let Some(usage) = message.get("usage").filter(|u| u.is_object()) else {
            return true;
        };
        let msg_id = message.get("id").and_then(Value::as_str).filter(|s| !s.is_empty());

        if ts_sec < cutoff_sec {
            // If this older line belongs to a message already seen at or after cutoff_sec, pull its start time back
            // so it is not double-counted in the newer hour.
            if let Some(id) = msg_id {
                if let Some(existing) = records.get_mut(id) {
                    existing.first_ts_sec = existing.first_ts_sec.min(ts_sec);
                }
            }
            hit_cutoff = true;
            return false;
        }

        let Some(model) = message
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty() && !m.starts_with('<'))
        else {
            return true;
        };

        let input = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cached = usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        let (write_5m, write_1h) = cache_writes(usage);

        let key = match msg_id {
            Some(id) => id.to_owned(),
            None => {
                *unnamed_seq += 1;
                format!("__anon_{}", *unnamed_seq)
            }
        };

        match records.get_mut(&key) {
            Some(existing) => {
                existing.first_ts_sec = existing.first_ts_sec.min(ts_sec);
                if output > existing.output || (output == existing.output && ts_sec > existing.best_ts_sec) {
                    existing.best_ts_sec = ts_sec;
                    existing.input = input;
                    existing.cached = cached;
                    existing.write_5m = write_5m;
                    existing.write_1h = write_1h;
                    existing.output = output;
                }
            }
            None => {
                records.insert(
                    key,
                    RequestRecord {
                        first_ts_sec: ts_sec,
                        best_ts_sec: ts_sec,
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
        true
    })?;
    Ok(hit_cutoff)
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

/// Fast byte check for `"usage"` before parsing JSON (most transcript lines are large tool results).
fn contains_usage(line: &[u8]) -> bool {
    const NEEDLE: &[u8] = b"\"usage\"";
    line.windows(NEEDLE.len()).any(|w| w == NEEDLE)
}
