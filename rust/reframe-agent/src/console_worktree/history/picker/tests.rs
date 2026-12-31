use super::{choice, normalized_uuid, Choice, PAGE};
use crate::console_worktree::history::{archived_list, resume_selection};
use reframe_agent::workspace_history::HistoryScope;
use uuid::Uuid;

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
