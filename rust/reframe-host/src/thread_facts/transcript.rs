//! Bounded backward transcript scanning for Claude Code (including moved history) and agy.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use memchr::{memmem, memrchr};
use reframe_transcripts::overview::parse_timestamp;
use serde_json::Value;

use super::skills::normalize_path_cmp;

/// Maximum bytes read backwards from the transcript during a hook or tool inspection.
pub(crate) const TAIL_READ_LIMIT: u64 = 64 * 1024 * 1024;
/// Maximum bytes the thread tool reads backwards across transcript + moved history to count earlier compactions, as a
/// caller waits for it. The host counts them in the background, without this limit.
pub(crate) const SEED_READ_LIMIT: u64 = 256 * 1024 * 1024;
const CHUNK_SIZE: usize = 256 * 1024;
/// The period under way and the one before it.
const BOUNDARIES_TO_INSPECT: usize = 2;
/// The client also compacts a thread left alone for about an hour, however much room it has, and calls that automatic too.
/// Only a compaction sooner after the last answer tells how much a thread has room for.
const LEFT_ALONE_MS: i64 = 30 * 60_000;
const SKILL_FOLDER: &str = "Base directory for this skill:";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PeriodStart {
    pub start_tokens: u64,
    /// How many tokens this period had room for: what it held when its client compacted it by itself. Not known while it goes on,
    /// nor from a compaction somebody asked for or one while the thread was left alone.
    pub compacts_at: Option<u64>,
    /// The least and the most it can have held when its client compacted it by itself, while the exact figure is not written yet.
    pub compacts_within: Option<(u64, u64)>,
    /// What the period before held when the client compacted it by itself: the model or its window may have changed since.
    pub before_at: Option<u64>,
    /// Largest measured parts in characters, sorted descending.
    pub largest_parts: Vec<(&'static str, u64)>,
}

/// A skill's text as the client gave it to the model in the period under way: attached again after the compaction, or
/// opened since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillCopy {
    /// The client's own name for it (`skill`, or `plugin:skill`); for a call only its folder's name is known.
    pub name: String,
    /// Whether `name` is the client's own.
    pub named: bool,
    /// The skill's folder as the copy's first line gives it: two plugins may have a skill of one name.
    pub folder: Option<String>,
    pub content: String,
}

impl SkillCopy {
    fn same_skill(&self, other: &Self) -> bool {
        match (&self.folder, &other.folder) {
            (Some(a), Some(b)) => normalize_path_cmp(Path::new(a)) == normalize_path_cmp(Path::new(b)),
            _ => self.name.eq_ignore_ascii_case(&other.name),
        }
    }
}

impl ClaudeSnapshot {
    /// The client said that it compacts by itself now, and has not written down yet at how many tokens: at least those of its
    /// last answer, at most these with all that came after (a token has a byte or more) and a margin of 5%. Both held in
    /// each of 1,690 automatic compactions.
    pub(crate) fn compacted_by_itself(&mut self, now_ms: i64) {
        if let (Some(start), Some((tokens, at))) = (self.period_start.as_mut(), self.last_answer) {
            let most = tokens + tokens / 20 + self.after_last_answer;
            start.compacts_within = (!left_alone(at, Some(now_ms))).then_some((tokens, most));
        }
    }

    /// At a compaction: the copies the client is seen to have attached for it, and those the thread had before of which that
    /// is not known yet.
    pub(crate) fn attached_and_open(&self) -> (Vec<SkillCopy>, Vec<SkillCopy>) {
        let expected = self.expected_after_compaction();
        if self.just_compacted {
            expected.into_iter().partition(|copy| self.skills.contains(copy))
        } else {
            (Vec::new(), expected)
        }
    }

