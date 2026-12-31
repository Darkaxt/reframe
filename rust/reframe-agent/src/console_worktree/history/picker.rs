//! Page saved sessions with a single-key, non-flushing console picker.

use super::SwitchContext;
use reframe_agent::workspace_history::{
    list_archived_sessions, select_sessions, set_session_archived, ArchiveRequest, HistoryFilter, SessionSummary,
    WorkspaceRelation,
};
use std::io::{self, Write};
use std::sync::atomic::Ordering;
use uuid::Uuid;

const PAGE: usize = 8;

pub(super) fn normalized_uuid(selector: &str) -> Option<Uuid> {
    Uuid::parse_str(selector.strip_suffix(".jsonl").unwrap_or(selector)).ok()
}

pub(super) fn choose(
    ctx: &SwitchContext<'_>,
    filter: HistoryFilter,
    selector: Option<&str>,
    action: &str,
) -> Result<Option<SessionSummary>, String> {
    pick(ctx, filter, selector, action, Mode::Select)
}

pub(super) fn manage(
    ctx: &SwitchContext<'_>,
    filter: HistoryFilter,
    archived: bool,
) -> Result<Option<SessionSummary>, String> {
    let action = if archived { "Restore" } else { "Manage" };
    pick(ctx, filter, None, action, Mode::Manage { archived })
}

#[derive(Clone, Copy)]
enum Mode {
    Select,
    Manage { archived: bool },
}

fn pick(
    ctx: &SwitchContext<'_>,
    mut filter: HistoryFilter,
    selector: Option<&str>,
    action: &str,
    mode: Mode,
) -> Result<Option<SessionSummary>, String> {
    let normalized = selector.and_then(normalized_uuid).map(|id| id.to_string());
    let selector = normalized.as_deref().or(selector);
    filter.offset = 0;
    filter.limit = Some(PAGE + 1);
    loop {
        let sessions = match mode {
            Mode::Manage { archived: true } => {
                list_archived_sessions(ctx.store_dir, ctx.current_root, &filter, ctx.cancel)?
            }
            _ => select_sessions(ctx.store_dir, ctx.current_root, &filter, selector, ctx.cancel)?,
        };
        if sessions.is_empty() {
            if filter.offset > 0 {
                filter.offset = filter.offset.saturating_sub(PAGE);
                continue;
            }
            if matches!(mode, Mode::Manage { .. }) {
                eprintln!("No matching saved sessions in this list.");
                return Ok(None);
            }
            return Err("No matching saved sessions in the selected workspace scope.".into());
        }
        if selector.is_some() && filter.offset == 0 && sessions.len() == 1 {
            return Ok(sessions.into_iter().next());
        }
        show_rows(action, &sessions, filter.offset)?;
        loop {
            let key = read_key()?;
            if ctx.cancel.load(Ordering::Acquire) {
                return Ok(None);
            }
            match choice(key, sessions.len(), filter.offset) {
                Choice::Cancel => return Ok(None),
                Choice::Select(index) => {
                    let row = &sessions[index];
                    match mode {
                        Mode::Select => return Ok(Some(row.clone())),
                        Mode::Manage { archived } if manage_row(ctx, &filter, row, archived)? => {
                            return Ok(Some(row.clone()));
                        }
                        Mode::Manage { .. } => break,
                    }
                }
                Choice::Page(offset) => {
                    filter.offset = offset;
                    break;
                }
                Choice::Ignore => {}
            }
        }
    }
}

