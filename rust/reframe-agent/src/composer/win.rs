//! Windows console raw key reader and native-API single-row viewport renderer for the recovery composer.
use super::{
    clip_columns, decode_key_event, menu_viewport, prompt_viewport, Action, Editor, Key, ReadOutcome, MAX_SUGGESTIONS,
};
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use windows_sys::Win32::{
    Foundation::HANDLE,
    System::Console::{
        FillConsoleOutputAttribute, FillConsoleOutputCharacterW, GetConsoleMode, GetConsoleScreenBufferInfo,
        GetNumberOfConsoleInputEvents, GetStdHandle, ReadConsoleInputW, SetConsoleCursorPosition, SetConsoleMode,
        WriteConsoleW, CONSOLE_SCREEN_BUFFER_INFO, COORD, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
        INPUT_RECORD, KEY_EVENT, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
    },
};

static ACTIVE_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

pub(crate) struct TurnInterrupt;

unsafe extern "system" fn interrupt_turn(event: u32) -> i32 {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    if event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT {
        if let Ok(active) = ACTIVE_CANCEL.lock() {
            if let Some(cancel) = active.as_ref() {
                cancel.store(true, Ordering::Release);
                return 1;
            }
        }
    }
    0
}

impl TurnInterrupt {
    pub(crate) fn enter(cancel: &Arc<AtomicBool>) -> Result<Self, String> {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        let mut active = ACTIVE_CANCEL
            .lock()
            .map_err(|_| "Console interrupt state unavailable")?;
        if active.is_some() {
            return Err("A console operation is already running".into());
        }
        // SAFETY: the handler is a static callback and uses only synchronized process state.
        if unsafe { SetConsoleCtrlHandler(Some(interrupt_turn), 1) } == 0 {
            return Err("Failed to install console interrupt handler".into());
        }
        cancel.store(false, Ordering::Release);
        *active = Some(cancel.clone());
        Ok(Self)
    }
}

impl Drop for TurnInterrupt {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        // SAFETY: deregisters the same static callback; in-flight callbacks take the lock below.
        unsafe { SetConsoleCtrlHandler(Some(interrupt_turn), 0) };
        if let Ok(mut active) = ACTIVE_CANCEL.lock() {
            if let Some(cancel) = active.take() {
                cancel.store(false, Ordering::Release);
            }
        }
    }
}

struct ConsoleModeGuard {
    handle: HANDLE,
    saved: u32,
}

impl ConsoleModeGuard {
    fn enter() -> Result<Self, String> {
        // SAFETY: borrowed standard input console handle; mode is restored on Drop.
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut saved = 0u32;
            if GetConsoleMode(handle, &mut saved) == 0 {
                return Err("Console input mode unavailable".into());
            }
            let raw = saved & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT);
            if SetConsoleMode(handle, raw) == 0 {
                return Err("Failed to configure console input mode".into());
            }
            Ok(Self { handle, saved })
        }
    }
}

impl Drop for ConsoleModeGuard {
    fn drop(&mut self) {
        // SAFETY: restores the exact console mode saved in `enter`.
        unsafe {
            SetConsoleMode(self.handle, self.saved);
        }
    }
}

struct Screen {
    out: HANDLE,
    prompt_row: i16,
    prev_extra: usize,
    cleaned: bool,
}

impl Screen {
    fn open() -> Result<Self, String> {
        // SAFETY: borrowed standard error console handle; validated with GetConsoleScreenBufferInfo.
        let out = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        let csbi = screen_info(out)?;
        Ok(Self {
            out,
            prompt_row: csbi.dwCursorPosition.Y,
            prev_extra: 0,
            cleaned: false,
        })
    }

