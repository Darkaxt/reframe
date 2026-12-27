// Ported from OpenClaude 0.39.0:
// https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src
// Files: services/lsp/LSPDiagnosticRegistry.ts, services/lsp/passiveFeedback.ts,
// components/DiagnosticsDisplay.tsx, commands/diagnostics/diagnostics.ts

use regex::Regex;
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const MAX_PER_FILE: usize = 10;
const MAX_TOTAL: usize = 30;
const MAX_FILES: usize = 500;
const STORM_WINDOW: Duration = Duration::from_secs(60);
const STORM_BUCKET: Duration = Duration::from_secs(1);
const STORM_THRESHOLD: usize = 200;
const STORM_TOP_FILES: usize = 5;
const RECENT_WINDOW: Duration = Duration::from_secs(5 * 60);
const DEBOUNCE: Duration = Duration::from_millis(250);
const MAX_BURST: Duration = Duration::from_secs(2);

// Memory bounds the pin does not have: a server decides how much it publishes.
const MAX_ROWS: usize = 1_000;
const MAX_HASHES: usize = 4_096;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_PENDING_BYTES: usize = 8 * 1024 * 1024;

const MAX_TEXT_UNITS: usize = 4_000;
const MAX_TAKE_BYTES: usize = 16 * 1024;
const MAX_FIELD_UNITS: usize = 1_000;
const MAX_FIELD_INPUT: usize = 8 * 1024;
const MAX_SUMMARY_NAME_UNITS: usize = 80;
const MAX_LINE_BACKTRACK: usize = 120;
const FIELD_MARKER: &str = "...[truncated]";
const TEXT_MARKER: &str = "\n...[truncated]";
const SEVERITIES: [&str; 4] = ["Error", "Warning", "Info", "Hint"];

/// Server name and case-folded file: Windows paths differing only in case are one file.
type Key = (String, String);

/// Pending diagnostics by server and file, with what the conversation has already seen.
#[derive(Default)]
pub(super) struct Diagnostics {
    pending: HashMap<Key, Pending>,
    delivered: HashMap<Key, Delivered>,
    recent: HashMap<String, Instant>,
    windows: HashMap<String, Window>,
    sequence: u64,
}

struct Pending {
    name: String,
    /// Unique rows, most severe first.
    rows: Vec<Row>,
    /// Identities of unique rows whose text exceeded the memory bounds.
    overflow: Vec<u64>,
    duplicates: usize,
    bytes: usize,
    first: Instant,
    last: Instant,
    /// Arrival order, kept when a newer snapshot replaces this one.
    sequence: u64,
}

impl Pending {
    fn due(&self) -> Instant {
        (self.last + DEBOUNCE).min(self.first + MAX_BURST)
    }

    fn hashes(&self) -> impl Iterator<Item = u64> + '_ {
        self.rows
            .iter()
            .map(|row| row.hash)
            .chain(self.overflow.iter().copied())
    }
}

/// One diagnostic; its texts are sanitized and clipped but not escaped.
struct Row {
    hash: u64,
    severity: usize,
    line: u64,
    character: u64,
    message: String,
    source: String,
    code: String,
}

#[derive(Default)]
struct Delivered {
    used: u64,
    hashes: HashSet<u64>,
}

/// Count over the rolling minute, in one-second buckets so its size is fixed.
#[derive(Default)]
struct Rolling(VecDeque<(Instant, Instant, usize)>);

impl Rolling {
    fn add(&mut self, now: Instant, count: usize) {
        if count == 0 {
            return;
        }
        self.prune(now);
        match self.0.back_mut() {
            Some((start, last, total)) if now.saturating_duration_since(*start) < STORM_BUCKET => {
                *last = now;
                *total += count;
            }
            _ => self.0.push_back((now, now, count)),
        }
    }

    fn prune(&mut self, now: Instant) {
        self.0
            .retain(|(_, last, _)| now.saturating_duration_since(*last) <= STORM_WINDOW);
    }

    fn total(&self, now: Instant) -> usize {
        let live = self
            .0
            .iter()
            .filter(|(_, last, _)| now.saturating_duration_since(*last) <= STORM_WINDOW);
        live.map(|(_, _, count)| count).sum()
    }
}

/// One server's rolling statistics.
#[derive(Default)]
struct Window {
    files: HashMap<String, (String, Rolling)>,
    /// Raw rows of files beyond MAX_FILES.
    other: Rolling,
    duplicates: Rolling,
    dropped: Rolling,
    delivered: Rolling,
}

