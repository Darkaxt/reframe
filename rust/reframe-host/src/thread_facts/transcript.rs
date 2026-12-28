//! Bounded backward transcript scanning for Claude Code (including moved history) and agy.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use reframe_transcripts::overview::parse_timestamp;
use serde_json::Value;

/// Maximum bytes read backwards from the transcript during a hook or tool inspection.
pub(crate) const TAIL_READ_LIMIT: u64 = 64 * 1024 * 1024;
/// Maximum bytes read backwards across transcript + moved history when seeding compaction history once.
pub(crate) const SEED_READ_LIMIT: u64 = 256 * 1024 * 1024;
const CHUNK_SIZE: usize = 64 * 1024;
const MAX_BOUNDARIES_TO_INSPECT: usize = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PeriodStart {
    pub start_tokens: u64,
    pub window_tokens: Option<u64>,
    /// Largest measured parts in characters, sorted descending.
    pub largest_parts: Vec<(&'static str, u64)>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ClaudeSnapshot {
    pub period_start: Option<PeriodStart>,
    /// Latest attached skill copies (`(name, content)`) from the last `invoked_skills` attachment plus later Skill calls.
    pub attached_skills: Vec<(String, String)>,
    /// `(skill_name_lower, hash8)` of management skills already delivered via `hook_additional_context` in the current period.
    pub delivered_in_period: HashSet<(String, String)>,
}

/// Companion history file for a Claude Code transcript `<dir>/<session>.jsonl` -> `<dir>/<session>/history/history.jsonl`.
pub(crate) fn history_path(transcript: &Path) -> Option<PathBuf> {
    let stem = transcript.file_stem()?;
    let parent = transcript.parent()?;
    Some(parent.join(stem).join("history").join("history.jsonl"))
}

/// Scans lines from the end of `reader` backwards in chunks, reading at most `max_bytes`.
/// Calls `on_line` for each complete line (newest first); stops early when `on_line` returns `false`.
/// Returns the number of bytes read.
pub(crate) fn for_each_line_backward<R: Read + Seek>(
    reader: &mut R,
    max_bytes: u64,
    mut on_line: impl FnMut(&[u8]) -> bool,
) -> io::Result<u64> {
    let len = reader.seek(SeekFrom::End(0))?;
    if len == 0 || max_bytes == 0 {
        return Ok(0);
    }
    let stop_at = len.saturating_sub(max_bytes);
    let mut pos = len;
    let mut carry: Vec<u8> = Vec::new();
    let mut total_read = 0u64;

    while pos > stop_at {
        let chunk_start = pos.saturating_sub(CHUNK_SIZE as u64).max(stop_at);
        let chunk_len = (pos - chunk_start) as usize;
        reader.seek(SeekFrom::Start(chunk_start))?;
        let mut buf = vec![0u8; chunk_len];
        reader.read_exact(&mut buf)?;
        total_read += chunk_len as u64;
        if !carry.is_empty() {
            buf.extend_from_slice(&carry);
            carry.clear();
        }
        let mut end = buf.len();
        let mut stopped = false;
        while let Some(nl) = buf[..end].iter().rposition(|&b| b == b'\n') {
            let line = strip_cr(&buf[nl + 1..end]);
            if !line.is_empty() && !on_line(line) {
                stopped = true;
                break;
            }
            end = nl;
        }
        if stopped {
            return Ok(total_read);
        }
        if chunk_start == 0 {
            let line = strip_cr(&buf[..end]);
            if !line.is_empty() {
                let _ = on_line(line);
            }
            break;
        }
        if chunk_start > stop_at {
            carry = buf[..end].to_vec();
        }
        pos = chunk_start;
    }
    Ok(total_read)
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Seeds compaction timestamps (UTC ms) from a Claude Code transcript and its moved `history/history.jsonl`.
pub(crate) fn seed_claude_compactions(transcript: &Path, limit: u64) -> Vec<i64> {
    let mut times = Vec::new();
    let mut remaining = limit;
    if let Ok(mut file) = File::open(transcript) {
        if let Ok(read) = scan_claude_boundaries(&mut file, remaining, &mut times) {
            remaining = remaining.saturating_sub(read);
        }
    }
    if remaining > 0 {
        if let Some(hist) = history_path(transcript).filter(|p| p.is_file()) {
            if let Ok(mut file) = File::open(hist) {
                let _ = scan_claude_boundaries(&mut file, remaining, &mut times);
            }
        }
    }
    times.sort_unstable();
    times.dedup();
    times
}

fn scan_claude_boundaries<R: Read + Seek>(reader: &mut R, limit: u64, out: &mut Vec<i64>) -> io::Result<u64> {
    for_each_line_backward(reader, limit, |line| {
        if !contains_subslice(line, b"compact_boundary") {
            return true;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        if v["isSidechain"].as_bool() == Some(true) {
            return true;
        }
        if v["type"] == "system" && v["subtype"] == "compact_boundary" {
            if let Some(ts) = v["timestamp"].as_str().and_then(parse_timestamp) {
                out.push(ts);
            }
        }
        true
    })
}

/// Seeds compaction timestamps (UTC ms) from an agy transcript's `CHECKPOINT` lines when timestamps are present.
pub(crate) fn seed_agy_compactions(transcript: &Path, limit: u64) -> Vec<i64> {
    let mut times = Vec::new();
    if let Ok(mut file) = File::open(transcript) {
        let _ = for_each_line_backward(&mut file, limit, |line| {
            if !contains_subslice(line, b"CHECKPOINT") {
                return true;
            }
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                return true;
            };
            if v["type"] == "CHECKPOINT" && v["source"] == "SYSTEM" && v["status"] == "DONE" {
                let ts = v["timestamp"]
                    .as_str()
                    .or_else(|| v["createdAt"].as_str())
                    .or_else(|| v["completedAt"].as_str())
                    .or_else(|| v.pointer("/metadata/createdAt").and_then(Value::as_str))
                    .and_then(parse_timestamp)
                    .or_else(|| v["timestamp"].as_i64());
                if let Some(ms) = ts {
                    times.push(ms);
                }
            }
            true
        });
    }
    times.sort_unstable();
    times.dedup();
    times
}

enum Event {
    Boundary {
        pre_tokens: Option<u64>,
    },
    AssistantUsage {
        total_tokens: u64,
    },
    Summary {
        chars: u64,
    },
    Part {
        label: &'static str,
        chars: u64,
    },
    InvokedSkills {
        chars: u64,
        skills: Vec<(String, String)>,
    },
    SkillCall {
        id: String,
        name: String,
    },
    SkillResult {
        tool_use_id: Option<String>,
        content: String,
    },
    HookContext {
        markers: Vec<(String, String)>,
    },
}

/// Reads at most `limit` bytes backwards from a Claude Code transcript and extracts previous-period start size,
/// peak window, largest parts, latest attached skills, and management skills already delivered in the current period.
pub(crate) fn inspect_claude_transcript(path: &Path, limit: u64) -> ClaudeSnapshot {
    let Ok(mut file) = File::open(path) else {
        return ClaudeSnapshot::default();
    };
    inspect_claude_reader(&mut file, limit)
}

pub(crate) fn inspect_claude_reader<R: Read + Seek>(reader: &mut R, limit: u64) -> ClaudeSnapshot {
    let mut rev_events: Vec<Event> = Vec::new();
    let mut boundaries_seen = 0usize;
    let _ = for_each_line_backward(reader, limit, |line| {
        if !might_be_relevant(line) {
            return true;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        if v["isSidechain"].as_bool() == Some(true) {
            return true;
        }
        let is_boundary = collect_event(&v, &mut rev_events);
        if is_boundary {
            boundaries_seen += 1;
            if boundaries_seen >= MAX_BOUNDARIES_TO_INSPECT {
                return false;
            }
        }
        true
    });
    rev_events.reverse();
    analyze_events(&rev_events)
}

fn might_be_relevant(line: &[u8]) -> bool {
    contains_subslice(line, b"compact_boundary")
        || contains_subslice(line, b"isCompactSummary")
        || contains_subslice(line, b"\"attachment\"")
        || contains_subslice(line, b"\"usage\"")
        || contains_subslice(line, b"\"Skill\"")
        || contains_subslice(line, b"Base directory for this skill:")
        || contains_subslice(line, b"hook_additional_context")
}

fn collect_event(v: &Value, out: &mut Vec<Event>) -> bool {
    let kind = v["type"].as_str().unwrap_or("");
    if kind == "system" && v["subtype"] == "compact_boundary" {
        let pre = v.pointer("/compactMetadata/preTokens").and_then(Value::as_u64);
        out.push(Event::Boundary { pre_tokens: pre });
        return true;
    }
    if kind == "user" && v["isCompactSummary"].as_bool() == Some(true) {
        let chars = message_content_chars(&v["message"]);
        if chars > 0 {
            out.push(Event::Summary { chars });
        }
        return false;
    }
    if kind == "attachment" {
        collect_attachment(v, out);
        return false;
    }
    if kind == "assistant" {
        if let Some(usage) = v.pointer("/message/usage") {
            let total = usage["input_tokens"].as_u64().unwrap_or(0)
                + usage["cache_read_input_tokens"].as_u64().unwrap_or(0)
                + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0);
            if total > 0 {
                out.push(Event::AssistantUsage { total_tokens: total });
            }
        }
        if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
            for block in blocks {
                if block["type"] == "tool_use" && block["name"] == "Skill" {
                    let id = block["id"].as_str().unwrap_or("").to_owned();
                    if let Some(name) = block
                        .pointer("/input/skill")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        out.push(Event::SkillCall {
                            id,
                            name: name.to_owned(),
                        });
                    }
                }
            }
        }
        return false;
    }
    if kind == "user" {
        collect_skill_result(v, out);
    }
    false
}

