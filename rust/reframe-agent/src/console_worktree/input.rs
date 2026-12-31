//! Windows cooked input for modal prompts and idle exit-gesture timing (#402 T11, T19).
//! The foreground composer reads key events for resource suggestions.

use std::{
    io,
    time::{Duration, Instant},
};

const DOUBLE_PRESS_WINDOW: Duration = Duration::from_secs(2);
const CHUNK_UNITS: usize = 4096;
const MAX_PROMPT_UNITS: usize = 131_072;

const CTRL_C: u16 = 3;
const CTRL_D: u16 = 4;
const CTRL_Z: u16 = 26;
const ESCAPE: u16 = 27;

const MASK_MODAL: u32 = (1 << CTRL_C) | (1 << CTRL_D) | (1 << CTRL_Z) | (1 << ESCAPE);

#[derive(Debug, PartialEq, Eq)]
pub enum ModalInput {
    Line(String),
    Escape,
    Eof,
}

/// Tracks idle Ctrl+C / Ctrl+D presses so a single press warns and a second
/// press within `DOUBLE_PRESS_WINDOW` triggers the interactive exit flow.
#[derive(Default)]
pub struct IdleExitTracker {
    last_press: Option<Instant>,
}

impl IdleExitTracker {
    pub fn record_press(&mut self, now: Instant) -> bool {
        if let Some(prev) = self.last_press {
            if now.saturating_duration_since(prev) <= DOUBLE_PRESS_WINDOW {
                self.last_press = None;
                return true;
            }
        }
        self.last_press = Some(now);
        false
    }

    pub fn reset(&mut self) {
        self.last_press = None;
    }
}

/// Read one modal prompt line (exit dialog / editor picker) where Escape and
/// Ctrl+C cancel immediately, and Ctrl+Z / Ctrl+D / broken input return `Eof`.
pub fn read_modal_line(interactive: bool) -> Result<ModalInput, String> {
    if !interactive {
        let mut line = String::new();
        let n = io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
        return Ok(if n == 0 {
            ModalInput::Eof
        } else {
            ModalInput::Line(line)
        });
    }
    match read_cooked_console(MASK_MODAL)? {
        CookedRead::Eof => Ok(ModalInput::Eof),
        CookedRead::Line(text) => Ok(ModalInput::Line(text)),
        CookedRead::Wakeup {
            key: ESCAPE | CTRL_C, ..
        } => {
            eprintln!();
            Ok(ModalInput::Escape)
        }
        CookedRead::Wakeup {
            key: CTRL_D | CTRL_Z, ..
        } => {
            eprintln!();
            Ok(ModalInput::Eof)
        }
        CookedRead::Wakeup { .. } => Ok(ModalInput::Escape),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CookedRead {
    Line(String),
    Wakeup { key: u16 },
    Eof,
}

fn read_cooked_console(wakeup_mask: u32) -> Result<CookedRead, String> {
    use windows_sys::Win32::System::Console::*;

    struct Restore(windows_sys::Win32::Foundation::HANDLE, u32);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: restores the saved console mode on the borrowed stdin handle.
            unsafe {
                SetConsoleMode(self.0, self.1);
            }
        }
    }

    // SAFETY: single foreground consumer of the borrowed console input handle.
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        let mut saved_mode = 0u32;
        if GetConsoleMode(handle, &mut saved_mode) == 0 {
            return Ok(CookedRead::Eof);
        }
        let mode = (saved_mode | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT) & !ENABLE_PROCESSED_INPUT;
        if SetConsoleMode(handle, mode) == 0 {
            return Ok(CookedRead::Eof);
        }
        let _restore = Restore(handle, saved_mode);

        let mut acc: Vec<u16> = Vec::new();
        let mut buf = [0u16; CHUNK_UNITS];
        let control = CONSOLE_READCONSOLE_CONTROL {
            nLength: std::mem::size_of::<CONSOLE_READCONSOLE_CONTROL>() as u32,
            nInitialChars: 0,
            dwCtrlWakeupMask: wakeup_mask,
            dwControlKeyState: 0,
        };

        loop {
            let mut read = 0u32;
            if ReadConsoleW(handle, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read, &control) == 0 || read == 0 {
                return Ok(CookedRead::Eof);
            }
            let slice = &buf[..read as usize];
            if let Some(&last) = slice.last() {
                if last < 32 && ((wakeup_mask >> last) & 1) != 0 {
                    let _ = FlushConsoleInputBuffer(handle);
                    return Ok(CookedRead::Wakeup { key: last });
                }
            }
            let ended = matches!(slice.last(), Some(10 | 13));
            let next_len = acc.len().saturating_add(slice.len());
            if next_len > MAX_PROMPT_UNITS {
                let _ = FlushConsoleInputBuffer(handle);
                return Err("Input exceeds the 128 KiB console prompt limit".into());
            }
            acc.extend_from_slice(slice);
            if ended {
                while matches!(acc.last(), Some(10 | 13)) {
                    acc.pop();
                }
                let text = String::from_utf16(&acc).map_err(|_| "Invalid console UTF-16 input")?;
                return Ok(CookedRead::Line(text));
            }
        }
    }
}