impl Window {
    fn received(&mut self, file: &str, key: &str, count: usize, now: Instant) {
        if !self.files.contains_key(key) && self.files.len() >= MAX_FILES {
            self.prune(now);
            if self.files.len() >= MAX_FILES {
                self.other.add(now, count);
                return;
            }
        }
        let entry = self.files.entry(key.to_owned()).or_default();
        entry.0 = file.to_owned();
        entry.1.add(now, count);
    }

    fn prune(&mut self, now: Instant) {
        self.files.retain(|_, (_, count)| {
            count.prune(now);
            !count.0.is_empty()
        });
        for count in [
            &mut self.other,
            &mut self.duplicates,
            &mut self.dropped,
            &mut self.delivered,
        ] {
            count.prune(now);
        }
    }

    fn is_empty(&self) -> bool {
        self.files.is_empty()
            && [&self.other, &self.duplicates, &self.dropped, &self.delivered]
                .iter()
                .all(|count| count.0.is_empty())
    }

    /// Raw count and noisiest files above the threshold, over still allowed files only.
    fn storm(&self, now: Instant, allowed: &mut impl FnMut(&str) -> bool) -> Option<Storm> {
        let mut raw = self.other.total(now);
        let mut files: Vec<(&str, usize)> = self
            .files
            .values()
            .map(|(name, count)| (name.as_str(), count.total(now)))
            .collect();
        if raw + files.iter().map(|(_, count)| count).sum::<usize>() <= STORM_THRESHOLD {
            return None;
        }
        files.retain(|(name, count)| *count > 0 && allowed(name));
        raw += files.iter().map(|(_, count)| count).sum::<usize>();
        if raw <= STORM_THRESHOLD {
            return None;
        }
        files.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| basename(a.0).cmp(basename(b.0)))
                .then_with(|| a.0.cmp(b.0))
        });
        let top: Vec<String> = files
            .iter()
            .take(STORM_TOP_FILES)
            .map(|(name, count)| format!("{}:{count}", field(basename(name), MAX_SUMMARY_NAME_UNITS)))
            .collect();
        Some(Storm {
            raw,
            top: if top.is_empty() { "none".into() } else { top.join(", ") },
        })
    }
}

struct Storm {
    raw: usize,
    top: String,
}

struct FileRows<'a> {
    name: &'a str,
    rows: Vec<&'a Row>,
}

struct Plan<'a> {
    server: &'a str,
    files: Vec<FileRows<'a>>,
    unique: usize,
    duplicates: usize,
    storm: Option<Storm>,
}

impl Diagnostics {
    /// Files whose visibility decides what may be shown: pending ones, and those already
    /// consumed that still count towards a storm in the rolling minute.
    pub(super) fn candidates(&self) -> Vec<String> {
        self.candidates_at(Instant::now())
    }

    fn candidates_at(&self, now: Instant) -> Vec<String> {
        let counted = self.windows.values().flat_map(|window| window.files.values());
        let counted = counted.filter(|(_, count)| count.total(now) > 0).map(|(name, _)| name);
        let mut seen = HashSet::new();
        self.pending
            .values()
            .map(|pending| &pending.name)
            .chain(counted)
            .filter(|name| seen.insert(name.to_lowercase()))
            .cloned()
            .collect()
    }

    pub(super) fn invalidate_file(&mut self, file: &str) {
        let key = file.to_lowercase();
        self.pending.retain(|(_, f), _| f != &key);
        self.activity(file, true);
    }
    /// Record a file being opened, changed or saved. An edit lets its diagnostics show again.
    pub(super) fn activity(&mut self, file: &str, edited: bool) {
        self.activity_at(file, edited, Instant::now());
    }

