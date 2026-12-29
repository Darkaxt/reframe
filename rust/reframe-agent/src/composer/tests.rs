use super::*;
use serde_json::json;

fn ready_response(items: Value) -> Value {
    json!({"kind": "mcp_prepared", "state": "ready", "items": items})
}

fn sample_items() -> Value {
    json!([
        {"kind":"mcp_resource","server":"docs","uri":"doc://alpha","insert":"@docs:doc://alpha ","label":"docs:doc://alpha","description":"Alpha guide","score":0.0},
        {"kind":"mcp_resource","server":"docs","uri":"doc://beta","insert":"@docs:doc://beta ","label":"docs:doc://beta","description":"Beta notes","score":1.0}
    ])
}

fn type_str(editor: &mut Editor, text: &str, query_fn: &mut dyn FnMut(&str) -> Value) {
    for ch in text.chars() {
        assert_eq!(editor.handle_key(Key::Char(ch), query_fn), Action::Continue);
    }
}

#[test]
fn unicode_editing_and_cursor_navigation() {
    let mut editor = Editor::default();
    let mut none = |_: &str| json!({"kind":"mcp_prepared","state":"none","items":[]});
    type_str(&mut editor, "héllo 🚀", &mut none);
    assert_eq!(editor.buf, "héllo 🚀");
    editor.handle_key(Key::Left, &mut none);
    editor.handle_key(Key::Backspace, &mut none);
    editor.handle_key(Key::Char('-'), &mut none);
    assert_eq!(editor.buf, "héllo-🚀");
    editor.handle_key(Key::Home, &mut none);
    editor.handle_key(Key::Delete, &mut none);
    editor.handle_key(Key::End, &mut none);
    assert_eq!(
        editor.handle_key(Key::Enter, &mut none),
        Action::Submit("éllo-🚀".into())
    );
}

#[test]
fn at_token_detection_aligns_with_engine_quotes_and_apostrophes() {
    assert_eq!(active_at_token("@doc", 4), Some((0, 4, "doc")));
    assert_eq!(active_at_token("read @docs:a", 12), Some((5, 12, "docs:a")));
    assert_eq!(active_at_token("don't @doc", 10), Some((6, 10, "doc")));
    assert_eq!(active_at_token("foo@bar", 7), None);
    assert_eq!(active_at_token("\"@docs:a", 8), None);
    assert_eq!(active_at_token("@\"C:\\foo", 8), None);
    assert_eq!(active_at_token("\"ok\" @docs", 10), Some((5, 10, "docs")));
    // Mid-token cursor returns full token span [6..14] and prefix query "doc".
    assert_eq!(active_at_token("check @doctail next", 10), Some((6, 14, "doc")));
}

#[test]
fn accepting_mid_token_replaces_entire_token_without_corrupting_suffix() {
    let mut editor = Editor::default();
    let mut query_fn = |_: &str| ready_response(sample_items());
    type_str(&mut editor, "check @doc:old_uri next", &mut query_fn);
    // Move cursor to right after "@doc" (index 10).
    editor.cursor = 10;
    editor.refresh_menu(&mut query_fn);
    assert!(editor.menu.is_some());
    assert_eq!(editor.handle_key(Key::Tab, &mut query_fn), Action::Continue);
    assert_eq!(editor.buf, "check @docs:doc://alpha next");
}

#[test]
fn suggestions_navigate_and_insert_without_sending() {
    let mut editor = Editor::default();
    let mut query_fn = |_: &str| ready_response(sample_items());
    type_str(&mut editor, "check @doc", &mut query_fn);
    let menu = editor.menu.as_ref().expect("menu open");
    assert_eq!(menu.items.len(), 2);
    assert_eq!(menu.selected, 0);
    assert_eq!(editor.handle_key(Key::Down, &mut query_fn), Action::Continue);
    assert_eq!(editor.menu.as_ref().unwrap().selected, 1);
    assert_eq!(editor.handle_key(Key::Enter, &mut query_fn), Action::Continue);
    assert!(editor.menu.is_none());
    assert_eq!(editor.buf, "check @docs:doc://beta ");
    assert_eq!(
        editor.handle_key(Key::Enter, &mut query_fn),
        Action::Submit("check @docs:doc://beta ".into())
    );
}