fn collect_attachment(v: &Value, out: &mut Vec<Event>) {
    let att = &v["attachment"];
    let atype = att["type"].as_str().unwrap_or("");
    let rendered = v["rendered"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| att["rendered"].as_str())
        .unwrap_or("");
    match atype {
        "invoked_skills" => {
            let mut skills = Vec::new();
            let mut chars = 0u64;
            if let Some(list) = att["skills"].as_array() {
                for item in list {
                    let name = item["name"].as_str().unwrap_or("").trim();
                    let content = item["content"].as_str().unwrap_or("");
                    if !name.is_empty() {
                        chars += content.chars().count() as u64;
                        skills.push((name.to_owned(), content.to_owned()));
                    }
                }
            }
            if chars == 0 && !rendered.is_empty() {
                chars = rendered.chars().count() as u64;
            }
            out.push(Event::InvokedSkills { chars, skills });
        }
        "instructions" => {
            let chars = if !rendered.is_empty() {
                rendered.chars().count() as u64
            } else {
                att["files"]
                    .as_array()
                    .map(|files| {
                        files
                            .iter()
                            .filter_map(|f| f["content"].as_str())
                            .map(|s| s.chars().count() as u64)
                            .sum()
                    })
                    .unwrap_or(0)
            };
            if chars > 0 {
                out.push(Event::Part {
                    label: "instructions",
                    chars,
                });
            }
        }
        "memory" | "memory_files" | "claude_md" => {
            let chars = attachment_chars(att, rendered);
            if chars > 0 {
                out.push(Event::Part { label: "memory", chars });
            }
        }
        "skill_listing" => {
            let chars = att["content"]
                .as_str()
                .map(|s| s.chars().count() as u64)
                .filter(|&n| n > 0)
                .unwrap_or_else(|| rendered.chars().count() as u64);
            if chars > 0 {
                out.push(Event::Part {
                    label: "skill list",
                    chars,
                });
            }
        }
        "deferred_tools_record" | "agent_listing_delta" | "mcp_instructions_delta" => {
            let chars = attachment_chars(att, rendered);
            if chars > 0 {
                out.push(Event::Part {
                    label: "tool list",
                    chars,
                });
            }
        }
        "hook_additional_context" => {
            let text = if !rendered.is_empty() {
                rendered
            } else {
                att["content"].as_str().unwrap_or("")
            };
            let markers = extract_management_markers(text);
            if !markers.is_empty() {
                out.push(Event::HookContext { markers });
            }
        }
        _ => {}
    }
}