    fn activity_at(&mut self, file: &str, edited: bool, now: Instant) {
        let key = file.to_lowercase();
        if edited {
            self.pending.retain(|(_, pending), _| *pending != key);
            self.delivered.retain(|(_, delivered), _| *delivered != key);
        }
        self.recent.insert(key, now);
        if self.recent.len() > MAX_FILES {
            let oldest = self
                .recent
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(file, _)| file.clone());
            if let Some(file) = oldest {
                self.recent.remove(&file);
            }
        }
    }

    /// Replace a server's snapshot of one file; an empty one clears it. As at the pin, a
    /// publication with a malformed row is ignored whole and the previous snapshot stays.
    pub(super) fn publish(&mut self, server: &str, file: &str, rows: &Value) {
        self.publish_at(server, file, rows, Instant::now());
    }

    fn publish_at(&mut self, server: &str, file: &str, rows: &Value, now: Instant) {
        let Some(rows) = rows.as_array() else { return };
        let Some(mut raw) = rows.iter().map(RawRow::parse).collect::<Option<Vec<_>>>() else {
            return;
        };
        let key = (server.to_owned(), file.to_lowercase());
        if raw.is_empty() {
            self.pending.remove(&key);
            self.delivered.remove(&key);
            return;
        }
        self.windows
            .entry(server.to_owned())
            .or_default()
            .received(file, &key.1, raw.len(), now);

        raw.sort_by_key(|row| row.severity);
        self.sequence += 1;
        let (first, sequence) = self
            .pending
            .get(&key)
            .map_or((now, self.sequence), |previous| (previous.first, previous.sequence));
        let mut pending = Pending {
            name: file.to_owned(),
            rows: Vec::new(),
            overflow: Vec::new(),
            duplicates: 0,
            bytes: 0,
            first,
            last: now,
            sequence,
        };
        let mut seen = HashSet::new();
        for row in &raw {
            let hash = row.hash();
            if !seen.insert(hash) {
                pending.duplicates += 1;
            } else if pending.rows.len() < MAX_ROWS && pending.bytes < MAX_FILE_BYTES {
                let row = row.keep(hash);
                pending.bytes += size_of::<Row>() + row.message.len() + row.source.len() + row.code.len();
                pending.rows.push(row);
            } else if pending.rows.len() + pending.overflow.len() < MAX_HASHES {
                pending.overflow.push(hash);
            }
        }
        self.pending.insert(key, pending);
        self.bound_pending(now);
    }

    /// Drop the stalest snapshots over the bounds, files with recorded activity last. Their
    /// rows count as delivered, so an unchanged storm cannot bring them back later.
    fn bound_pending(&mut self, now: Instant) {
        let mut bytes: usize = self.pending.values().map(|pending| pending.bytes).sum();
        while self.pending.len() > MAX_FILES || bytes > MAX_PENDING_BYTES {
            let victim = self
                .pending
                .iter()
                .min_by_key(|((_, file), pending)| (self.recent.get(file), pending.last));
            let Some(key) = victim.map(|(key, _)| key.clone()) else {
                return;
            };
            let Some(pending) = self.pending.remove(&key) else {
                return;
            };
            bytes -= pending.bytes;
            let dropped = pending.rows.len() + pending.overflow.len();
            self.windows.entry(key.0.clone()).or_default().dropped.add(now, dropped);
            self.track(key, pending.hashes());
        }
    }

    fn track(&mut self, key: Key, hashes: impl Iterator<Item = u64>) {
        self.sequence += 1;
        let hashes: HashSet<u64> = hashes.collect();
        let entry = self.delivered.entry(key).or_default();
        entry.used = self.sequence;
        if entry.hashes.len() + hashes.len() > MAX_HASHES {
            entry.hashes.clear();
        }
        entry.hashes.extend(hashes);
        if self.delivered.len() > MAX_FILES {
            let oldest = self
                .delivered
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone());
            if let Some(key) = oldest {
                self.delivered.remove(&key);
            }
        }
    }

    /// Forget what a stopped server still had pending. What it already delivered stays known,
    /// as at the pin, so a restarted server does not repeat unchanged diagnostics.
    pub(super) fn clear_server(&mut self, server: &str) {
        self.pending.retain(|(pending, _), _| pending != server);
    }

    /// Time until the next pending snapshot is stable; None when nothing is pending.
    pub(super) fn delay(&self) -> Option<Duration> {
        self.delay_at(Instant::now())
    }

    fn delay_at(&self, now: Instant) -> Option<Duration> {
        self.pending
            .values()
            .map(|pending| pending.due().saturating_duration_since(now))
            .min()
    }

    /// Consume the stable snapshots: one escaped text per server with something new to show.
    /// Snapshots of files no longer allowed are dropped without counting as delivered.
    /// `candidates` are the files the caller checked: any other file arrived during that
    /// check, so it stays pending and out of the storm count until a later call covers it.
    pub(super) fn take_checked(&mut self, candidates: &[String], allowed: impl FnMut(&str) -> bool) -> Vec<String> {
        self.take_checked_at(Instant::now(), candidates, allowed)
    }

    /// Consume with every current file checked.
    #[cfg(test)]
    fn take_at(&mut self, now: Instant, allowed: impl FnMut(&str) -> bool) -> Vec<String> {
        let candidates = self.candidates_at(now);
        self.take_checked_at(now, &candidates, allowed)
    }

    fn take_checked_at(
        &mut self,
        now: Instant,
        candidates: &[String],
        mut allowed: impl FnMut(&str) -> bool,
    ) -> Vec<String> {
        let checked: HashSet<String> = candidates.iter().map(|file| file.to_lowercase()).collect();
        let mut allowed = |file: &str| checked.contains(&file.to_lowercase()) && allowed(file);
        self.windows.retain(|_, window| {
            window.prune(now);
            !window.is_empty()
        });
        let due = self
            .pending
            .iter()
            .filter(|((_, file), pending)| pending.due() <= now && checked.contains(file));
        let mut keys: Vec<(u64, Key)> = due.map(|(key, pending)| (pending.sequence, key.clone())).collect();
        keys.sort();
        let mut batch: Vec<(Key, Pending)> = Vec::new();
        for (_, key) in keys {
            if let Some(pending) = self.pending.remove(&key) {
                if allowed(&pending.name) {
                    batch.push((key, pending));
                }
            }
        }

        let mut plans = self.plan(&batch, now, &mut allowed);
        // Reserve the summaries first: one server's rows must not hide another's storm.
        let storms = plans.iter().filter(|plan| plan.storm.is_some()).count();
        let mut summaries = storms.min(MAX_TOTAL);
        let mut capacity = MAX_TOTAL - summaries;
        let mut sets = Vec::new();
        for plan in &mut plans {
            let files = limit(std::mem::take(&mut plan.files), &mut capacity);
            let delivered: usize = files.iter().map(|file| file.rows.len()).sum();
            let window = self.windows.entry(plan.server.to_owned()).or_default();
            window.duplicates.add(now, plan.duplicates);
            window.dropped.add(now, plan.unique - delivered);
            window.delivered.add(now, delivered);
            let summary = plan.storm.take().filter(|_| summaries > 0).map(|storm| {
                summaries -= 1;
                storm_lines(plan.server, &storm, window, now)
            });
            if summary.is_some() || delivered > 0 {
                sets.push((summary, files));
            }
        }

        let mut bytes = MAX_TAKE_BYTES;
        let mut texts = Vec::with_capacity(sets.len());
        for (index, (summary, files)) in sets.iter().enumerate() {
            let text = render_set(summary.as_deref(), files, bytes / (sets.len() - index));
            bytes -= text.len();
            texts.push(text);
        }
        // The caps drop rows for good: remember the whole batch, not only what was shown.
        for (key, pending) in &batch {
            self.track(key.clone(), pending.hashes());
        }
        texts
    }

    fn plan<'a>(
        &self,
        batch: &'a [(Key, Pending)],
        now: Instant,
        allowed: &mut impl FnMut(&str) -> bool,
    ) -> Vec<Plan<'a>> {
        let mut plans: Vec<Plan<'a>> = Vec::new();
        for (key, pending) in batch {
            let index = plans.iter().position(|plan| plan.server == key.0).unwrap_or_else(|| {
                let storm = self.windows.get(&key.0).and_then(|window| window.storm(now, allowed));
                plans.push(Plan {
                    server: &key.0,
                    files: Vec::new(),
                    unique: 0,
                    duplicates: 0,
                    storm,
                });
                plans.len() - 1
            });
            let known = self.delivered.get(key);
            let fresh = |hash: u64| !known.is_some_and(|known| known.hashes.contains(&hash));
            let unique = pending.hashes().filter(|hash| fresh(*hash)).count();
            let plan = &mut plans[index];
            plan.unique += unique;
            plan.duplicates += pending.duplicates + pending.hashes().count() - unique;
            let rows: Vec<&Row> = pending.rows.iter().filter(|row| fresh(row.hash)).collect();
            if !rows.is_empty() {
                plan.files.push(FileRows {
                    name: &pending.name,
                    rows,
                });
            }
        }
        for plan in &mut plans {
            self.prioritize(&mut plan.files, now);
        }
        plans
    }

    /// Files active in the last five minutes first, latest first; the rest keep arrival order.
    fn prioritize(&self, files: &mut [FileRows<'_>], now: Instant) {
        files.sort_by_cached_key(|file| {
            let active = self.recent.get(&file.name.to_lowercase()).copied();
            Reverse(active.filter(|at| now.saturating_duration_since(*at) <= RECENT_WINDOW))
        });
    }

    /// The `/diagnostics` text: everything pending, without waiting for or consuming it.
    pub(super) fn snapshot(&self, allowed: impl FnMut(&str) -> bool) -> String {
        self.snapshot_at(Instant::now(), allowed)
    }

    fn snapshot_at(&self, now: Instant, mut allowed: impl FnMut(&str) -> bool) -> String {
        let mut pending: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, pending)| allowed(&pending.name))
            .collect();
        pending.sort_by_key(|(_, pending)| pending.sequence);
        let mut servers: Vec<(&str, Vec<FileRows<'_>>)> = Vec::new();
        for ((server, _), pending) in pending {
            let file = FileRows {
                name: &pending.name,
                rows: pending.rows.iter().collect(),
            };
            match servers.iter_mut().find(|(name, _)| name == server) {
                Some((_, files)) => files.push(file),
                None => servers.push((server.as_str(), vec![file])),
            }
        }

        let mut capacity = MAX_TOTAL;
        type FileSnapshot<'a> = (&'a str, Vec<(&'a Row, &'a str)>);
        let mut merged: BTreeMap<String, FileSnapshot<'_>> = BTreeMap::new();
        for (server, mut files) in servers {
            self.prioritize(&mut files, now);
            for file in limit(files, &mut capacity) {
                let entry = merged
                    .entry(file.name.to_lowercase())
                    .or_insert((file.name, Vec::new()));
                entry.1.extend(file.rows.into_iter().map(|row| (row, server)));
            }
        }
        if merged.is_empty() {
            return "No LSP diagnostics available.".into();
        }

        let mut text = String::from("LSP diagnostics");
        for (name, mut rows) in merged.into_values() {
            text += &format!("\n\n{}", display(name));
            rows.sort_by(|(a, a_server), (b, b_server)| {
                (a.severity, a.line, a.character, &a.message, a_server).cmp(&(
                    b.severity,
                    b.line,
                    b.character,
                    &b.message,
                    b_server,
                ))
            });
            let mut severity = None;
            for (row, server) in rows {
                if severity != Some(row.severity) {
                    severity = Some(row.severity);
                    text += &format!("\n  {}", SEVERITIES[row.severity]);
                }
                let server = display(server);
                let source = escape(&row.source);
                let origin = match (source.is_empty(), server.is_empty() || server == source) {
                    (false, false) => format!(" ({source}; server: {server})"),
                    (false, true) => format!(" ({source})"),
                    (true, false) => format!(" (server: {server})"),
                    (true, true) => String::new(),
                };
                text += &format!(
                    "\n    - Line {}:{} {}{origin}",
                    row.line + 1,
                    row.character + 1,
                    message(row)
                );
            }
        }
        clip_text(text, usize::MAX)
    }
}