#[test]
fn tab_inserts_and_escape_dismisses_without_cancelling() {
    let mut editor = Editor::default();
    let mut query_fn = |_: &str| ready_response(sample_items());
    type_str(&mut editor, "@doc", &mut query_fn);
    assert!(editor.menu.is_some());
    assert_eq!(editor.handle_key(Key::Escape, &mut query_fn), Action::Continue);
    assert!(editor.menu.is_none());
    assert_eq!(editor.buf, "@doc");
    type_str(&mut editor, "s", &mut query_fn);
    assert!(editor.menu.is_none());
    type_str(&mut editor, " @", &mut query_fn);
    assert!(editor.menu.is_some());
    assert_eq!(editor.handle_key(Key::Tab, &mut query_fn), Action::Continue);
    assert_eq!(editor.buf, "@docs @docs:doc://alpha ");
}

#[test]
fn stale_or_disconnected_selection_is_rejected_on_insert() {
    let mut editor = Editor::default();
    let mut state = "ready";
    let mut query_fn = |_: &str| {
        if state == "ready" {
            ready_response(sample_items())
        } else {
            json!({"kind":"mcp_prepared","state":"changed","items":[],"text":"The prepared MCP resource list changed. /mcp prepare lists it again."})
        }
    };
    type_str(&mut editor, "@doc", &mut query_fn);
    assert!(editor.menu.is_some());
    state = "changed";
    assert_eq!(editor.handle_key(Key::Enter, &mut query_fn), Action::Continue);
    assert_eq!(editor.buf, "@doc");
    assert!(editor.notice.as_deref().unwrap_or_default().contains("changed"));
}

#[test]
fn an_empty_match_is_said_until_the_query_changes_and_never_captures_enter() {
    let mut editor = Editor::default();
    // The engine sends its general text with every ready response.
    let mut query_fn = |query: &str| {
        let items = if query == "zz" { json!([]) } else { sample_items() };
        json!({"kind":"mcp_prepared","state":"ready","items":items,"failedServers":["bad"],
            "text":"Prepared for your next message: 2 MCP resources of 1 servers. Type @ to choose one."})
    };
    type_str(&mut editor, "@zz", &mut query_fn);
    assert!(editor.menu.is_none());
    assert_eq!(editor.notice.as_deref(), Some("No matching MCP resources; failed: bad"));
    // A query that matches replaces it with the menu.
    editor.handle_key(Key::Backspace, &mut query_fn);
    assert!(editor.menu.is_some() && editor.notice.is_none());
    // Leaving the token clears it.
    type_str(&mut editor, "z", &mut query_fn);
    assert!(editor.notice.is_some());
    type_str(&mut editor, " ", &mut query_fn);
    assert!(editor.notice.is_none());
    // Enter submits the unmatched text.
    editor.handle_key(Key::Backspace, &mut query_fn);
    assert!(editor.menu.is_none() && editor.notice.is_some());
    assert_eq!(
        editor.handle_key(Key::Enter, &mut query_fn),
        Action::Submit("@zz".into())
    );
    assert!(editor.notice.is_none());
}

#[test]
fn an_unprepared_mention_shows_no_empty_match() {
    let mut editor = Editor::default();
    let mut none = |_: &str| json!({"kind":"mcp_prepared","state":"none","items":[]});
    type_str(&mut editor, "@zz", &mut none);
    assert!(editor.menu.is_none() && editor.notice.is_none());
}

#[test]
fn paste_overflow_rejects_visibly_and_refuses_prefix_submission() {
    let mut editor = Editor::default();
    let mut none = |_: &str| json!({"kind":"mcp_prepared","state":"none","items":[]});
    editor.buf = "a".repeat(MAX_LINE_BYTES);
    editor.cursor = MAX_LINE_BYTES;
    assert_eq!(editor.handle_key(Key::Char('b'), &mut none), Action::Continue);
    assert!(editor.overflowed);
    assert!(editor.notice.as_deref().unwrap_or_default().contains("exceeded"));
    // Trailing Enter from a huge paste must NOT submit the truncated prefix.
    assert_eq!(editor.handle_key(Key::Enter, &mut none), Action::Continue);
    assert_eq!(editor.buf.len(), MAX_LINE_BYTES);
    // Editing clears the overflow lock so the user can recover or cancel.
    assert_eq!(editor.handle_key(Key::Backspace, &mut none), Action::Continue);
    assert!(!editor.overflowed);
}