    /// The copies the client normally attaches after the compaction under way. Its hook runs before they are certain, and
    /// before or after the client writes the compaction's own lines.
    pub(crate) fn expected_after_compaction(&self) -> Vec<SkillCopy> {
        let mut out = self.skills.clone();
        for copy in &self.skills_before {
            if !out.iter().any(|held| held.same_skill(copy)) {
                out.push(copy.clone());
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ClaudeSnapshot {
    pub period_start: Option<PeriodStart>,
    /// The tokens and the time of the last answer, while the measured period goes on as far as the transcript tells.
    pub last_answer: Option<(u64, Option<i64>)>,
    /// The most tokens that answer and the lines after it can have added.
    pub after_last_answer: u64,
    /// The transcript ends with a compaction the model has not answered after: `skills` are what the client attached for it.
    pub just_compacted: bool,
    /// The latest copy of each skill in the period under way.
    pub skills: Vec<SkillCopy>,
    /// What the period before had, while the model has not answered in the one under way.
    pub skills_before: Vec<SkillCopy>,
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
    // The parts of a line whose start is not read yet, last part first. A line with images is many chunks long: each
    // chunk is searched and copied once.
    let mut open: Vec<Vec<u8>> = Vec::new();
    let mut total_read = 0u64;

    while pos > stop_at {
        let chunk_start = pos.saturating_sub(CHUNK_SIZE as u64).max(stop_at);
        let mut buf = vec![0u8; (pos - chunk_start) as usize];
        reader.seek(SeekFrom::Start(chunk_start))?;
        reader.read_exact(&mut buf)?;
        total_read += buf.len() as u64;
        let mut end = buf.len();
        while let Some(nl) = memrchr(b'\n', &buf[..end]) {
            if !emit(&buf[nl + 1..end], &mut open, &mut on_line) {
                return Ok(total_read);
            }
            end = nl;
        }
        if chunk_start == 0 {
            emit(&buf[..end], &mut open, &mut on_line);
            break;
        }
        if end > 0 {
            buf.truncate(end);
            open.push(buf);
        }
        pos = chunk_start;
    }
    Ok(total_read)
}

/// Hands on the line that starts with `head` and goes on in the `open` parts; false when the reader wants no more.
fn emit(head: &[u8], open: &mut Vec<Vec<u8>>, on_line: &mut impl FnMut(&[u8]) -> bool) -> bool {
    if open.is_empty() {
        let line = strip_cr(head);
        return line.is_empty() || on_line(line);
    }
    let mut whole = head.to_vec();
    for part in open.drain(..).rev() {
        whole.extend_from_slice(&part);
    }
    let line = strip_cr(&whole);
    line.is_empty() || on_line(line)
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// The compactions found in a transcript, back to a horizon.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Seed {
    /// UTC milliseconds, sorted ascending.
    pub times: Vec<i64>,
    /// Everything back to the horizon was read, and every compaction in it has its time.
    pub complete: bool,
    /// When not complete: since when none is missing, where that is known.
    pub since: Option<i64>,
}

/// How one file's scan ended.
enum Scanned {
    /// The start of the file.
    All,
    /// A compaction older than the horizon.
    Horizon,
    /// The limit, or a read error.
    Part,
}

/// Finds the compactions since `horizon_ms` in a Claude Code transcript and its moved `history/history.jsonl`, reading
/// at most `limit` bytes. The transcript first: a part moved meanwhile is then found twice, not missed.
pub(crate) fn seed_claude_compactions(transcript: &Path, limit: u64, horizon_ms: i64) -> Seed {
    let mut seed = Seed::default();
    let mut remaining = limit;
    let mut scan = |path: &Path| match File::open(path) {
        Ok(mut file) => scan_claude_boundaries(&mut file, &mut remaining, horizon_ms, &mut seed.times),
        Err(_) => Scanned::Part,
    };
    let mut end = scan(transcript);
    // Looked for only now: the first part may have been moved while the transcript was read.
    if matches!(end, Scanned::All) {
        if let Some(history) = history_path(transcript) {
            // One that cannot be read is not one that is not there.
            let none = matches!(File::open(&history), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
            if !none {
                end = scan(&history);
            }
        }
    }
    seed.complete = !matches!(end, Scanned::Part);
    seed.times.sort_unstable();
    seed.times.dedup();
    seed.since = seed.times.first().copied();
    seed
}

/// When a line was written, in UTC milliseconds.
fn time_of(line: &Value) -> Option<i64> {
    line["timestamp"].as_str().and_then(parse_timestamp)
}

fn scan_claude_boundaries<R: Read + Seek>(
    reader: &mut R,
    remaining: &mut u64,
    horizon_ms: i64,
    out: &mut Vec<i64>,
) -> Scanned {
    let boundary = memmem::Finder::new("compact_boundary");
    let mut past = false;
    let len = reader.seek(SeekFrom::End(0));
    let read = for_each_line_backward(reader, *remaining, |line| {
        if boundary.find(line).is_none() {
            return true;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        if v["isSidechain"].as_bool() == Some(true) || v["type"] != "system" || v["subtype"] != "compact_boundary" {
            return true;
        }
        if let Some(ts) = time_of(&v) {
            past = ts < horizon_ms;
            if !past {
                out.push(ts);
            }
        }
        !past
    });
    ended(len, read, past, remaining)
}

/// `len`: the file's length before the scan, as a thread at work keeps writing.
fn ended(len: io::Result<u64>, read: io::Result<u64>, past: bool, remaining: &mut u64) -> Scanned {
    let (Ok(len), Ok(read)) = (len, read) else {
        return Scanned::Part;
    };
    *remaining = remaining.saturating_sub(read);
    if past {
        Scanned::Horizon
    } else if read >= len {
        Scanned::All
    } else {
        Scanned::Part
    }
}

/// As [`seed_claude_compactions`], from an agy transcript's `CHECKPOINT` lines. One without a time cannot be counted.
pub(crate) fn seed_agy_compactions(transcript: &Path, limit: u64, horizon_ms: i64) -> Seed {
    let mut seed = Seed::default();
    let Ok(mut file) = File::open(transcript) else {
        return seed;
    };
    let checkpoint = memmem::Finder::new("CHECKPOINT");
    let (mut past, mut untimed) = (false, false);
    let len = file.seek(SeekFrom::End(0));
    let read = for_each_line_backward(&mut file, limit, |line| {
        if checkpoint.find(line).is_none() {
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
            match ts {
                Some(ms) if ms < horizon_ms => past = true,
                Some(ms) => seed.times.push(ms),
                None => untimed = true,
            }
        }
        !past
    });
    let mut remaining = limit;
    seed.complete = !untimed && !matches!(ended(len, read, past, &mut remaining), Scanned::Part);
    seed.times.sort_unstable();
    seed.times.dedup();
    seed.since = seed.times.first().copied().filter(|_| !untimed);
    seed
}

enum Event {
    /// `auto_at`: the tokens held when the client compacted by itself.
    Boundary {
        auto_at: Option<u64>,
        at_ms: Option<i64>,
    },
    AssistantUsage {
        total_tokens: u64,
        at_ms: Option<i64>,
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
        skills: Vec<SkillCopy>,
    },
    SkillText(SkillCopy),
    HookContext {
        markers: Vec<(String, String)>,
    },
}

/// Reads at most `limit` bytes backwards from a Claude Code transcript and extracts the previous period's start
/// size and largest parts, where the client compacts, and the skills and management texts of the current period.
pub(crate) fn inspect_claude_transcript(path: &Path, limit: u64) -> ClaudeSnapshot {
    let Ok(mut file) = File::open(path) else {
        return ClaudeSnapshot::default();
    };
    inspect_claude_reader(&mut file, limit)
}

pub(crate) fn inspect_claude_reader<R: Read + Seek>(reader: &mut R, limit: u64) -> ClaudeSnapshot {
    let mut rev_events: Vec<Event> = Vec::new();
    let mut boundaries_seen = 0usize;
    let mut after_last_answer = 0u64;
    let mut answered = false;
    let needles = [
        "compact_boundary",
        "isCompactSummary",
        "\"attachment\"",
        "\"usage\"",
        SKILL_FOLDER,
    ]
    .map(memmem::Finder::new);
    let _ = for_each_line_backward(reader, limit, |line| {
        // The client keeps copies of what it sent the model in lines of their own: large, and nothing new.
        if line.starts_with(b"{\"type\":\"api-request-blob\"") {
            return true;
        }
        if !answered {
            after_last_answer += line.len() as u64;
        }
        if needles.iter().all(|n| n.find(line).is_none()) {
            return true;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        if v["isSidechain"].as_bool() == Some(true) {
            return true;
        }
        let is_boundary = collect_event(&v, &mut rev_events);
        if !answered && matches!(rev_events.last(), Some(Event::AssistantUsage { .. })) {
            answered = true;
            // Its own line is no longer than what it says; what it thought is only in its count.
            after_last_answer += v
                .pointer("/message/usage/output_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
        }
        if is_boundary {
            boundaries_seen += 1;
        }
        boundaries_seen < BOUNDARIES_TO_INSPECT
    });
    rev_events.reverse();
    ClaudeSnapshot {
        after_last_answer,
        ..analyze_events(&rev_events)
    }
}

fn collect_event(v: &Value, out: &mut Vec<Event>) -> bool {
    let kind = v["type"].as_str().unwrap_or("");
    if kind == "system" && v["subtype"] == "compact_boundary" {
        let meta = &v["compactMetadata"];
        let auto_at = (meta["trigger"] == "auto")
            .then(|| meta["preTokens"].as_u64())
            .flatten();
        out.push(Event::Boundary {
            auto_at,
            at_ms: time_of(v),
        });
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
                out.push(Event::AssistantUsage {
                    total_tokens: total,
                    at_ms: time_of(v),
                });
            }
        }
        return false;
    }
    if kind == "user" {
        collect_skill_text(v, out);
    }
    false
}

fn collect_attachment(v: &Value, out: &mut Vec<Event>) {
    let att = &v["attachment"];
    let atype = att["type"].as_str().unwrap_or("");
    // What the model was given: a text, or (Claude Code 2.1.3xx) a list of `{ "content": … }`.
    let rendered = text_of(&v["rendered"]);
    let rendered = rendered.as_str();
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
                        skills.push(SkillCopy {
                            name: name.to_owned(),
                            named: true,
                            folder: folder_line(content).map(str::to_owned),
                            content: content.to_owned(),
                        });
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
            let markers = extract_management_markers(&text_of(&att["content"]));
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
    let content = text_of(&att["content"]);
    if !content.is_empty() {
        return content.chars().count() as u64;
    }
    if let Some(entries) = att.get("entries") {
        return entries.to_string().chars().count() as u64;
    }
    0
}

/// The text of a skill the Skill tool opened: a user line of its own that starts with the skill's folder.
fn collect_skill_text(v: &Value, out: &mut Vec<Event>) {
    if v["isMeta"].as_bool() != Some(true) {
        return;
    }
    let content = &v["message"]["content"];
    let texts: Vec<&str> = match content {
        Value::String(text) => vec![text.as_str()],
        Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect(),
        _ => return,
    };
    for text in texts {
        let Some(folder) = folder_line(text) else {
            continue;
        };
        let name = folder.rsplit(['/', '\\']).next().unwrap_or("");
        if !name.is_empty() {
            out.push(Event::SkillText(SkillCopy {
                name: name.to_owned(),
                named: false,
                folder: Some(folder.to_owned()),
                content: text.to_owned(),
            }));
        }
    }
}

/// The folder that a skill's text names in its first line.
fn folder_line(text: &str) -> Option<&str> {
    let folder = text.strip_prefix(SKILL_FOLDER)?.lines().next()?;
    Some(folder.trim().trim_end_matches(['/', '\\'])).filter(|f| !f.is_empty())
}

/// The text in a value that is a string, a list, or an object with `text` or `content`.
fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(text_of)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => map
            .get("text")
            .or_else(|| map.get("content"))
            .map(text_of)
            .unwrap_or_default(),
        _ => String::new(),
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

/// A period the model has answered in.
struct Period {
    start: u64,
    parts: HashMap<&'static str, u64>,
    /// See [`PeriodStart`].
    before_at: Option<u64>,
    compacts_at: Option<u64>,
    ended: bool,
}

fn left_alone(answered: Option<i64>, compacted: Option<i64>) -> bool {
    matches!((answered, compacted), (Some(answered), Some(compacted)) if compacted - answered > LEFT_ALONE_MS)
}

fn analyze_events(events: &[Event]) -> ClaudeSnapshot {
    let mut before_at: Option<u64> = None;
    let mut measured: Option<Period> = None;
    // The tokens and the time of the last answer.
    let mut last: Option<(u64, Option<i64>)> = None;

    let mut in_period = false;
    let mut period_has_usage = false;
    let mut period_parts: HashMap<&'static str, u64> = HashMap::new();

    let mut skills: Vec<SkillCopy> = Vec::new();
    let mut skills_before: Vec<SkillCopy> = Vec::new();
    let mut delivered_in_period: HashSet<(String, String)> = HashSet::new();

    for event in events {
        match event {
            Event::Boundary { auto_at, at_ms } => {
                let room = auto_at.filter(|_| !left_alone(last.and_then(|l| l.1), *at_ms));
                if let Some(period) = measured.as_mut().filter(|_| period_has_usage) {
                    (period.compacts_at, period.ended) = (room, true);
                }
                before_at = room;
                // What the period before had is gone unless the client attaches it again.
                skills_before = std::mem::take(&mut skills);
                in_period = true;
                period_has_usage = false;
                period_parts.clear();
                delivered_in_period.clear();
            }
            Event::AssistantUsage { total_tokens, at_ms } => {
                last = Some((*total_tokens, *at_ms));
                if in_period && !period_has_usage {
                    period_has_usage = true;
                    skills_before.clear();
                    measured = Some(Period {
                        start: *total_tokens,
                        parts: period_parts.clone(),
                        before_at,
                        compacts_at: None,
                        ended: false,
                    });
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
            Event::InvokedSkills {
                chars,
                skills: attached,
            } => {
                if in_period && !period_has_usage && *chars > 0 {
                    *period_parts.entry("skills").or_insert(0) += *chars;
                }
                skills = attached.clone();
            }
            Event::SkillText(copy) => match skills.iter_mut().find(|held| held.same_skill(copy)) {
                Some(held) => held.content.clone_from(&copy.content),
                None => skills.push(copy.clone()),
            },
            Event::HookContext { markers } => {
                for m in markers {
                    delivered_in_period.insert(m.clone());
                }
            }
        }
    }

    let going_on = measured.as_ref().is_some_and(|p| !p.ended);
    let period_start = measured.map(|period| {
        let mut largest_parts: Vec<(&'static str, u64)> = period.parts.into_iter().filter(|&(_, n)| n > 0).collect();
        largest_parts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        PeriodStart {
            start_tokens: period.start,
            compacts_at: period.compacts_at,
            compacts_within: None,
            before_at: period.before_at,
            largest_parts,
        }
    });

    ClaudeSnapshot {
        period_start,
        last_answer: last.filter(|_| going_on),
        after_last_answer: 0,
        just_compacted: in_period && !period_has_usage,
        skills,
        skills_before,
        delivered_in_period,
    }
}
