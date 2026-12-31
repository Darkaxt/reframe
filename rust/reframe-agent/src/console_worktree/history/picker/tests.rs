use super::{choice, normalized_uuid, row_details, Choice, PAGE};
use crate::console_worktree::history::{archived_list, resume_selection};
use reframe_agent::workspace_history::{HistoryScope, SessionSummary, WorkspaceRelation};
use uuid::Uuid;

#[test]
fn unnamed_row_shows_bounded_prompt_time_and_count_without_terminal_controls() {
    let row = SessionSummary {
        id: Uuid::nil(),
        selection_token: String::new(),
        transcript_path: "sessions/example.jsonl".into(),
        provider: "chatgpt".into(),
        recorded_cwd: "sample".into(),
        relation: WorkspaceRelation::CurrentWorkspace,
        created_at: None,
        updated_at: Some("2026-12-31T14:00:00Z".into()),
        title: None,
        goal: None,
        preview: Some(format!("Review deployment\n\x1b[31m{}beyond-bound", "é".repeat(100))),
        message_count: 7,
        worktree: None,
    };
    let details = row_details(&row);
    for identifying_data in [
        "Review deployment",
        "2026-12-31T14:00:00Z",
        "7 messages",
        "00000000-0000-0000-0000-000000000000",
        "current",
        "sample",
    ] {
        assert!(details.contains(identifying_data));
    }
    assert!(!details.contains("beyond-bound"));
    assert!(!details.chars().any(char::is_control));
}

#[test]
fn picker_navigation_excludes_lookahead_and_ignores_enter() {
    assert_eq!(choice(Some('n'), PAGE + 1, 0), Choice::Page(PAGE));
    assert_eq!(choice(Some('n'), PAGE, 0), Choice::Ignore);
    assert_eq!(choice(Some('p'), 2, PAGE), Choice::Page(0));
    assert_eq!(choice(Some('3'), 2, PAGE), Choice::Ignore);
    assert_eq!(choice(Some('2'), 2, PAGE), Choice::Select(1));
    assert_eq!(choice(Some('\r'), 2, PAGE), Choice::Ignore);
    for key in [None, Some('\x1b'), Some('\x03'), Some('\x04'), Some('\x1a')] {
        assert_eq!(choice(key, PAGE, 0), Choice::Cancel);
    }
}

#[test]
fn resume_scope_and_quoted_titles_use_shared_selector_syntax() {
    assert_eq!(resume_selection("--all"), Ok((None, HistoryScope::AllProjects)));
    assert_eq!(
        resume_selection("\"Design review\" --current"),
        Ok((Some("Design review".into()), HistoryScope::CurrentWorkspace))
    );
    assert!(resume_selection("--steps all").is_err());
    let id = Uuid::new_v4();
    assert_eq!(normalized_uuid(&format!("{id}.jsonl")), Some(id));
    assert_eq!(normalized_uuid("Review.jsonl"), None);
}

#[test]
fn archived_selector_flag_does_not_consume_free_text_query() {
    assert_eq!(archived_list("--archived --all"), (true, "--all"));
    assert_eq!(archived_list("--archived"), (true, ""));
    assert_eq!(
        archived_list("--query \"--archived\""),
        (false, "--query \"--archived\"")
    );
}