#[test]
fn decode_key_event_preserves_repeats_surrogates_and_altgr() {
    let mut pending = None;
    let mut out = Vec::new();
    // Repeated key event (wRepeatCount = 3).
    decode_key_event(0x41, b'a' as u16, 0, 3, &mut pending, &mut out);
    assert_eq!(out, vec![Key::Char('a'), Key::Char('a'), Key::Char('a')]);

    // AltGr+C delivering printable 'ć' (U+0107) with LEFT_CTRL | RIGHT_ALT must NOT map to CtrlC.
    out.clear();
    decode_key_event(
        0x43,
        0x0107,
        LEFT_CTRL_PRESSED | RIGHT_ALT_PRESSED,
        1,
        &mut pending,
        &mut out,
    );
    assert_eq!(out, vec![Key::Char('ć')]);

    // AltGr+Q delivering '@' on German keyboard.
    out.clear();
    decode_key_event(
        0x51,
        b'@' as u16,
        LEFT_CTRL_PRESSED | RIGHT_ALT_PRESSED,
        1,
        &mut pending,
        &mut out,
    );
    assert_eq!(out, vec![Key::Char('@')]);

    // Genuine Ctrl+C (no Alt) maps to CtrlC.
    out.clear();
    decode_key_event(0x43, 3, LEFT_CTRL_PRESSED, 1, &mut pending, &mut out);
    assert_eq!(out, vec![Key::CtrlC]);

    // UTF-16 surrogate pair for 🚀 (U+1F680 = 0xD83D 0xDE80).
    out.clear();
    decode_key_event(0, 0xD83D, 0, 1, &mut pending, &mut out);
    assert!(out.is_empty());
    decode_key_event(0, 0xDE80, 0, 1, &mut pending, &mut out);
    assert_eq!(out, vec![Key::Char('🚀')]);
}

#[test]
fn viewport_and_clipping_respect_narrow_console_and_wide_chars() {
    let long_label = format!("docs:{}", "x".repeat(4096));
    let clipped = clip_columns(&long_label, 20);
    let clipped_w: usize = clipped.chars().map(char_display_width).sum();
    assert!(clipped_w <= 20);
    assert!(clipped.ends_with('…'));

    let (line, caret) = prompt_viewport("héllo 🚀 world wide", "héllo 🚀".len(), 12);
    let line_w: usize = line.chars().map(char_display_width).sum();
    assert!(line_w <= 12);
    assert!(caret <= 12);

    assert_eq!(menu_viewport(15, 0, 5), 0..5);
    assert_eq!(menu_viewport(15, 14, 5), 10..15);
    assert_eq!(menu_viewport(15, 7, 5), 5..10);
}

#[test]
fn ctrl_c_cancels_and_ctrl_d_or_z_on_empty_exits() {
    let mut editor = Editor::default();
    let mut none = |_: &str| json!({"kind":"mcp_prepared","state":"none","items":[]});
    type_str(&mut editor, "draft", &mut none);
    assert_eq!(editor.handle_key(Key::CtrlC, &mut none), Action::Cancel);
    assert!(editor.buf.is_empty());
    assert_eq!(editor.handle_key(Key::CtrlD, &mut none), Action::Eof);
    assert_eq!(editor.handle_key(Key::CtrlZ, &mut none), Action::Eof);
}

#[test]
fn status_formatting_guards_terminal_controls() {
    let res = format_status(&json!({
        "kind": "resource_result",
        "tool": "ReadMcpResourceTool",
        "is_error": false,
        "text": "Saved to mcp-result:123\x1b[2J\u{202E}"
    }))
    .unwrap();
    assert!(res.starts_with("[ReadMcpResourceTool] Saved to mcp-result:123"));
    assert!(!res.contains('\x1b'));
    assert!(!res.contains('\u{202E}'));

    let err = format_status(&json!({
        "kind": "resource_result",
        "tool": "ListMcpResourcesTool",
        "is_error": true,
        "text": "failed"
    }))
    .unwrap();
    assert_eq!(err, "[ListMcpResourcesTool error] failed");

    let prep = format_status(&json!({
        "kind": "mcp_prepared",
        "state": "none",
        "text": "A prepared MCP server disconnected."
    }))
    .unwrap();
    assert_eq!(prep, "A prepared MCP server disconnected.");
}
