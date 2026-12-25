//! GrepTool result mapping and page semantics: Twigpine/OpenClaude 2fb88b8, plus #2760.
use super::*;
use regex::RegexBuilder;

// Like rg -U -c, count matches rather than lines only if the pattern can consume LF.
fn can_span(pattern: &str) -> Result<bool, String> {
    use regex_syntax::hir::{Class, Hir, HirKind};
    fn contains_lf(hir: &Hir) -> bool {
        match hir.kind() {
            HirKind::Literal(lit) => lit.0.contains(&b'\n'),
            HirKind::Class(Class::Unicode(c)) => c.iter().any(|r| (r.start()..=r.end()).contains(&'\n')),
            HirKind::Class(Class::Bytes(c)) => c.iter().any(|r| (r.start()..=r.end()).contains(&b'\n')),
            kind => kind.subs().iter().any(contains_lf),
        }
    }
    let hir = regex_syntax::ParserBuilder::new()
        .multi_line(true)
        .dot_matches_new_line(true)
        .crlf(true)
        .build()
        .parse(pattern)
        .map_err(|e| e.to_string())?;
    Ok(contains_lf(&hir))
}

struct Page {
    limit: usize,
    offset: usize,
    skipped: usize,
    rows: usize,
    total: usize,
    more: bool,
    previous_group: bool,
    partial: bool,
    text: String,
}
impl Page {
    fn new(input: &Value, partial: bool) -> Result<Self, String> {
        let limit = number(input, "head_limit", 250)?;
        Ok(Self {
            limit: if limit == 0 { usize::MAX } else { limit },
            offset: number(input, "offset", 0)?,
            skipped: 0,
            rows: 0,
            total: 0,
            more: false,
            previous_group: false,
            partial,
            text: String::new(),
        })
    }
    fn emit(&mut self, row: &str, count: usize) -> bool {
        if self.skipped < self.offset {
            self.skipped += 1;
            return true;
        }
        if self.rows == self.limit {
            self.more = true;
            return false;
        }
        // Reserve room for the largest summary, pagination and scan warning. Never count a rejected row.
        if self.rows == MAX_ROWS || self.text.len() + row.len() + 1 > MAX_OUTPUT - 256 {
            self.partial = true;
            return false;
        }
        if self.rows != 0 {
            self.text.push('\n');
        }
        self.text.push_str(row);
        self.rows += 1;
        self.total += count;
        true
    }
    fn content(
        &mut self,
        content: &str,
        hits: &[bool],
        label: std::path::Display<'_>,
        (before, after): (usize, usize),
        numbered: bool,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let mut matches = hits
            .iter()
            .enumerate()
            .filter_map(|(i, hit)| hit.then_some(i))
            .peekable();
        let mut until = 0;
        let mut separated = true;
        for (i, line) in content.lines().enumerate() {
            active(cancel)?;
            if hits[i] {
                matches.next();
                until = (i + 1).saturating_add(after);
            } else if i >= until && matches.peek().is_none_or(|next| *next > i.saturating_add(before)) {
                separated = true;
                continue;
            }
            if separated && self.previous_group && (before != 0 || after != 0) && !self.emit("--", 0) {
                return Ok(false);
            }
            separated = false;
            self.previous_group = true;
            let sep = if hits[i] { ':' } else { '-' };
            let line = if line.len() <= 500 {
                line
            } else if hits[i] {
                "[Omitted long matching line]"
            } else {
                "[Omitted long context line]"
            };
            let row = if numbered {
                format!("{label}{sep}{}{sep}{line}", i + 1)
            } else {
                format!("{label}{sep}{line}")
            };
            if !self.emit(&row, 0) {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn finish(self, mode: &str) -> String {
        let mut info = Vec::new();
        if self.more {
            info.push(format!("limit: {}", self.limit));
        }
        if self.offset > 0 {
            info.push(format!("offset: {}", self.offset));
        }
        let info = info.join(", ");
        let files = if self.rows == 1 { "file" } else { "files" };
        let mut result = self.text;
        if mode == "files_with_matches" {
            if self.rows == 0 {
                result = if self.partial {
                    "No files returned"
                } else {
                    "No files found"
                }
                .into();
            } else {
                let page = if info.is_empty() {
                    String::new()
                } else {
                    format!(" {info}")
                };
                result = format!("Found {} {files}{page}\n{result}", self.rows);
            }
        } else {
            if self.rows == 0 {
                result = if self.partial {
                    "No matches returned"
                } else {
                    "No matches found"
                }
                .into();
            }
            if mode == "count" {
                let noun = if self.total == 1 { "occurrence" } else { "occurrences" };
                result.push_str(&format!(
                    "\n\nFound {} total {noun} across {} {files}.",
                    self.total, self.rows
                ));
                if !info.is_empty() {
                    result.push_str(&format!(" with pagination = {info}"));
                }
            } else if !info.is_empty() {
                result.push_str(&format!("\n\n[Showing results with pagination = {info}]"));
            }
        }
        if self.partial {
            result.push('\n');
            result.push_str(TRUNCATED);
        }
        result
    }
}

// GrepTool splits whitespace and non-braced comma lists into ordered -g overrides.
fn grep_filters(input: &Value) -> Result<Vec<(bool, GlobMatcher)>, String> {
    let mut filters = Vec::new();
    if input.get("glob").is_some() {
        let raw = text(input, "glob")?;
        if raw.len() > 1024 {
            return Err("Invalid glob length".into());
        }
        for group in raw.split_whitespace() {
            for pat in group
                .split(|c| c == ',' && !group.contains('{'))
                .filter(|s| !s.is_empty())
            {
                filters.push((!pat.starts_with('!'), glob(pat.strip_prefix('!').unwrap_or(pat))?));
            }
        }
    }
    Ok(filters)
}

fn type_filter(kind: &str) -> Result<globset::GlobSet, String> {
    let mut set = globset::GlobSetBuilder::new();
    let mut found = false;
    for &(names, patterns) in crate::default_types::DEFAULT_TYPES {
        if kind == "all" || names.contains(&kind) {
            found = true;
            for pattern in patterns {
                set.add(globset::Glob::new(pattern).map_err(|e| e.to_string())?);
            }
        }
    }
    if !found {
        return Err(format!("Unknown file type: {kind}"));
    }
    set.build().map_err(|e| e.to_string())
}

// Track lines, not copies of their text. A multi-line match marks every line it touches.
// A line anchor may end a real unterminated record. Spanning searches never
// get an extra zero-width result after the buffer, including on an empty file.
fn real_match(content: &str, m: &regex::Match<'_>, spanning: bool) -> bool {
    m.start() < content.len() || (!spanning && !content.is_empty() && !content.ends_with('\n'))
}

pub(super) fn matching_lines(
    content: &str,
    regex: &regex::Regex,
    multiline: bool,
    spanning: bool,
    cancel: &AtomicBool,
) -> Result<Vec<bool>, String> {
    let mut hits = Vec::new();
    let mut spans = regex
        .find_iter(content)
        .take_while(|m| real_match(content, m, spanning))
        .peekable();
    let mut end = 0;
    for line in content.split_inclusive('\n') {
        active(cancel)?;
        end += line.len();
        if !multiline {
            let line = line
                .strip_suffix('\n')
                .map_or(line, |s| s.strip_suffix('\r').unwrap_or(s));
            hits.push(regex.is_match(line));
            continue;
        }
        let mut hit = false;
        while let Some(m) = spans.peek() {
            if m.start() > end || (m.start() == end && line.ends_with('\n')) {
                break;
            }
            hit = true;
            if m.end() > end {
                break;
            }
            spans.next();
            active(cancel)?;
        }
        hits.push(hit);
    }
    Ok(hits)
}

fn count_matches(
    content: &str,
    regex: &regex::Regex,
    spans: bool,
    multiline: bool,
    cancel: &AtomicBool,
) -> Result<usize, String> {
    if spans {
        let mut n = 0;
        for hit in regex.find_iter(content) {
            active(cancel)?;
            if hit.start() == content.len() {
                break;
            }
            n += 1;
        }
        Ok(n)
    } else {
        Ok(matching_lines(content, regex, multiline, false, cancel)?
            .into_iter()
            .filter(|hit| *hit)
            .count())
    }
}

pub(super) fn run(
    workspace: &Workspace<'_>,
    base: PathBuf,
    mut scan: Scan,
    input: &Value,
    pattern: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    if pattern.len() > 4096 {
        return Err("Regex exceeds the pattern limit".into());
    }
    let filters = grep_filters(input)?;
    let default_include = !filters.iter().any(|(include, _)| *include);
    let types = input
        .get("type")
        .map(|_| type_filter(text(input, "type")?))
        .transpose()?;
    let multiline = flag(input, "multiline", false)?;
    let (before, after) = if let Some(key) = ["context", "-C"].into_iter().find(|k| input.get(*k).is_some()) {
        let both = number(input, key, 0)?;
        (both, both)
    } else {
        (number(input, "-B", 0)?, number(input, "-A", 0)?)
    };
    let regex = RegexBuilder::new(pattern)
        .multi_line(multiline)
        .dot_matches_new_line(multiline)
        .crlf(multiline)
        .case_insensitive(flag(input, "-i", false)?)
        .size_limit(1024 * 1024)
        .dfa_size_limit(1024 * 1024)
        .build()
        .map_err(|e| e.to_string())?;
    let mode = if input.get("output_mode").is_some() {
        text(input, "output_mode")?
    } else {
        "files_with_matches"
    };
    if !matches!(mode, "files_with_matches" | "content" | "count") {
        return Err("Invalid output_mode".into());
    }
    let numbered = flag(input, "-n", true)?;
    let mut page = Page::new(input, scan.partial)?;
    let count_spans = multiline && can_span(pattern)?;
    scan.files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut remaining = MAX_SCAN_BYTES;

    for (path, meta) in scan.files {
        active(cancel)?;
        let basename = Path::new(path.file_name().ok_or("Missing name")?);
        let relative = path
            .strip_prefix(&base)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(basename);
        if types.as_ref().is_some_and(|t| !t.is_match(basename))
            || !filters
                .iter()
                .rev()
                .find(|(_, m)| matches_glob(Some(m), relative))
                .map_or(default_include, |(include, _)| *include)
        {
            continue;
        }
        if remaining == 0 {
            page.partial = true;
            break;
        }
        if meta.len() > remaining.min(MAX_FILE) as u64 {
            page.partial = true;
            continue;
        }
        let Ok(path) = workspace.resolve(&path, false) else {
            page.partial = true;
            continue;
        };
        let Ok(data) = bytes(&path, remaining.min(MAX_FILE)) else {
            page.partial = true;
            continue;
        };
        remaining -= data.len();
        let Ok(content) = utf8(&data) else {
            continue;
        };
        let label = path.strip_prefix(&workspace.canonical).unwrap_or(&path).display();
        if mode == "files_with_matches" {
            let found = if multiline {
                regex
                    .find(content)
                    .is_some_and(|m| real_match(content, &m, count_spans))
            } else {
                content
                    .lines()
                    .any(|line| cancel.load(Ordering::Acquire) || regex.is_match(line))
            };
            active(cancel)?;
            if found && !page.emit(&label.to_string(), 0) {
                break;
            }
            continue;
        }
        if mode == "count" {
            let count = count_matches(content, &regex, count_spans, multiline, cancel)?;
            if count > 0 && !page.emit(&format!("{label}:{count}"), count) {
                break;
            }
            continue;
        }
        let hits = matching_lines(content, &regex, multiline, count_spans, cancel)?;
        if !page.content(content, &hits, label, (before, after), numbered, cancel)? {
            break;
        }
    }
    active(cancel)?;
    Ok(page.finish(mode))
}