fn manage_row(
    ctx: &SwitchContext<'_>,
    filter: &HistoryFilter,
    row: &SessionSummary,
    archived: bool,
) -> Result<bool, String> {
    let action = if archived { "Restore" } else { "Archive" };
    eprintln!(
        "Selected {:?} — {} at {:?}.",
        row.title.as_deref().unwrap_or("Untitled"),
        row.id,
        row.recorded_cwd
    );
    if archived {
        eprintln!("T Restore, or Esc to return to the list.");
    } else {
        eprintln!("R Resume, A Archive, or Esc to return to the list.");
    }
    loop {
        let key = read_key()?;
        if ctx.cancel.load(Ordering::Acquire) || choice(key, 0, 0) == Choice::Cancel {
            return Ok(false);
        }
        match key {
            Some('r' | 'R') if !archived => return Ok(true),
            Some('a' | 'A') if !archived => break,
            Some('t' | 'T') if archived => break,
            _ => {}
        }
    }
    eprintln!(
        "{action} {}? This changes the saved-session list, not the checkout. Y confirms; any other key cancels.",
        row.id
    );
    if !matches!(read_key()?, Some('y' | 'Y')) || ctx.cancel.load(Ordering::Acquire) {
        return Ok(false);
    }
    let active = ctx
        .current_transcript
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(normalized_uuid);
    let Some(active) = active else {
        eprintln!("Cannot {action}: active session identity is unavailable.");
        return Ok(false);
    };
    let request = ArchiveRequest {
        id: row.id,
        scope: filter.scope,
        selection_token: row.selection_token.clone(),
        active_conversation: Some(active),
        archived: !archived,
        confirmed: true,
    };
    match set_session_archived(ctx.store_dir, ctx.current_root, &request, ctx.cancel) {
        Ok(()) => eprintln!("{action} completed for {}.", row.id),
        Err(error) => eprintln!("{action} failed for {}: {error:?}", row.id),
    }
    Ok(false)
}

fn show_rows(action: &str, sessions: &[SessionSummary], offset: usize) -> Result<(), String> {
    let stderr = io::stderr();
    let mut out = stderr.lock();
    (|| -> io::Result<()> {
        writeln!(out, "{action} a saved session (page {})", offset / PAGE + 1)?;
        for (i, row) in sessions.iter().take(PAGE).enumerate() {
            let relation = match row.relation {
                WorkspaceRelation::CurrentWorkspace => "current",
                WorkspaceRelation::SiblingWorktree => "sibling",
                WorkspaceRelation::OtherProject => "other project",
            };
            let title = row.title.as_deref().unwrap_or("Untitled");
            writeln!(
                out,
                "  {}. {:?} — {} [{}] {:?}",
                i + 1,
                title,
                row.id,
                relation,
                row.recorded_cwd
            )?;
        }
        write!(out, "Choose 1–{}", sessions.len().min(PAGE))?;
        if offset != 0 {
            write!(out, ", P previous")?;
        }
        if sessions.len() > PAGE {
            write!(out, ", N next")?;
        }
        writeln!(out, ", or Esc to cancel.")
    })()
    .map_err(|error| error.to_string())
}

#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Cancel,
    Select(usize),
    Page(usize),
    Ignore,
}

fn choice(key: Option<char>, count: usize, offset: usize) -> Choice {
    match key {
        None | Some('\x1b' | '\x03' | '\x04' | '\x1a') => Choice::Cancel,
        Some('n' | 'N') if count > PAGE => Choice::Page(offset + PAGE),
        Some('p' | 'P') if offset > 0 => Choice::Page(offset.saturating_sub(PAGE)),
        Some(ch @ '1'..='8') if (ch as usize - '1' as usize) < count => Choice::Select(ch as usize - '1' as usize),
        _ => Choice::Ignore,
    }
}

fn read_key() -> Result<Option<char>, String> {
    use windows_sys::Win32::{Foundation::HANDLE, System::Console::*};

    struct Restore(HANDLE, u32);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: restore the mode saved on the borrowed console handle.
            unsafe { SetConsoleMode(self.0, self.1) };
        }
    }
    // SAFETY: called only by the foreground console, with one reader. Read a
    // single event so Escape and Ctrl+C never flush subsequent prompt input.
    unsafe {
        let input = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(input, &mut mode) == 0
            || SetConsoleMode(
                input,
                mode & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT),
            ) == 0
        {
            return Err("Session picker requires Windows console input.".into());
        }
        let _restore = Restore(input, mode);
        loop {
            let mut record: INPUT_RECORD = std::mem::zeroed();
            let mut count = 0;
            if ReadConsoleInputW(input, &mut record, 1, &mut count) == 0 || count == 0 {
                return Ok(None);
            }
            if u32::from(record.EventType) != KEY_EVENT {
                continue;
            }
            let key = record.Event.KeyEvent;
            if key.bKeyDown != 0 {
                if let Some(ch) = char::from_u32(u32::from(key.uChar.UnicodeChar)).filter(|&ch| ch != '\0') {
                    return Ok(Some(ch));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
