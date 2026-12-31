//! Interactive recovery console prompt editor with unified `@` resource completion (#386 R8–R11, R14).
//! Pure state machine, viewport math, and key decoding live here; Windows console I/O lives in `win.rs`.
#[cfg(test)]
mod tests;
mod win;
pub(crate) use win::TurnInterrupt;

use reframe_agent::Session;
use serde_json::Value;

pub(super) const MAX_SUGGESTIONS: usize = 15;
pub(super) const MAX_LINE_BYTES: usize = 64 * 1024;

const VK_BACK: u16 = 0x08;
const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_DELETE: u16 = 0x2E;
pub(super) const RIGHT_ALT_PRESSED: u32 = 0x0001;
pub(super) const LEFT_ALT_PRESSED: u32 = 0x0002;
pub(super) const RIGHT_CTRL_PRESSED: u32 = 0x0004;
pub(super) const LEFT_CTRL_PRESSED: u32 = 0x0008;

/// Result of reading one interactive console prompt.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    Line(String),
    Cancelled,
    IdleInterrupt,
    Eof,
}

/// Read one line from the Windows interactive console with `@` resource suggestions.
pub fn read_line(session: &mut Session) -> Result<ReadOutcome, String> {
    win::read_line(|query| session.resource_suggestions(query))
}