    fn render(&mut self, editor: &Editor) -> Result<(), String> {
        let mut csbi = screen_info(self.out)?;
        let cols = (csbi.srWindow.Right - csbi.srWindow.Left + 1).max(1) as usize;
        let win_rows = (csbi.srWindow.Bottom - csbi.srWindow.Top + 1).max(1) as usize;
        let max_line_cols = cols.saturating_sub(1).max(1);
        let max_extra = win_rows.saturating_sub(2).min(MAX_SUGGESTIONS);

        let extra_lines = build_extra_lines(editor, max_line_cols, max_extra);
        let needed_extra = extra_lines.len().max(self.prev_extra);

        // Ensure enough rows exist below `prompt_row` in the buffer without overwriting above it.
        let bottom_limit = csbi.dwSize.Y.saturating_sub(1);
        let required_bottom = i32::from(self.prompt_row) + needed_extra as i32;
        if required_bottom > i32::from(bottom_limit) {
            let scroll = (required_bottom - i32::from(bottom_limit)) as usize;
            set_cursor(self.out, COORD { X: 0, Y: bottom_limit })?;
            let newlines = "\r\n".repeat(scroll);
            write_wide(self.out, &newlines)?;
            self.prompt_row = self.prompt_row.saturating_sub(scroll as i16);
            csbi = screen_info(self.out)?;
        }

        let (prompt_text, caret_col) = prompt_viewport(&editor.buf, editor.cursor, max_line_cols);
        self.write_row(self.prompt_row, &prompt_text, cols, csbi.wAttributes)?;

        for i in 0..needed_extra {
            let row = self.prompt_row + 1 + i as i16;
            if let Some(line) = extra_lines.get(i) {
                self.write_row(row, line, cols, csbi.wAttributes)?;
            } else {
                self.clear_row(row, cols, csbi.wAttributes)?;
            }
        }
        self.prev_extra = extra_lines.len();
        set_cursor(
            self.out,
            COORD {
                X: caret_col.min(cols.saturating_sub(1)) as i16,
                Y: self.prompt_row,
            },
        )
    }

    fn finish(&mut self, suffix: &str) -> Result<(), String> {
        self.clear_extra()?;
        self.cleaned = true;
        let csbi = screen_info(self.out)?;
        let cols = (csbi.srWindow.Right - csbi.srWindow.Left + 1).max(1) as usize;
        let end_x = (cols.saturating_sub(1)) as i16;
        set_cursor(
            self.out,
            COORD {
                X: csbi.dwCursorPosition.X.min(end_x),
                Y: self.prompt_row,
            },
        )?;
        write_wide(self.out, suffix)?;
        write_wide(self.out, "\r\n")
    }

    fn clear_extra(&mut self) -> Result<(), String> {
        if self.prev_extra == 0 {
            return Ok(());
        }
        let csbi = screen_info(self.out)?;
        let cols = (csbi.srWindow.Right - csbi.srWindow.Left + 1).max(1) as usize;
        for i in 0..self.prev_extra {
            let row = self.prompt_row + 1 + i as i16;
            if row < csbi.dwSize.Y {
                self.clear_row(row, cols, csbi.wAttributes)?;
            }
        }
        self.prev_extra = 0;
        Ok(())
    }

    fn write_row(&self, row: i16, text: &str, cols: usize, attr: u16) -> Result<(), String> {
        self.clear_row(row, cols, attr)?;
        set_cursor(self.out, COORD { X: 0, Y: row })?;
        write_wide(self.out, text)
    }

    fn clear_row(&self, row: i16, cols: usize, attr: u16) -> Result<(), String> {
        let origin = COORD { X: 0, Y: row };
        let mut written = 0u32;
        // SAFETY: clears `cols` cells on a valid console buffer row.
        unsafe {
            if FillConsoleOutputCharacterW(self.out, b' ' as u16, cols as u32, origin, &mut written) == 0 {
                return Err("Console clear failed".into());
            }
            let _ = FillConsoleOutputAttribute(self.out, attr, cols as u32, origin, &mut written);
        }
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = self.clear_extra();
            let _ = set_cursor(
                self.out,
                COORD {
                    X: 0,
                    Y: self.prompt_row,
                },
            );
        }
    }
}