struct RawRow<'a> {
    message: &'a str,
    severity: usize,
    range: [u64; 4],
    source: &'a str,
    code: String,
}

impl<'a> RawRow<'a> {
    fn parse(row: &'a Value) -> Option<Self> {
        let message = &row["message"];
        let position = |end: &str, axis: &str| {
            // LSP positions are 32-bit; the bound also keeps the one-based display safe.
            row["range"][end][axis]
                .as_u64()
                .filter(|value| *value <= u64::from(u32::MAX))
        };
        Some(Self {
            message: message.as_str().or_else(|| message["value"].as_str())?,
            severity: match row["severity"].as_u64() {
                Some(severity @ 2..=4) => severity as usize - 1,
                _ => 0,
            },
            range: [
                position("start", "line")?,
                position("start", "character")?,
                position("end", "line")?,
                position("end", "character")?,
            ],
            source: row["source"].as_str().unwrap_or_default(),
            code: match &row["code"] {
                Value::Null => String::new(),
                Value::String(code) => code.clone(),
                code => code.to_string(),
            },
        })
    }

    /// Identity over the full, unclipped content.
    fn hash(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        (self.message, self.severity, self.range, self.source, &self.code).hash(&mut hasher);
        hasher.finish()
    }

    fn keep(&self, hash: u64) -> Row {
        Row {
            hash,
            severity: self.severity,
            line: self.range[0],
            character: self.range[1],
            message: field(self.message, MAX_FIELD_UNITS),
            source: field(self.source, MAX_FIELD_UNITS),
            code: field(&self.code, MAX_FIELD_UNITS),
        }
    }
}