/// Strip or escape terminal control characters and bidi overrides while preserving `\n` and `\t`.
pub fn sanitize_terminal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let unsafe_char = (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(
                c,
                '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            );
        if unsafe_char {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// Format MCP resource status events for `stderr`, guarding terminal controls.
pub fn format_status(data: &Value) -> Option<String> {
    let kind = data["kind"].as_str()?;
    match kind {
        "mcp_resource" | "mcp_prepared" => {
            let text = data["text"].as_str().map(str::trim).filter(|s| !s.is_empty())?;
            Some(sanitize_terminal(text))
        }
        "resource_result" => {
            let text = data["text"].as_str().map(str::trim).filter(|s| !s.is_empty())?;
            let tool = sanitize_terminal(data["tool"].as_str().unwrap_or("mcp"));
            let label = if data["is_error"] == true {
                format!("[{tool} error]")
            } else {
                format!("[{tool}]")
            };
            Some(format!("{label} {}", sanitize_terminal(text)))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Suggestion {
    pub kind: String,
    pub server: String,
    pub uri: String,
    pub insert: String,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MenuState {
    pub token_start: usize,
    pub query: String,
    pub items: Vec<Suggestion>,
    pub selected: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Key {
    Char(char),
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Up,
    Down,
    CtrlC,
    CtrlD,
    CtrlZ,
    CtrlU,
    CtrlK,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Continue,
    Submit(String),
    Cancel,
    IdleInterrupt,
    Eof,
}

#[derive(Default)]
pub(super) struct Editor {
    pub buf: String,
    pub cursor: usize,
    pub menu: Option<MenuState>,
    pub notice: Option<String>,
    pub overflowed: bool,
    dismissed_at: Option<usize>,
    had_ready: bool,
    /// `notice` says that nothing matches the current query, so it ends with that query.
    no_match: bool,
}

impl Editor {
    pub fn handle_key(&mut self, key: Key, query_fn: &mut dyn FnMut(&str) -> Value) -> Action {
        match key {
            Key::CtrlC => {
                if self.buf.is_empty() && !self.overflowed {
                    return Action::IdleInterrupt;
                }
                self.buf.clear();
                self.cursor = 0;
                self.menu = None;
                self.notice = None;
                self.overflowed = false;
                self.dismissed_at = None;
                return Action::Cancel;
            }
            Key::CtrlD | Key::CtrlZ => {
                if self.buf.is_empty() {
                    self.menu = None;
                    return if key == Key::CtrlD {
                        Action::IdleInterrupt
                    } else {
                        Action::Eof
                    };
                }
                if key == Key::CtrlD {
                    self.delete_forward();
                    self.overflowed = false;
                    self.refresh_menu(query_fn);
                }
                return Action::Continue;
            }
            Key::Escape => {
                if let Some(menu) = self.menu.take() {
                    self.dismissed_at = Some(menu.token_start);
                } else {
                    self.notice = None;
                }
                return Action::Continue;
            }
            Key::Up if self.menu.is_some() => {
                if let Some(menu) = &mut self.menu {
                    if !menu.items.is_empty() {
                        menu.selected = if menu.selected == 0 {
                            menu.items.len() - 1
                        } else {
                            menu.selected - 1
                        };
                    }
                }
                return Action::Continue;
            }
            Key::Down if self.menu.is_some() => {
                if let Some(menu) = &mut self.menu {
                    if !menu.items.is_empty() {
                        menu.selected = (menu.selected + 1) % menu.items.len();
                    }
                }
                return Action::Continue;
            }
            Key::Tab | Key::Enter if self.menu.is_some() => {
                self.accept_selected(query_fn);
                return Action::Continue;
            }
            Key::Enter => {
                if self.overflowed {
                    self.notice = Some(overflow_message());
                    return Action::Continue;
                }
                self.menu = None;
                self.notice = None;
                return Action::Submit(std::mem::take(&mut self.buf));
            }
            Key::Tab | Key::Up | Key::Down => return Action::Continue,
            Key::Backspace => {
                self.delete_backward();
                self.clear_overflow();
            }
            Key::Delete => {
                self.delete_forward();
                self.clear_overflow();
            }
            Key::Left => self.move_left(),
            Key::Right => self.move_right(),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = self.buf.len(),
            Key::CtrlU => {
                self.buf.drain(..self.cursor);
                self.cursor = 0;
                self.clear_overflow();
            }
            Key::CtrlK => {
                self.buf.truncate(self.cursor);
                self.clear_overflow();
            }
            Key::Char(c) => {
                if !c.is_control() {
                    if self.overflowed || self.buf.len() + c.len_utf8() > MAX_LINE_BYTES {
                        self.overflowed = true;
                        self.menu = None;
                        self.notice = Some(overflow_message());
                        return Action::Continue;
                    }
                    self.buf.insert(self.cursor, c);
                    self.cursor += c.len_utf8();
                }
            }
        }
        self.refresh_menu(query_fn);
        Action::Continue
    }

    fn clear_overflow(&mut self) {
        if self.overflowed {
            self.overflowed = false;
            self.notice = None;
        }
    }

    fn delete_backward(&mut self) {
        if let Some((idx, _)) = self.buf[..self.cursor].char_indices().next_back() {
            self.buf.remove(idx);
            self.cursor = idx;
        }
    }

    fn delete_forward(&mut self) {
        if self.cursor < self.buf.len() {
            self.buf.remove(self.cursor);
        }
    }

    fn move_left(&mut self) {
        if let Some((idx, _)) = self.buf[..self.cursor].char_indices().next_back() {
            self.cursor = idx;
        }
    }

    fn move_right(&mut self) {
        if let Some(ch) = self.buf[self.cursor..].chars().next() {
            self.cursor += ch.len_utf8();
        }
    }

    fn refresh_menu(&mut self, query_fn: &mut dyn FnMut(&str) -> Value) {
        if self.overflowed {
            self.menu = None;
            return;
        }
        if std::mem::take(&mut self.no_match) {
            self.notice = None;
        }
        let Some((token_start, _token_end, query)) = active_at_token(&self.buf, self.cursor) else {
            self.menu = None;
            self.dismissed_at = None;
            return;
        };
        if self.dismissed_at == Some(token_start) {
            return;
        }
        self.dismissed_at = None;
        let query = query.to_owned();
        let response = query_fn(&query);
        let state = response["state"].as_str().unwrap_or("none");
        let text = response["text"].as_str().map(str::trim).filter(|s| !s.is_empty());
        if state != "ready" {
            self.menu = None;
            let ended = |t: &str| t.contains("disconnected") || t.contains("released");
            if state == "changed" || self.had_ready || text.is_some_and(ended) {
                self.notice = text.map(sanitize_terminal);
            }
            if state == "none" {
                self.had_ready = false;
            }
            return;
        }
        self.had_ready = true;
        self.notice = None;
        let items = parse_suggestions(&response);
        if items.is_empty() {
            // Without a menu, Enter still submits.
            self.menu = None;
            self.notice = Some(no_match_message(&response));
            self.no_match = true;
            return;
        }
        let selected = self
            .menu
            .as_ref()
            .filter(|m| m.token_start == token_start)
            .and_then(|m| {
                let prev = m.items.get(m.selected)?;
                items
                    .iter()
                    .position(|i| i.server == prev.server && i.uri == prev.uri && i.insert == prev.insert)
            })
            .unwrap_or(0);
        self.menu = Some(MenuState {
            token_start,
            query,
            items,
            selected,
        });
    }

    /// Re-validate the selected item against a fresh query and replace the entire `@` token.
    fn accept_selected(&mut self, query_fn: &mut dyn FnMut(&str) -> Value) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        let Some(chosen) = menu.items.get(menu.selected) else {
            return;
        };
        let fresh = query_fn(&menu.query);
        let state = fresh["state"].as_str().unwrap_or("none");
        if state != "ready" {
            if state == "none" {
                self.had_ready = false;
            }
            self.notice = fresh["text"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(sanitize_terminal)
                .or_else(|| Some("Prepared MCP resources are no longer current; run /mcp prepare.".into()));
            return;
        }
        let fresh_items = parse_suggestions(&fresh);
        let Some(valid) = fresh_items
            .iter()
            .find(|i| i.server == chosen.server && i.uri == chosen.uri && i.insert == chosen.insert)
        else {
            self.notice = Some("That resource is no longer in the prepared list; run /mcp prepare.".into());
            return;
        };
        let start = menu.token_start.min(self.buf.len());
        let end = token_end_from(&self.buf, start);
        let mut insert = valid.insert.as_str();
        let has_following_space = self.buf[end..].starts_with(char::is_whitespace);
        if has_following_space && insert.ends_with(' ') {
            insert = &insert[..insert.len() - 1];
        }
        let new_len = self.buf.len() - (end - start) + insert.len();
        if new_len > MAX_LINE_BYTES {
            self.overflowed = true;
            self.notice = Some(overflow_message());
            return;
        }
        self.buf.replace_range(start..end, insert);
        self.cursor = start + insert.len();
        if has_following_space {
            if let Some(ch) = self.buf[self.cursor..].chars().next() {
                self.cursor += ch.len_utf8();
            }
        }
        self.notice = None;
    }
}

fn overflow_message() -> String {
    format!("Input exceeded {MAX_LINE_BYTES} bytes and was not submitted; shorten the line or press Ctrl+C.")
}

/// Names the servers whose resources are missing, as the match could be one of theirs.
fn no_match_message(response: &Value) -> String {
    let failed: Vec<_> = response["failedServers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut text = "No matching MCP resources".to_owned();
    if !failed.is_empty() {
        text.push_str(&format!("; failed: {}", sanitize_terminal(&failed.join(", "))));
    }
    text
}

/// End byte index of a mention token starting at `start` (stops at whitespace or `"` like `mention.rs`).
fn token_end_from(buf: &str, start: usize) -> usize {
    let rest = &buf[start..];
    match rest.find(|c: char| c.is_whitespace() || c == '"') {
        Some(rel) => start + rel,
        None => buf.len(),
    }
}

/// Find an active `@query` token around `cursor` aligned with `resource_prepare/mention.rs`:
/// `@` must follow start-of-line or whitespace, outside double quotes, with no `"` inside the token.
/// Apostrophes (e.g. `don't`) do not quote `@` mentions.
pub(super) fn active_at_token(buf: &str, cursor: usize) -> Option<(usize, usize, &str)> {
    let prefix = buf.get(..cursor)?;
    let token_start = prefix
        .rfind(char::is_whitespace)
        .map(|i| i + prefix[i..].chars().next().map_or(1, char::len_utf8))
        .unwrap_or(0);
    if buf[..token_start].bytes().filter(|&b| b == b'"').count() % 2 == 1 {
        return None;
    }
    let prefix_token = &prefix[token_start..];
    let query = prefix_token.strip_prefix('@')?;
    if query.contains('"') {
        return None;
    }
    let token_end = token_end_from(buf, token_start);
    if token_end < cursor {
        return None;
    }
    Some((token_start, token_end, query))
}

/// Decode one Windows `KEY_EVENT_RECORD` into zero or more `Key` values, preserving `wRepeatCount`,
/// UTF-16 surrogate pairs, and printable AltGr combinations.
pub(super) fn decode_key_event(
    vk: u16,
    unit: u16,
    ctrl_state: u32,
    repeat: u16,
    pending_surrogate: &mut Option<u16>,
    out: &mut Vec<Key>,
) {
    let count = usize::from(repeat.max(1));
    if (0xD800..=0xDBFF).contains(&unit) {
        *pending_surrogate = Some(unit);
        return;
    }
    if let Some(high) = pending_surrogate.take() {
        if (0xDC00..=0xDFFF).contains(&unit) {
            let code = 0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(unit) - 0xDC00);
            if let Some(ch) = char::from_u32(code) {
                for _ in 0..count {
                    out.push(Key::Char(ch));
                }
            }
            return;
        }
    }
    let ctrl = (ctrl_state & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED)) != 0;
    let alt = (ctrl_state & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED)) != 0;
    // AltGr on Windows sets LEFT_CTRL_PRESSED | RIGHT_ALT_PRESSED and delivers a printable `unit >= 0x20`.
    let key = if unit >= 0x20 && (!ctrl || alt) {
        char::from_u32(u32::from(unit)).map(Key::Char)
    } else if ctrl && !alt {
        match unit {
            3 => Some(Key::CtrlC),
            4 => Some(Key::CtrlD),
            11 => Some(Key::CtrlK),
            21 => Some(Key::CtrlU),
            26 => Some(Key::CtrlZ),
            _ => match vk {
                0x43 => Some(Key::CtrlC),
                0x44 => Some(Key::CtrlD),
                0x5A => Some(Key::CtrlZ),
                0x50 => Some(Key::Up),
                0x4E => Some(Key::Down),
                _ => None,
            },
        }
    } else {
        match vk {
            VK_RETURN => Some(Key::Enter),
            VK_TAB => Some(Key::Tab),
            VK_ESCAPE => Some(Key::Escape),
            VK_BACK => Some(Key::Backspace),
            VK_DELETE => Some(Key::Delete),
            VK_LEFT => Some(Key::Left),
            VK_RIGHT => Some(Key::Right),
            VK_HOME => Some(Key::Home),
            VK_END => Some(Key::End),
            VK_UP => Some(Key::Up),
            VK_DOWN => Some(Key::Down),
            _ if unit >= 0x20 => char::from_u32(u32::from(unit)).map(Key::Char),
            _ => None,
        }
    };
    if let Some(key) = key {
        for _ in 0..count {
            out.push(key);
        }
    }
}

/// Approximate terminal column width of a sanitized character (0 for combining marks, 2 for CJK/fullwidth/emoji, 1 otherwise).
pub(super) fn char_display_width(c: char) -> usize {
    let cp = c as u32;
    if c.is_control()
        || matches!(
            cp,
            0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F
        )
    {
        return 0;
    }
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        return 2;
    }
    1
}

/// Clip a single-line string to fit strictly within `max_cols` display columns (appending `…` if truncated).
pub(super) fn clip_columns(text: &str, max_cols: usize) -> String {
    let clean = sanitize_terminal(text).replace(['\r', '\n', '\t'], " ");
    if max_cols == 0 {
        return String::new();
    }
    let mut width = 0usize;
    let mut out = String::new();
    for ch in clean.chars() {
        let w = char_display_width(ch);
        if width + w > max_cols {
            while !out.is_empty() && width + 1 > max_cols {
                if let Some(last) = out.pop() {
                    width = width.saturating_sub(char_display_width(last));
                }
            }
            if width < max_cols {
                out.push('…');
            }
            return out;
        }
        out.push(ch);
        width += w;
    }
    out
}

/// Compute a single-row horizontal viewport around `cursor` for `> <buf>`, fitting within `max_cols` columns.
/// Returns `(rendered_line, caret_column)`.
pub(super) fn prompt_viewport(buf: &str, cursor: usize, max_cols: usize) -> (String, usize) {
    const PREFIX: &str = "> ";
    if max_cols <= PREFIX.len() {
        return (PREFIX[..max_cols].to_owned(), max_cols.saturating_sub(1));
    }
    let avail = max_cols - PREFIX.len();
    let chars: Vec<(usize, char, usize)> = buf.char_indices().map(|(i, c)| (i, c, char_display_width(c))).collect();
    let caret_idx = chars.iter().position(|(i, _, _)| *i >= cursor).unwrap_or(chars.len());
    // Choose a window [start..end] containing `caret_idx` whose total display width <= `avail`.
    let mut start = caret_idx;
    let mut left_w = 0usize;
    while start > 0 {
        let w = chars[start - 1].2;
        if left_w + w > avail.saturating_sub(1) && start < caret_idx {
            break;
        }
        if left_w + w > avail {
            break;
        }
        start -= 1;
        left_w += w;
    }
    let mut end = caret_idx;
    let mut total_w = left_w;
    while end < chars.len() {
        let w = chars[end].2;
        if total_w + w > avail {
            break;
        }
        total_w += w;
        end += 1;
    }
    let mut line = String::from(PREFIX);
    for &(_, ch, _) in &chars[start..end] {
        line.push(ch);
    }
    (line, PREFIX.len() + left_w)
}

/// Compute the visible slice `[start..end)` of a menu keeping `selected` in view within `max_rows`.
pub(super) fn menu_viewport(total: usize, selected: usize, max_rows: usize) -> std::ops::Range<usize> {
    if total == 0 || max_rows == 0 {
        return 0..0;
    }
    let cap = total.min(max_rows);
    let selected = selected.min(total - 1);
    let half = cap / 2;
    let start = if selected <= half {
        0
    } else if selected + (cap - half) >= total {
        total - cap
    } else {
        selected - half
    };
    start..(start + cap)
}

fn parse_suggestions(response: &Value) -> Vec<Suggestion> {
    response["items"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_SUGGESTIONS)
        .filter_map(|item| {
            let insert = item["insert"].as_str()?.to_owned();
            let label = item["label"].as_str().unwrap_or(&insert).to_owned();
            Some(Suggestion {
                kind: item["kind"].as_str().unwrap_or("mcp_resource").to_owned(),
                server: item["server"].as_str().unwrap_or_default().to_owned(),
                uri: item["uri"].as_str().unwrap_or_default().to_owned(),
                insert,
                label,
                description: item["description"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}
