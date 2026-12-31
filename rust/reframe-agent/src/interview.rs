//! Line-based question and plan views for the recovery console (#401 C3-4). Behavior adapted from
//! https://github.com/Twigpine/openclaude @ 2fb88b8 AskUserQuestionPermissionRequest and ExitPlanModePermissionRequest.
//! Everything is printed to stderr and read on the calling thread. No shell, external editor or background reader.
mod ask;
mod review;
#[cfg(test)]
mod tests;

use reframe_agent::Attachments;
use serde_json::Value;
use std::{
    io::{self, IsTerminal, Write},
    ops::Range,
    path::{Path, PathBuf},
};

/// Largest single text entry kept in memory. The engine limits are lower and are checked before sending.
const MAX_ENTRY: usize = 1024 * 1024;

/// Ask the questions of one request. `Value::Null` means the user declined or input ended.
pub fn questions(view: &Value) -> Result<Value, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    questions_in(view, &cwd, &cwd)
}

/// Ask the questions of one request using the session's current cwd and workspace boundary.
pub fn questions_in(view: &Value, cwd: &Path, boundary: &Path) -> Result<Value, String> {
    let mut console = Console::open()?;
    finish(ask::run(&mut Screen::new_in(&mut console, view, cwd, boundary)?, view))
}

/// Enter, review or edit a plan. `Value::Null` means cancelled: nothing was approved.
pub fn plan(view: &Value) -> Result<Value, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    plan_in(view, &cwd, &cwd)
}

/// Enter, review or edit a plan using the session's current cwd and workspace boundary.
pub fn plan_in(view: &Value, cwd: &Path, boundary: &Path) -> Result<Value, String> {
    let mut console = Console::open()?;
    finish(review::run(
        &mut Screen::new_in(&mut console, view, cwd, boundary)?,
        view,
    ))
}

fn finish(result: Step<Value>) -> Result<Value, String> {
    match result {
        Ok(value) => Ok(value),
        Err(End::Cancel) => Ok(Value::Null),
        Err(End::Fail(e)) => Err(e),
    }
}

#[derive(Debug)]
enum End {
    Cancel,
    Fail(String),
}
impl From<String> for End {
    fn from(e: String) -> Self {
        End::Fail(e)
    }
}
impl From<&str> for End {
    fn from(e: &str) -> Self {
        End::Fail(e.into())
    }
}
type Step<T> = Result<T, End>;

/// What a command did to the current screen.
enum Next {
    Stay,
    Redraw,
    Done(Value),
}

trait Terminal {
    fn write(&mut self, text: &str) -> Result<(), String>;
    /// Drop input typed or pasted before the coming prompt was visible.
    fn discard_pending(&mut self) -> Result<(), String>;
    /// One line without its line ending, or None at end of input.
    fn line(&mut self) -> Result<Option<String>, String>;
}

struct Console;
impl Console {
    fn open() -> Result<Self, String> {
        if io::stdin().is_terminal() && io::stderr().is_terminal() {
            Ok(Self)
        } else {
            Err("Questions and plan review require a terminal".into())
        }
    }
}
impl Terminal for Console {
    fn write(&mut self, text: &str) -> Result<(), String> {
        let mut out = io::stderr().lock();
        out.write_all(text.as_bytes())
            .and_then(|_| out.flush())
            .map_err(|e| e.to_string())
    }
    fn discard_pending(&mut self) -> Result<(), String> {
        use windows_sys::Win32::System::Console::{FlushConsoleInputBuffer, GetStdHandle, STD_INPUT_HANDLE};
        // SAFETY: borrowed console input handle, checked by `open`. No pointers are passed.
        if unsafe { FlushConsoleInputBuffer(GetStdHandle(STD_INPUT_HANDLE)) } == 0 {
            return Err("Console input unavailable".into());
        }
        Ok(())
    }
    fn line(&mut self) -> Result<Option<String>, String> {
        let mut line = String::new();
        if io::stdin().read_line(&mut line).map_err(|_| "Input interrupted")? == 0 {
            return Ok(None);
        }
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        }
        Ok(Some(line))
    }
}