/// Apply the per-file cap and what is left of the total; rows are already severity first.
fn limit<'a>(files: Vec<FileRows<'a>>, capacity: &mut usize) -> Vec<FileRows<'a>> {
    let mut kept = Vec::new();
    for mut file in files {
        file.rows.truncate(MAX_PER_FILE.min(*capacity));
        *capacity -= file.rows.len();
        if !file.rows.is_empty() {
            kept.push(file);
        }
    }
    kept
}

fn storm_lines(server: &str, storm: &Storm, window: &Window, now: Instant) -> String {
    let server = field(server, MAX_SUMMARY_NAME_UNITS);
    escape(&format!(
        "lsp://diagnostic-storm/{server} (lsp):\n  Info [Line 1:1] LSP diagnostic storm: server={server} raw={} \
         duplicates={} dropped={} delivered={} topFiles=[{}] [diagnostic-storm] (reframe-lsp)",
        storm.raw,
        window.duplicates.total(now),
        window.dropped.total(now),
        window.delivered.total(now),
        storm.top
    ))
}

fn render_set(summary: Option<&str>, files: &[FileRows<'_>], max_bytes: usize) -> String {
    let extra = usize::from(summary.is_some());
    let issues = extra + files.iter().map(|file| file.rows.len()).sum::<usize>();
    let count = extra + files.len();
    let mut text = format!(
        "Found {issues} new diagnostic {} in {count} {}",
        if issues == 1 { "issue" } else { "issues" },
        if count == 1 { "file" } else { "files" }
    );
    if let Some(summary) = summary {
        text.push('\n');
        text += summary;
    }
    for file in files {
        text += &format!("\n{} (file://):", display(file.name));
        for row in &file.rows {
            let source = if row.source.is_empty() {
                String::new()
            } else {
                format!(" ({})", escape(&row.source))
            };
            text += &format!(
                "\n  {} [Line {}:{}] {}{source}",
                SEVERITIES[row.severity],
                row.line + 1,
                row.character + 1,
                message(row)
            );
        }
    }
    clip_text(text, max_bytes)
}

fn message(row: &Row) -> String {
    let code = if row.code.is_empty() {
        String::new()
    } else {
        format!(" [{}]", escape(&row.code))
    };
    escape(&row.message) + &code
}

fn basename(file: &str) -> &str {
    file.rsplit('/').next().unwrap_or(file)
}

fn display(value: &str) -> String {
    escape(&field(value, MAX_FIELD_UNITS))
}

fn escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Untrusted text as one line without terminal sequences or controls, clipped.
fn field(value: &str, max_units: usize) -> String {
    // The sequences Node's stripVTControlCharacters removes.
    static TERMINAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"[\x1b\x{9b}][\[\]()#;?]*(?:",
            r"(?:(?:(?:;[-a-zA-Z0-9/#&.:=?%@~_]+)*|[a-zA-Z0-9]+(?:;[-a-zA-Z0-9/#&.:=?%@~_]*)*)?",
            r"(?:\x07|\x1b\\|\x{9c}))",
            r"|(?:(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-PR-TZcf-nq-uy=><~]))"
        ))
        .expect("terminal sequence pattern")
    });
    static BREAKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*[\r\n]+\s*").expect("line break pattern"));

    let input = &value[..value.floor_char_boundary(MAX_FIELD_INPUT)];
    let plain = TERMINAL.replace_all(input, "");
    let line = BREAKS.replace_all(&plain, " ");
    let mut text: String = line.chars().filter(|c| *c == '\t' || !c.is_control()).collect();
    let end = prefix(&text, max_units, usize::MAX);
    if end < text.len() || input.len() < value.len() {
        text.truncate(end);
        text += FIELD_MARKER;
    }
    text
}

