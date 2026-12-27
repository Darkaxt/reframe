//! Tracked file mutations across compaction and snipping, plus recognized
//! single-file shell edits, adapted from OpenClaude @ 2fb88b8
//! (src/tools/BashTool/sedEditParser.ts, src/tools/BashTool/BashTool.tsx,
//! src/utils/fileHistory.ts).
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const MAX_TRACKED: usize = 5000;
const MAX_PENDING: usize = 256;

#[derive(Default)]
pub(super) struct Mutations {
    pending: HashMap<String, String>,
    seen: HashSet<String>,
    files: Vec<String>,
}

impl Mutations {
    pub(super) fn clear_pending(&mut self) {
        self.pending.clear();
    }

    pub(super) fn tracked_files(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(String::as_str)
    }

    pub(super) fn observe(&mut self, message: &Value) {
        let Some(blocks) = message["content"].as_array() else {
            return;
        };
        match message["role"].as_str() {
            Some("assistant") => {
                for block in blocks {
                    if block["type"] != "tool_use" {
                        continue;
                    }
                    let Some(id) = block["id"].as_str().filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let Some(name) = block["name"].as_str() else {
                        continue;
                    };
                    if let Some(path) = mutation_target(name, &block["input"]) {
                        if self.pending.len() < MAX_PENDING {
                            self.pending.insert(id.to_owned(), path);
                        }
                    }
                }
            }
            Some("user") => {
                for block in blocks {
                    if block["type"] != "tool_result" {
                        continue;
                    }
                    let Some(id) = block["tool_use_id"].as_str() else {
                        continue;
                    };
                    let Some(path) = self.pending.remove(id) else {
                        continue;
                    };
                    if block["is_error"] != true {
                        self.record(path);
                    }
                }
            }
            _ => {}
        }
    }

    fn record(&mut self, path: String) {
        if self.files.len() >= MAX_TRACKED || path.is_empty() {
            return;
        }
        if self.seen.insert(path.clone()) {
            self.files.push(path);
        }
    }
}

fn mutation_target(name: &str, input: &Value) -> Option<String> {
    match crate::permissions::canonical_name(name) {
        "Write" | "Edit" | "NotebookEdit" => input["file_path"]
            .as_str()
            .or_else(|| input["notebook_path"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        "Bash" => shell_edit(input),
        _ => None,
    }
}

/// Extract the target file path from a recognized single-file `sed -i` edit
/// command in a shell tool input.
pub(crate) fn shell_edit(input: &Value) -> Option<String> {
    let command = input.get("command")?.as_str()?.trim();
    let rest = command.strip_prefix("sed")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let args = tokenize_shell(rest.trim_start())?;
    let mut has_in_place = false;
    let mut expression: Option<&str> = None;
    let mut file_path: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-i" || arg == "--in-place" {
            has_in_place = true;
            i += 1;
            if let Some(next) = args.get(i).map(String::as_str) {
                if !next.starts_with('-') && (next.is_empty() || next.starts_with('.')) {
                    i += 1;
                }
            }
            continue;
        }
        if arg.starts_with("-i") || arg.starts_with("--in-place=") {
            has_in_place = true;
            i += 1;
            continue;
        }
        if arg == "-E" || arg == "-r" || arg == "--regexp-extended" {
            i += 1;
            continue;
        }
        if arg == "-e" || arg == "--expression" {
            if expression.is_some() {
                return None;
            }
            expression = Some(args.get(i + 1)?.as_str());
            i += 2;
            continue;
        }
        if let Some(expr) = arg.strip_prefix("--expression=") {
            if expression.is_some() {
                return None;
            }
            expression = Some(expr);
            i += 1;
            continue;
        }
        if arg.starts_with('-') {
            return None;
        }
        if expression.is_none() {
            expression = Some(arg);
        } else if file_path.is_none() {
            file_path = Some(arg);
        } else {
            return None;
        }
        i += 1;
    }
    let expr = expression.filter(|s| !s.is_empty())?;
    let path = file_path.filter(|s| !s.is_empty())?;
    if !has_in_place || !is_simple_substitution(expr) {
        return None;
    }
    Some(path.to_owned())
}

fn tokenize_shell(input: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            c if c.is_ascii_whitespace() => {
                if c == '\n' || c == '\r' {
                    return None;
                }
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            '\'' => {
                has_token = true;
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    current.push(c);
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                has_token = true;
                let mut closed = false;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => {
                            let next = chars.next()?;
                            if matches!(next, '"' | '\\' | '$' | '`') {
                                current.push(next);
                            } else {
                                current.push('\\');
                                current.push(next);
                            }
                        }
                        '$' | '`' => return None,
                        _ => current.push(c),
                    }
                }
                if !closed {
                    return None;
                }
            }
            '\\' => {
                has_token = true;
                let next = chars.next()?;
                current.push(next);
            }
            ';' | '|' | '&' | '>' | '<' | '(' | ')' | '`' | '$' | '*' | '?' | '[' | ']' => {
                return None;
            }
            _ => {
                has_token = true;
                current.push(ch);
            }
        }
    }
    if has_token {
        args.push(current);
    }
    Some(args)
}

fn is_simple_substitution(expr: &str) -> bool {
    let Some(rest) = expr.strip_prefix("s/") else {
        return false;
    };
    let mut pattern_len = 0usize;
    let mut state = 0u8; // 0 = pattern, 1 = replacement, 2 = flags
    let mut seen_flags = [false; 2]; // [g, i/I]
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let Some(_) = chars.next() else {
                return false;
            };
            if state == 0 {
                pattern_len += 2;
            } else if state == 2 {
                return false;
            }
            continue;
        }
        if ch == '/' {
            if state >= 2 {
                return false;
            }
            state += 1;
            continue;
        }
        match state {
            0 => pattern_len += 1,
            1 => {}
            _ => {
                let slot = match ch {
                    'g' => 0,
                    'i' | 'I' => 1,
                    _ => return false,
                };
                if std::mem::replace(&mut seen_flags[slot], true) {
                    return false;
                }
            }
        }
    }
    state == 2 && pattern_len > 0
}