fn attachment_chars(att: &Value, rendered: &str) -> u64 {
    if !rendered.is_empty() {
        return rendered.chars().count() as u64;
    }
    if let Some(s) = att["content"].as_str() {
        return s.chars().count() as u64;
    }
    if let Some(entries) = att.get("entries") {
        return entries.to_string().chars().count() as u64;
    }
    0
}

fn collect_skill_result(v: &Value, out: &mut Vec<Event>) {
    let content = &v["message"]["content"];
    if let Some(text) = content.as_str() {
        if text.contains("Base directory for this skill:") {
            out.push(Event::SkillResult {
                tool_use_id: None,
                content: text.to_owned(),
            });
        }
    } else if let Some(blocks) = content.as_array() {
        for block in blocks {
            if block["type"] == "tool_result" {
                let id = block["tool_use_id"].as_str().map(str::to_owned);
                let text = extract_block_text(&block["content"]);
                if text.contains("Base directory for this skill:") {
                    out.push(Event::SkillResult {
                        tool_use_id: id,
                        content: text,
                    });
                }
            } else if block["type"] == "text" {
                if let Some(text) = block["text"].as_str() {
                    if text.contains("Base directory for this skill:") {
                        out.push(Event::SkillResult {
                            tool_use_id: None,
                            content: text.to_owned(),
                        });
                    }
                }
            }
        }
    }
}

