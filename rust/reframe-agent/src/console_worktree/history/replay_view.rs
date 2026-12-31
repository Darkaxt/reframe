//! Read-only terminal replay controls, adapted from OpenClaude's ReplayTimeline
//! (https://github.com/Twigpine/openclaude @ 2fb88b8).

use super::{picker::read_console_key, HistoryOutcome, SwitchContext};
use reframe_agent::workspace_history::{render_replay_summary, replay_page, HistoryScope, ReplayQuery, ReplayView};
use serde_json::Value;
use std::{
    io::{self, Write},
    sync::atomic::Ordering,
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Up,
    Down,
    Detail,
    Next,
    Previous,
    View(ReplayView),
    Back,
    Exit,
}

fn map_key(virtual_key: u16, character: Option<char>) -> Option<Key> {
    // Win32 VK_* codes, including arrows whose Unicode character is zero.
    match (virtual_key, character) {
        (_, Some('\x03' | '\x04' | '\x1a')) => Some(Key::Exit),
        (0x1b, _) | (_, Some('q' | 'Q')) => Some(Key::Back),
        (0x26, _) => Some(Key::Up),
        (0x28, _) => Some(Key::Down),
        (0x0d, _) => Some(Key::Detail),
        (0x22, _) | (_, Some('n' | 'N')) => Some(Key::Next),
        (0x21, _) | (_, Some('p' | 'P')) => Some(Key::Previous),
        (_, Some('a' | 'A')) => Some(Key::View(ReplayView::All)),
        (_, Some('r' | 'R')) => Some(Key::View(ReplayView::Recent)),
        _ => None,
    }
}

#[derive(Default)]
struct PreviousPages(Vec<Option<String>>);

impl PreviousPages {
    fn move_to(&mut self, key: Key, query: &mut ReplayQuery, page: &Value) -> bool {
        match key {
            Key::Next => {
                let Some(next) = page["nextCursor"].as_str() else {
                    return false;
                };
                self.0.push(query.cursor.replace(next.to_owned()));
            }
            Key::Previous => {
                let Some(previous) = self.0.pop() else { return false };
                query.cursor = previous;
            }
            _ => return false,
        }
        true
    }
}

pub(super) fn show(
    ctx: &SwitchContext<'_>,
    id: Uuid,
    scope: HistoryScope,
    mut query: ReplayQuery,
) -> Result<HistoryOutcome, String> {
    let load = |query: &ReplayQuery| replay_page(ctx.store_dir, ctx.current_root, id, scope, query, ctx.cancel);
    let read = || -> Result<Option<Key>, String> {
        if ctx.cancel.load(Ordering::Acquire) {
            return Ok(None);
        }
        let key = read_console_key(map_key)?;
        Ok(key.filter(|_| !ctx.cancel.load(Ordering::Acquire)))
    };
    let mut page = load(&query)?;
    query.revision = Some(page["revision"].as_str().ok_or("Missing replay revision")?.to_owned());
    let mut previous = PreviousPages::default();
    let mut selected = 0;
    loop {
        let rows = page["steps"].as_array().ok_or("Missing replay steps")?;
        if rows.is_empty() {
            return Ok(HistoryOutcome::Notice(format!("Replay {id}: 0 steps.")));
        }
        draw_timeline(&page, rows, selected, previous.0.len() + 1)?;
        loop {
            match read()? {
                None | Some(Key::Back | Key::Exit) => return Ok(HistoryOutcome::Cancelled),
                Some(Key::Up) => selected = (selected + rows.len() - 1) % rows.len(),
                Some(Key::Down) => selected = (selected + 1) % rows.len(),
                Some(Key::Detail) => {
                    let step = rows[selected]["step"]
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or("Missing replay step number")?;
                    let detail_query = ReplayQuery {
                        step: Some(step),
                        cursor: None,
                        ..query.clone()
                    };
                    if !show_detail(detail_query, &load, &read)? {
                        return Ok(HistoryOutcome::Cancelled);
                    }
                }
                Some(Key::View(view)) if view != query.view => {
                    query.view = view;
                    query.cursor = None;
                    previous = PreviousPages::default();
                    page = load(&query)?;
                    selected = 0;
                }
                Some(key @ (Key::Next | Key::Previous)) => {
                    if !previous.move_to(key, &mut query, &page) {
                        continue;
                    }
                    page = load(&query)?;
                    selected = 0;
                }
                _ => continue,
            }
            break;
        }
    }
}

