//! Read-only terminal replay controls, adapted from OpenClaude's ReplayTimeline
//! (https://github.com/Twigpine/openclaude @ 2fb88b8).

use super::{picker::read_console_key, HistoryOutcome, SwitchContext};
use reframe_agent::workspace_history::{
    render_replay_row, render_replay_summary, replay_page, HistoryScope, ReplayQuery, ReplayView,
};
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
        draw_timeline(&mut io::stderr().lock(), &page, rows, selected, previous.0.len() + 1)
            .map_err(|error| error.to_string())?;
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

fn draw_timeline(
    out: &mut impl Write,
    page: &Value,
    rows: &[Value],
    selected: usize,
    page_number: usize,
) -> io::Result<()> {
    const VISIBLE: usize = 8;
    let start = (selected / VISIBLE) * VISIBLE;
    writeln!(
        out,
        "\nReplay {} {:?} [{}] · page {page_number}",
        page["session"]["id"].as_str().unwrap_or_default().escape_debug(),
        page["session"]["title"].as_str().unwrap_or("Untitled"),
        page["view"].as_str().unwrap_or_default().escape_debug()
    )?;
    write!(out, "{}", render_replay_summary(&page["summary"]))?;
    for (i, row) in rows.iter().enumerate().skip(start).take(VISIBLE) {
        let is_selected = i == selected;
        let marker = if is_selected { '>' } else { ' ' };
        write!(out, "{marker} {}", render_replay_row(row, is_selected))?;
    }
    writeln!(
        out,
        "Replay keys: Up/Down select, Enter detail, N/P next/previous page, A All, R Recent, Q/Esc/Ctrl+C exit."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selecting_repeated_writes_shows_only_the_selected_result_and_files() {
        // Same failed/successful Write pair as workspace_history/timeline/tests.rs,
        // with terminal controls in the result and file previews.
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut file = std::fs::File::create(root.path().join(format!("{id}.jsonl"))).unwrap();
        let call = |id| {
            json!({"role":"assistant","content":[{"type":"tool_use","name":"Write","id":id,
                "input":{"file_path":"example.txt","content":"fixture"}}]})
        };
        let messages = [
            call("first"),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"first",
                "content":"did not write\n\x1b","is_error":true}]}),
            call("second"),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"second","content":"written",
                "is_error":false,"filesModified":["example.txt", "example\u{9b}.txt"],"durationMs":25}]}),
            json!({"role":"assistant","content":[{"type":"retry","retryType":"network","attempt":1,
                "maxRetries":3,"reason":"offline","retryDelayMs":50}]}),
        ];
        let mut parent = None;
        for message in messages {
            let uuid = Uuid::new_v4().to_string();
            let row = json!({"sessionId":id.to_string(),"uuid":uuid,"parentUuid":parent,"agentProvider":"chatgpt",
                "cwd":root.path(),"type":message["role"],"message":message});
            writeln!(file, "{row}").unwrap();
            parent = Some(uuid);
        }
        drop(file);
        let page = replay_page(
            root.path(),
            root.path(),
            id,
            HistoryScope::CurrentWorkspace,
            &ReplayQuery {
                view: ReplayView::All,
                ..Default::default()
            },
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let rows = page["steps"].as_array().unwrap();
        let render = |selected| {
            let mut out = Vec::new();
            draw_timeline(&mut out, &page, rows, selected, 1).unwrap();
            String::from_utf8(out).unwrap()
        };
        let first = render(0);
        assert!(first.contains(r#"> Step 1 · tool "Write" "example.txt" · error · unknown · result "did not write\n\u{1b}" · modified files unknown"#));
        assert!(first.contains(r#"  Step 2 · tool "Write" "example.txt" · success · 25 ms · repeat 2"#));
        assert!(!first.contains(r#"result "written""#));
        assert!(first.contains(r#"Step 3 · retry "network" 1/3 · "offline" · delay 50 ms"#));
        assert!(first.contains("Enter detail"));
        let second = render(1);
        assert!(second.contains(r#"> Step 2 · tool "Write" "example.txt" · success · 25 ms · repeat 2 · result "written" · files ["example.txt", "example\u{9b}.txt"]"#));
        assert!(!second.contains("did not write"));
        assert!(!first.contains('\x1b'));
        assert!(!second.contains('\u{9b}'));
    }

    #[test]
    fn selected_permission_retry_shows_recorded_commands_beyond_reason_preview() {
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let long = format!("Read({}TAIL)", "界".repeat(170));
        let second = "Read(second\n\x1b\u{9b}.txt)";
        let reason = format!("Allowed {long}, {second}");
        let commands = [
            long.as_str(),
            second,
            "Read(third.txt)",
            "Read(fourth.txt)",
            "Read(omitted.txt)",
        ];
        let retry = json!({"type":"retry","retryType":"permission","reason":reason,"commands":commands});
        let row = json!({"sessionId":id.to_string(),"uuid":Uuid::new_v4().to_string(),"parentUuid":null,
            "agentProvider":"chatgpt","cwd":root.path(),"type":"assistant",
            "message":{"role":"assistant","content":[{"type":"text","text":"Preparing"},retry]}});
        std::fs::write(root.path().join(format!("{id}.jsonl")), format!("{row}\n")).unwrap();
        let query = ReplayQuery {
            view: ReplayView::All,
            ..Default::default()
        };
        let load = |query: &ReplayQuery| {
            replay_page(
                root.path(),
                root.path(),
                id,
                HistoryScope::CurrentWorkspace,
                query,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap()
        };
        let page = load(&query);
        let rows = page["steps"].as_array().unwrap();
        assert!(!rows[1]["preview"].as_str().unwrap().contains("second"));
        let render = |selected| {
            let mut out = Vec::new();
            draw_timeline(&mut out, &page, rows, selected, 1).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert!(!render(0).contains("second"));
        let selected = render(1);
        assert!(selected.contains(r#"> Step 2 · retry "permission""#));
        assert!(selected.contains(&format!("commands [\"Read({}…\"", "界".repeat(155))));
        assert!(selected.contains(r#""Read(second\n\u{1b}\u{9b}.txt)""#));
        assert!(!selected.contains('\x1b'));
        assert!(!selected.contains('\u{9b}'));
        assert!(selected.contains("fourth.txt"));
        assert!(!selected.contains("TAIL"));
        assert!(!selected.contains("omitted.txt"));
        assert!(selected.contains("preview truncated"));

        let detail = load(&ReplayQuery {
            step: Some(2),
            revision: Some(page["revision"].as_str().unwrap().to_owned()),
            ..query
        });
        let body: Value = serde_json::from_str(detail["detail"]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["commands"], json!(commands));
    }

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