fn message_content_chars(message: &Value) -> u64 {
    match &message["content"] {
        Value::String(s) => s.chars().count() as u64,
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .map(|s| s.chars().count() as u64)
            .sum(),
        _ => 0,
    }
}

fn extract_block_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn extract_management_markers(text: &str) -> Vec<(String, String)> {
    const PREFIX: &str = "[Reframe: management skill ";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(idx) = rest.find(PREFIX) {
        rest = &rest[idx + PREFIX.len()..];
        let Some(open) = rest.find(" (") else {
            break;
        };
        let name = rest[..open].trim();
        let after = &rest[open + 2..];
        let Some(close) = after.find(')') else {
            break;
        };
        let hash = after[..close].trim();
        if !name.is_empty() && hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            out.push((name.to_ascii_lowercase(), hash.to_ascii_lowercase()));
        }
        rest = &after[close + 1..];
    }
    out
}

fn analyze_events(events: &[Event]) -> ClaudeSnapshot {
    let mut peak_window: Option<u64> = None;
    let mut last_complete_period: Option<(u64, HashMap<&'static str, u64>)> = None;

    let mut in_period = false;
    let mut period_has_usage = false;
    let mut period_parts: HashMap<&'static str, u64> = HashMap::new();

    let mut attached_order: Vec<String> = Vec::new();
    let mut attached_map: HashMap<String, (String, String)> = HashMap::new();
    let mut pending_skill_by_id: HashMap<String, String> = HashMap::new();
    let mut last_pending_skill: Option<String> = None;
    let mut delivered_in_period: HashSet<(String, String)> = HashSet::new();

    for event in events {
        match event {
            Event::Boundary { pre_tokens } => {
                if let Some(pre) = *pre_tokens {
                    peak_window = Some(peak_window.map_or(pre, |cur| cur.max(pre)));
                }
                in_period = true;
                period_has_usage = false;
                period_parts.clear();
                delivered_in_period.clear();
            }
            Event::AssistantUsage { total_tokens } => {
                if in_period && !period_has_usage {
                    period_has_usage = true;
                    last_complete_period = Some((*total_tokens, period_parts.clone()));
                }
            }
            Event::Summary { chars } => {
                if in_period && !period_has_usage {
                    *period_parts.entry("summary").or_insert(0) += *chars;
                }
            }
            Event::Part { label, chars } => {
                if in_period && !period_has_usage {
                    *period_parts.entry(label).or_insert(0) += *chars;
                }
            }
            Event::InvokedSkills { chars, skills } => {
                if in_period && !period_has_usage && *chars > 0 {
                    *period_parts.entry("skills").or_insert(0) += *chars;
                }
                attached_order.clear();
                attached_map.clear();
                for (name, content) in skills {
                    let key = name.to_ascii_lowercase();
                    if !attached_map.contains_key(&key) {
                        attached_order.push(key.clone());
                    }
                    attached_map.insert(key, (name.clone(), content.clone()));
                }
            }
            Event::SkillCall { id, name } => {
                if !id.is_empty() {
                    pending_skill_by_id.insert(id.clone(), name.clone());
                }
                last_pending_skill = Some(name.clone());
            }
            Event::SkillResult { tool_use_id, content } => {
                let name = tool_use_id
                    .as_deref()
                    .and_then(|id| pending_skill_by_id.remove(id))
                    .or_else(|| last_pending_skill.take());
                if let Some(name) = name {
                    let key = name.to_ascii_lowercase();
                    if !attached_map.contains_key(&key) {
                        attached_order.push(key.clone());
                    }
                    attached_map.insert(key, (name, content.clone()));
                }
            }
            Event::HookContext { markers } => {
                for m in markers {
                    delivered_in_period.insert(m.clone());
                }
            }
        }
    }

    let period_start = last_complete_period.map(|(start_tokens, parts)| {
        let mut largest_parts: Vec<(&'static str, u64)> = parts.into_iter().filter(|&(_, n)| n > 0).collect();
        largest_parts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        PeriodStart {
            start_tokens,
            window_tokens: peak_window,
            largest_parts,
        }
    });

    let attached_skills = attached_order
        .into_iter()
        .filter_map(|k| attached_map.remove(&k))
        .collect();

    ClaudeSnapshot {
        period_start,
        attached_skills,
        delivered_in_period,
    }
}