// True means return to the same selection; false leaves replay entirely.
fn show_detail(
    mut query: ReplayQuery,
    load: &impl Fn(&ReplayQuery) -> Result<Value, String>,
    read: &impl Fn() -> Result<Option<Key>, String>,
) -> Result<bool, String> {
    let mut previous = PreviousPages::default();
    loop {
        let page = load(&query)?;
        let detail = &page["detail"];
        {
            let mut out = io::stderr().lock();
            writeln!(
                out,
                "\nStep {}, {} at byte {}: {:?}",
                detail["step"],
                detail["field"].as_str().unwrap_or("detail").escape_debug(),
                detail["offset"],
                detail["text"].as_str().unwrap_or_default()
            )
            .map_err(|e| e.to_string())?;
            writeln!(
                out,
                "Replay detail keys: N/P next/previous fragment, Q/Esc back, Ctrl+C exit."
            )
            .map_err(|e| e.to_string())?;
        }
        loop {
            match read()? {
                None | Some(Key::Exit) => return Ok(false),
                Some(Key::Back) => return Ok(true),
                Some(key) if previous.move_to(key, &mut query, &page) => break,
                _ => {}
            }
        }
    }
}

fn draw_timeline(page: &Value, rows: &[Value], selected: usize, page_number: usize) -> Result<(), String> {
    const VISIBLE: usize = 8;
    let start = (selected / VISIBLE) * VISIBLE;
    let mut out = io::stderr().lock();
    (|| -> io::Result<()> {
        writeln!(
            out,
            "\nReplay {} {:?} [{}] · page {page_number}",
            page["session"]["id"].as_str().unwrap_or_default().escape_debug(),
            page["session"]["title"].as_str().unwrap_or("Untitled"),
            page["view"].as_str().unwrap_or_default().escape_debug()
        )?;
        write!(out, "{}", render_replay_summary(&page["summary"]))?;
        for (i, row) in rows.iter().enumerate().skip(start).take(VISIBLE) {
            let marker = if i == selected { '>' } else { ' ' };
            let kind = row["kind"].as_str().unwrap_or("message");
            let preview = ["toolName", "preview", "field"]
                .iter()
                .find_map(|field| row[*field].as_str())
                .unwrap_or_default();
            writeln!(
                out,
                "{marker} Step {} · {} {:?}",
                row["step"],
                kind.escape_debug(),
                preview
            )?;
        }
        writeln!(
            out,
            "Replay keys: Up/Down select, Enter detail, N/P next/previous page, A All, R Recent, Q/Esc/Ctrl+C exit."
        )
    })()
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detail_back_does_not_reuse_forward_cursor() {
        let mut query = ReplayQuery {
            view: ReplayView::All,
            revision: Some("rev".into()),
            step: Some(19),
            cursor: None,
        };
        let mut pages = PreviousPages::default();
        assert!(pages.move_to(Key::Next, &mut query, &json!({"nextCursor": "rev:all:19:1:0"})));
        assert_eq!(query.cursor.as_deref(), Some("rev:all:19:1:0"));
        assert!(!pages.move_to(Key::Next, &mut query, &json!({"nextCursor": null})));
        assert!(pages.move_to(Key::Previous, &mut query, &Value::Null));
        assert_eq!(
            query,
            ReplayQuery {
                view: ReplayView::All,
                revision: Some("rev".into()),
                step: Some(19),
                cursor: None
            }
        );
    }

    #[test]
    fn characterless_arrows_and_abort_are_not_ignored() {
        assert_eq!(map_key(0x26, None), Some(Key::Up));
        assert_eq!(map_key(0x28, None), Some(Key::Down));
        assert_eq!(map_key(0x43, Some('\x03')), Some(Key::Exit));
        assert_eq!(map_key(0x1b, Some('\x1b')), Some(Key::Back));
    }
}