/// Whether Esc waits in the console input. Only looks: other typed keys stay for the next prompt, and no
/// reader is left behind. Nothing else reads the console while a review is sent.
pub fn escape_waiting() -> bool {
    use windows_sys::Win32::System::Console::*;
    let mut count = 0;
    // SAFETY: borrowed console input handle; a failed call reports no key.
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if unsafe { GetNumberOfConsoleInputEvents(handle, &mut count) } == 0 || count == 0 {
        return false;
    }
    // SAFETY: INPUT_RECORD is plain data for which zero is valid.
    let mut records = vec![unsafe { std::mem::zeroed::<INPUT_RECORD>() }; count as usize];
    let mut read = 0;
    // SAFETY: the buffer holds `count` records.
    if unsafe { PeekConsoleInputW(handle, records.as_mut_ptr(), count, &mut read) } == 0 {
        return false;
    }
    records.iter().take(read as usize).any(is_escape)
}

fn is_escape(record: &windows_sys::Win32::System::Console::INPUT_RECORD) -> bool {
    const VK_ESCAPE: u16 = 27;
    if u32::from(record.EventType) != windows_sys::Win32::System::Console::KEY_EVENT {
        return false;
    }
    // SAFETY: EventType says that the union holds a key event.
    let key = unsafe { record.Event.KeyEvent };
    key.bKeyDown != 0 && key.wVirtualKeyCode == VK_ESCAPE
}

struct Image {
    name: String,
    data: String,
}

struct Screen<'a> {
    terminal: &'a mut dyn Terminal,
    cwd: PathBuf,
    boundary: PathBuf,
    provider: String,
}
impl<'a> Screen<'a> {
    #[allow(dead_code)]
    fn new(terminal: &'a mut dyn Terminal, view: &Value) -> Result<Self, String> {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        Self::new_in(terminal, view, &cwd, &cwd)
    }

    fn new_in(terminal: &'a mut dyn Terminal, view: &Value, cwd: &Path, boundary: &Path) -> Result<Self, String> {
        Ok(Self {
            terminal,
            cwd: cwd.to_path_buf(),
            boundary: boundary.to_path_buf(),
            provider: view["provider"].as_str().ok_or("Missing provider")?.into(),
        })
    }

    /// Print a line. Text from outside this module must already have passed `inline`.
    fn say(&mut self, text: &str) -> Step<()> {
        Ok(self.terminal.write(&format!("{text}\n"))?)
    }

    fn reason(&mut self, view: &Value) -> Step<()> {
        match view["reason"].as_str().filter(|r| !r.trim().is_empty()) {
            Some(reason) => self.say(&format!("Why you are asked: {}", inline(reason))),
            None => Ok(()),
        }
    }

    fn prompt(&mut self, label: &str) -> Step<String> {
        self.terminal.discard_pending()?;
        self.terminal.write(&format!("{label}> "))?;
        Ok(self.terminal.line()?.ok_or(End::Cancel)?.trim().to_owned())
    }

    /// Read literal lines up to a lone dot. None means nothing was entered.
    fn compose(&mut self, label: &str) -> Step<Option<String>> {
        self.terminal.discard_pending()?;
        self.say(&format!(
            "{label}: type or paste text. A line with only . ends it (write .. for a line that is a single dot, ... for two)."
        ))?;
        self.say("An immediate . changes nothing. Commands are not recognized here; Ctrl+Z then Enter cancels the whole request.")?;
        let mut lines = Vec::new();
        let mut size = 0usize;
        loop {
            let mut line = self.terminal.line()?.ok_or(End::Cancel)?;
            if line == "." {
                break;
            }
            if line.len() > 1 && line.bytes().all(|b| b == b'.') {
                line.pop();
            }
            size = size.saturating_add(line.len() + 1);
            if size <= MAX_ENTRY {
                lines.push(line);
            }
        }
        if size > MAX_ENTRY {
            self.say("That entry exceeds 1 MiB and was not used. The previous text is unchanged.")?;
            return Ok(None);
        }
        Ok((!lines.is_empty()).then(|| lines.join("\n")))
    }

    /// Print text with a line-number gutter, so its content cannot imitate the end marker or a menu.
    fn body(&mut self, title: &str, text: &str, window: Option<Range<usize>>, emphasize: bool) -> Step<()> {
        let rows = source_lines(text);
        let code = if emphasize {
            code_lines(&rows)
        } else {
            vec![false; rows.len()]
        };
        let range = window.unwrap_or(0..rows.len());
        let mut out = format!("--- {title}: {} lines, {} bytes ---\n", rows.len(), text.len());
        for i in range.start..range.end.min(rows.len()) {
            let mark = if code[i] { '»' } else { '|' };
            out.push_str(&format!("{:>4}{mark} {}\n", i + 1, clean(rows[i])));
        }
        if range.start > 0 || range.end < rows.len() {
            out.push_str(&format!(
                "--- lines {}-{} of {}; use pgdn, pgup or full ---",
                range.start + 1,
                range.end.min(rows.len()),
                rows.len()
            ));
        } else if text.is_empty() {
            out.push_str("--- end (empty) ---");
        } else if text.ends_with('\n') {
            out.push_str("--- end (final line break included) ---");
        } else {
            out.push_str("--- end (no final line break) ---");
        }
        self.say(&out)
    }