pub(super) fn read_line(mut query_fn: impl FnMut(&str) -> Value) -> Result<ReadOutcome, String> {
    let guard = ConsoleModeGuard::enter()?;
    let mut screen = Screen::open()?;
    let mut editor = Editor::default();
    let mut pending_surrogate: Option<u16> = None;
    let mut keys = Vec::new();
    screen.render(&editor)?;
    let mut pending = 0;
    loop {
        keys.clear();
        read_record(guard.handle, &mut pending_surrogate, &mut keys)?;
        pending += keys.len();
        for key in keys.drain(..) {
            match editor.handle_key(key, &mut query_fn) {
                Action::Continue => {}
                Action::Submit(line) => {
                    // The last redraw may predate the entire pasted command.
                    editor.buf = line;
                    editor.cursor = editor.buf.len();
                    screen.render(&editor)?;
                    screen.finish("")?;
                    return Ok(ReadOutcome::Line(editor.buf));
                }
                Action::Cancel => {
                    screen.finish("^C")?;
                    return Ok(ReadOutcome::Cancelled);
                }
                Action::IdleInterrupt => {
                    screen.finish("")?;
                    return Ok(ReadOutcome::IdleInterrupt);
                }
                Action::Eof => {
                    screen.finish("")?;
                    return Ok(ReadOutcome::Eof);
                }
            }
        }
        // Batch redraws, not reads: the next record after Enter belongs to the next reader.
        let mut queued = 0;
        // SAFETY: the guard keeps the console input handle valid for this query.
        if pending > 0
            && (pending >= 64
                || unsafe { GetNumberOfConsoleInputEvents(guard.handle, &mut queued) } == 0
                || queued == 0)
        {
            screen.render(&editor)?;
            pending = 0;
        }
    }
}

fn read_record(handle: HANDLE, pending_surrogate: &mut Option<u16>, out: &mut Vec<Key>) -> Result<(), String> {
    // SAFETY: `INPUT_RECORD` is plain data where all-zeroes is valid.
    let mut record: INPUT_RECORD = unsafe { std::mem::zeroed() };
    let mut count = 0;
    // SAFETY: one writable record and a valid count pointer.
    if unsafe { ReadConsoleInputW(handle, &mut record, 1, &mut count) } == 0 || count == 0 {
        return Err("Console input interrupted".into());
    }
    if u32::from(record.EventType) != KEY_EVENT {
        return Ok(());
    }
    // SAFETY: `EventType == KEY_EVENT` guarantees `KeyEvent` is active.
    let key = unsafe { record.Event.KeyEvent };
    if key.bKeyDown != 0 {
        // SAFETY: `UnicodeChar` is the UTF-16 code unit from `ReadConsoleInputW`.
        let unit = unsafe { key.uChar.UnicodeChar };
        decode_key_event(
            key.wVirtualKeyCode,
            unit,
            key.dwControlKeyState,
            key.wRepeatCount,
            pending_surrogate,
            out,
        );
    }
    Ok(())
}

fn build_extra_lines(editor: &Editor, max_cols: usize, max_rows: usize) -> Vec<String> {
    if max_rows == 0 {
        return Vec::new();
    }
    if let Some(menu) = &editor.menu {
        let range = menu_viewport(menu.items.len(), menu.selected, max_rows);
        return range
            .map(|idx| {
                let item = &menu.items[idx];
                let marker = if idx == menu.selected { ">" } else { " " };
                let raw = if item.description.is_empty() {
                    format!("{marker} @{}", item.label)
                } else {
                    format!("{marker} @{} — {}", item.label, item.description)
                };
                clip_columns(&raw, max_cols)
            })
            .collect();
    }
    if let Some(notice) = &editor.notice {
        return vec![clip_columns(&format!("  {notice}"), max_cols)];
    }
    Vec::new()
}

fn screen_info(handle: HANDLE) -> Result<CONSOLE_SCREEN_BUFFER_INFO, String> {
    // SAFETY: `CONSOLE_SCREEN_BUFFER_INFO` is plain data where all-zeroes is valid.
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    if unsafe { GetConsoleScreenBufferInfo(handle, &mut info) } == 0 {
        return Err("Console screen buffer info unavailable".into());
    }
    Ok(info)
}

fn set_cursor(handle: HANDLE, pos: COORD) -> Result<(), String> {
    // SAFETY: `handle` is the borrowed console output handle.
    if unsafe { SetConsoleCursorPosition(handle, pos) } == 0 {
        return Err("Console cursor move failed".into());
    }
    Ok(())
}

fn write_wide(handle: HANDLE, text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Ok(());
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut written = 0u32;
    // SAFETY: `wide` is valid UTF-16 of length `wide.len()`.
    if unsafe {
        WriteConsoleW(
            handle,
            wide.as_ptr().cast(),
            wide.len() as u32,
            &mut written,
            std::ptr::null(),
        )
    } == 0
    {
        return Err("Console write failed".into());
    }
    Ok(())
}