/// Length in bytes of the longest prefix within both limits.
fn prefix(text: &str, max_units: usize, max_bytes: usize) -> usize {
    let mut units = 0;
    for (index, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max_units || index + c.len_utf8() > max_bytes {
            return index;
        }
    }
    text.len()
}

/// Clip escaped text, preferring a nearby line end and never splitting an entity.
fn clip_text(mut text: String, max_bytes: usize) -> String {
    if prefix(&text, MAX_TEXT_UNITS, max_bytes) == text.len() {
        return text;
    }
    let mut end = prefix(
        &text,
        MAX_TEXT_UNITS - TEXT_MARKER.len(),
        max_bytes.saturating_sub(TEXT_MARKER.len()),
    );
    let line = if text[end..].starts_with('\n') {
        Some(end)
    } else {
        text[..end].rfind('\n')
    };
    match line {
        Some(line) if line > 0 && text[line..end].encode_utf16().count() <= MAX_LINE_BACKTRACK => end = line,
        _ => {
            // Every ampersand starts an entity here, as all untrusted text is escaped.
            if let Some(entity) = text[..end].rfind('&').filter(|at| !text[*at..end].contains(';')) {
                end = entity;
            }
        }
    }
    text.truncate(end);
    text + TEXT_MARKER
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(message: &str, severity: u64) -> Value {
        json!({
            "message": message, "severity": severity, "source": "ts", "code": 7,
            "range": { "start": { "line": 2, "character": 4 }, "end": { "line": 2, "character": 9 } }
        })
    }

    fn rows(prefix: &str, count: usize) -> Value {
        (0..count).map(|index| row(&format!("{prefix} {index}"), 1)).collect()
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn coalesces_bursts_and_repeats_only_after_an_edit_or_clear() {
        let start = Instant::now();
        let mut registry = Diagnostics::default();
        assert_eq!(registry.delay_at(start), None);
        registry.publish_at("a", "src/Main.ts", &json!([row("old", 1)]), start);
        registry.publish_at("a", "src/main.ts", &json!([row("new", 2)]), start + ms(200));
        assert_eq!(registry.delay_at(start + ms(300)), Some(ms(150)));
        assert!(registry.take_at(start + ms(449), |_| true).is_empty());
        let shown = "Found 1 new diagnostic issue in 1 file\nsrc/main.ts (file://):\n  Warning [Line 3:5] new [7] (ts)";
        assert_eq!(registry.take_at(start + ms(450), |_| true), [shown]);

        // Unchanged: consumed without showing, also after the server restarted.
        registry.clear_server("a");
        registry.publish_at("a", "src/main.ts", &json!([row("new", 2)]), start + ms(500));
        assert!(registry.take_at(start + ms(900), |_| true).is_empty());
        assert_eq!(registry.delay_at(start + ms(900)), None);
        // A malformed publication changes nothing; an empty one or an edit resets the file.
        registry.publish_at("a", "src/main.ts", &json!([{ "message": "no range" }]), start + ms(900));
        assert_eq!(registry.delay_at(start + ms(900)), None);
        for reset in 0..2 {
            let at = start + ms(1_000 + reset * 1_000);
            if reset == 0 {
                registry.publish_at("a", "src/main.ts", &json!([]), at);
            } else {
                registry.activity_at("SRC/main.ts", true, at);
            }
            registry.publish_at("a", "src/main.ts", &json!([row("new", 2)]), at);
            assert_eq!(registry.take_at(at + ms(250), |_| true), [shown]);
        }

        // A burst that never goes quiet is delivered two seconds after it began.
        let burst = start + ms(10_000);
        for step in 0..=10 {
            registry.publish_at("a", "b.ts", &rows(&format!("step {step}"), 1), burst + ms(step * 200));
        }
        assert_eq!(registry.delay_at(burst + ms(1_999)), Some(ms(1)));
        assert_eq!(registry.take_at(burst + ms(2_000), |_| true).len(), 1);
    }

    #[test]
    fn caps_summarizes_storms_without_text_and_never_trickles() {
        let start = Instant::now();
        let mut registry = Diagnostics::default();
        let mut noisy = rows("secret", 199);
        noisy.as_array_mut().unwrap().insert(0, row("hint", 4));
        registry.publish_at("a", "src/noisy.ts", &noisy, start);
        let sets = registry.take_at(start + ms(250), |_| true);
        assert!(
            sets[0].starts_with("Found 10 new diagnostic issues in 1 file\nsrc/noisy.ts"),
            "{}",
            sets[0]
        );
        assert!(!sets[0].contains("hint") && !sets[0].contains("diagnostic-storm"));

        // The 201st row in the minute makes a storm; the capped rows stay dropped.
        registry.publish_at("a", "src/b.ts", &rows("one", 1), start + ms(300));
        registry.publish_at("a", "src/noisy.ts", &noisy, start + ms(300));
        let sets = registry.take_at(start + ms(600), |_| true);
        assert!(sets[0].starts_with("Found 2 new diagnostic issues in 2 files\nlsp://diagnostic-storm/a (lsp):"));
        assert!(sets[0].contains("raw=401 duplicates=200 dropped=190 delivered=11 topFiles=[noisy.ts:400, b.ts:1]"));
        assert!(!sets[0].contains("secret"));

        // Paths denied at delivery leave neither rows nor a summary, and are not remembered.
        registry.publish_at("a", "src/noisy.ts", &noisy, start + ms(700));
        registry.publish_at("a", "src/c.ts", &rows("later", 1), start + ms(700));
        assert!(registry.take_at(start + ms(1_000), |_| false).is_empty());
        registry.publish_at("a", "src/c.ts", &rows("later", 1), start + ms(1_100));
        let sets = registry.take_at(start + ms(1_400), |file| file == "src/c.ts");
        assert!(
            sets[0].starts_with("Found 1 new diagnostic issue in 1 file\nsrc/c.ts"),
            "{}",
            sets[0]
        );

        // Recent activity wins the global cap, and every storming server keeps its summary.
        let later = start + ms(120_000);
        for index in 0..40 {
            registry.publish_at("a", &format!("f{index}.ts"), &rows("cap", 10), later);
        }
        registry.publish_at("b", "z.ts", &rows("b", 201), later);
        registry.activity_at("F39.ts", false, later);
        let sets = registry.take_at(later + ms(250), |_| true);
        assert_eq!(sets.len(), 2);
        assert!(
            sets[0].starts_with("Found 29 new diagnostic issues in 4 files"),
            "{}",
            sets[0]
        );
        assert!(sets[0].find("\nf39.ts").unwrap() < sets[0].find("\nf0.ts").unwrap());
        assert!(sets[1].starts_with("Found 1 new diagnostic issue in 1 file\nlsp://diagnostic-storm/b"));
    }

    #[test]
    fn counts_consumed_files_and_keeps_files_that_arrive_during_the_check() {
        let start = Instant::now();
        let mut registry = Diagnostics::default();
        registry.publish_at("a", "src/A.ts", &rows("a", 150), start);
        let checked = registry.candidates_at(start + ms(250));
        assert_eq!(registry.take_checked_at(start + ms(250), &checked, |_| true).len(), 1);

        // Drained A still belongs to the minute, so B makes a storm; C arrives after capture.
        registry.publish_at("a", "src/b.ts", &rows("b", 60), start + ms(1_000));
        let mut checked = registry.candidates_at(start + ms(1_250));
        checked.sort();
        assert_eq!(checked, ["src/A.ts", "src/b.ts"]);
        registry.publish_at("a", "src/c.ts", &rows("c", 1), start + ms(1_300));
        let sets = registry.take_checked_at(start + ms(1_600), &checked, |_| true);
        assert_eq!(sets.len(), 1);
        assert!(sets[0].contains("raw=210 "), "{}", sets[0]);
        assert!(sets[0].contains("topFiles=[A.ts:150, b.ts:60]"), "{}", sets[0]);
        assert!(!sets[0].contains("c.ts"), "{}", sets[0]);

        // The next check covers C: it is delivered then and joins the count.
        assert_eq!(registry.delay_at(start + ms(1_600)), Some(Duration::ZERO));
        let checked = registry.candidates_at(start + ms(1_600));
        let sets = registry.take_checked_at(start + ms(1_600), &checked, |_| true);
        assert!(sets[0].contains("raw=211 "), "{}", sets[0]);
        assert!(sets[0].contains("\nsrc/c.ts (file://):"), "{}", sets[0]);

        // Files whose minute has passed no longer need a check.
        assert!(registry.candidates_at(start + ms(62_000)).is_empty());
    }

    #[test]
    fn snapshot_keeps_pending_and_all_text_is_sanitized_and_bounded() {
        let start = Instant::now();
        let mut registry = Diagnostics::default();
        assert_eq!(registry.snapshot_at(start, |_| true), "No LSP diagnostics available.");
        let text = "\u{1b}[31m<b>\u{1b}[0m &\r\n  next\u{7}";
        registry.publish_at("srv", "b.ts", &json!([row("warn", 2), row(text, 1)]), start);
        registry.publish_at("ts", "A.ts", &json!([row("first", 9)]), start);
        registry.publish_at("ts", "denied.ts", &json!([row("hidden", 1)]), start);
        let expected = "LSP diagnostics\n\nA.ts\n  Error\n    - Line 3:5 first [7] (ts)\n\nb.ts\n  Error\n    \
                        - Line 3:5 &lt;b&gt; &amp; next [7] (ts; server: srv)\n  Warning\n    \
                        - Line 3:5 warn [7] (ts; server: srv)";
        for _ in 0..2 {
            assert_eq!(registry.snapshot_at(start, |file| file != "denied.ts"), expected);
        }
        assert_eq!(registry.take_at(start + ms(250), |file| file != "denied.ts").len(), 2);
        assert_eq!(registry.snapshot_at(start, |_| true), "No LSP diagnostics available.");

        for server in 0..6 {
            let long: Value = (0..5)
                .map(|index| row(&format!("{index}{}", "界&".repeat(9_000)), 1))
                .collect();
            registry.publish_at(&format!("s{server}"), "long.ts", &long, start);
        }
        let snapshot = registry.snapshot_at(start, |_| true);
        let sets = registry.take_at(start + ms(250), |_| true);
        assert_eq!(sets.len(), 6);
        assert!(sets.iter().map(String::len).sum::<usize>() <= MAX_TAKE_BYTES);
        for text in sets.iter().chain([&snapshot]) {
            assert!(text.encode_utf16().count() <= MAX_TEXT_UNITS && text.ends_with(TEXT_MARKER));
            let body = text.strip_suffix(TEXT_MARKER).unwrap();
            assert_eq!(body.matches('&').count(), body.matches("&amp;").count());
        }
    }
}