    /// Load one workspace image, checked together with every image already attached to this request.
    fn attach(&self, attached: &[&Image], path: &str) -> Result<Image, String> {
        let path = path.strip_prefix('"').and_then(|p| p.strip_suffix('"')).unwrap_or(path);
        if path.is_empty() {
            return Err("Use: attach WORKSPACE_FILE".into());
        }
        let loaded = Attachments::from_paths_at(&self.cwd, &self.boundary, &[PathBuf::from(path)])?;
        loaded.validate(&self.provider)?;
        let data = loaded.encoded().pop().ok_or("Image could not be read")?;
        let mut all: Vec<Value> = attached.iter().map(|i| Value::from(i.data.as_str())).collect();
        all.push(Value::from(data.as_str()));
        Attachments::from_encoded(&all)?;
        let name = Path::new(path).file_name().unwrap_or_default();
        Ok(Image {
            name: name.to_string_lossy().into_owned(),
            data,
        })
    }

    fn list_images(&mut self, images: &[Image]) -> Step<()> {
        if images.is_empty() {
            return self.say("No images attached here.");
        }
        for (i, image) in images.iter().enumerate() {
            self.say(&format!("  image {}: {}", i + 1, inline(&image.name)))?;
        }
        Ok(())
    }

    fn remove_image(&mut self, images: &mut Vec<Image>, argument: &str) -> Step<()> {
        match one_number(argument, images.len()) {
            Some(i) => {
                let image = images.remove(i);
                self.say(&format!("Removed {}.", inline(&image.name)))
            }
            None => self.say("Use: remove IMAGE_NUMBER (see images)."),
        }
    }
}

fn encoded(images: &[Image]) -> Value {
    images.iter().map(|i| Value::from(i.data.as_str())).collect()
}

/// Split a command line into its lowercase name and its argument, kept as typed.
fn command(line: &str) -> (String, &str) {
    let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    (name.to_ascii_lowercase(), rest.trim())
}

/// Full-width digits and separators, as Asian input methods type them.
fn narrow(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{FF10}'..='\u{FF19}' => char::from(b'0' + (c as u32 - 0xFF10) as u8),
            '\u{FF0C}' | '\u{3001}' => ',',
            '\u{FF0D}' => '-',
            '\u{FF0E}' => '.',
            '\u{3000}' => ' ',
            _ => c,
        })
        .collect()
}

/// A 1-based number up to `count`, returned zero-based.
fn one_number(text: &str, count: usize) -> Option<usize> {
    let text = narrow(text.trim());
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<usize>().ok()?.checked_sub(1).filter(|i| *i < count)
}

fn is_unsafe(c: char) -> bool {
    c.is_control() && !matches!(c, '\n' | '\t')
        || matches!(
            c,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

/// Show terminal controls and direction overrides as visible escapes instead of sending them to the terminal.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_unsafe(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// Safe text inside a menu. Continuation lines are indented so they cannot pose as entries.
pub fn inline(text: &str) -> String {
    clean(&text.replace("\r\n", "\n")).replace('\n', "\n        ")
}

fn source_lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n')
        .map(|l| l.strip_suffix('\n').unwrap_or(l))
        .collect()
}

/// Mark the lines of fenced Markdown code, fences included.
fn code_lines(rows: &[&str]) -> Vec<bool> {
    let mut open: Option<(char, usize)> = None;
    rows.iter()
        .map(|row| {
            let text = row.trim();
            let mark = text.chars().next().filter(|c| matches!(c, '`' | '~'));
            let run = mark.map_or(0, |m| text.chars().take_while(|c| *c == m).count());
            match (open, mark) {
                (Some((m, n)), Some(c)) if c == m && run >= n && run == text.len() => {
                    open = None;
                    true
                }
                (Some(_), _) => true,
                (None, Some(c)) if run >= 3 && !(c == '`' && text[run..].contains('`')) => {
                    open = Some((c, run));
                    true
                }
                _ => false,
            }
        })
        .collect()
}
