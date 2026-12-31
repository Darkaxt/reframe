use super::{
    exit::{format_exit_summary, parse_exit_choice, required_remove_phrase, ExitChoice},
    history::parse_resume_args,
    ide::{parse_selection, validate_trusted_executable},
    input::IdleExitTracker,
    is_exit_command, status_hint,
};
use reframe_agent::workspace_history::HistoryScope;
use serde_json::json;
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[test]
fn exit_command_recognizes_both_aliases() {
    assert!(is_exit_command("/exit"));
    assert!(is_exit_command("  /quit  "));
    assert!(!is_exit_command("/exit now"));
    assert!(!is_exit_command("exit"));
}

#[test]
fn exit_choice_defaults_to_keep_and_respects_can_remove() {
    assert_eq!(parse_exit_choice("", false), Ok(ExitChoice::Keep));
    assert_eq!(parse_exit_choice("1", false), Ok(ExitChoice::Keep));
    assert_eq!(parse_exit_choice("keep", false), Ok(ExitChoice::Keep));
    assert_eq!(parse_exit_choice("3", false), Ok(ExitChoice::Cancel));
    assert_eq!(parse_exit_choice("\x1b", false), Ok(ExitChoice::Cancel));
    assert!(parse_exit_choice("2", false).is_err());
    assert_eq!(parse_exit_choice("2", true), Ok(ExitChoice::Remove));
    assert_eq!(required_remove_phrase(false), "remove");
    assert_eq!(required_remove_phrase(true), "discard");
}

#[test]
fn exit_summary_never_treats_unknown_as_clean() {
    let summary = json!({
        "active": true,
        "state": "unknown",
        "canRemove": false,
        "discardRequired": true,
        "name": "feat-x",
        "path": "D:\\repo\\.openclaude\\worktrees\\feat-x",
        "branch": "worktree-feat-x",
        "backend": "git",
        "returnTo": "D:\\repo",
        "files": null,
        "ignored": null,
        "commits": null,
        "backgroundCommands": 1,
        "reason": "Git status is unknown"
    });
    let text = format_exit_summary(&summary);
    assert!(text.contains("unknown"));
    assert!(text.contains("Background commands still running in worktree: 1"));
    assert!(text.contains("Git status is unknown"));
}

#[test]
fn idle_double_press_requires_second_press_within_window() {
    let mut tracker = IdleExitTracker::default();
    let t0 = Instant::now();
    assert!(!tracker.record_press(t0));
    assert!(tracker.record_press(t0 + Duration::from_millis(500)));
    assert!(!tracker.record_press(t0 + Duration::from_secs(5)));
}

#[test]
fn parse_resume_defaults_to_verified_siblings() {
    let id = Uuid::new_v4();
    let (parsed, scope) = parse_resume_args(&format!("{id}")).unwrap();
    assert_eq!(parsed, id);
    assert_eq!(scope, HistoryScope::VerifiedSiblings);

    let (parsed_all, scope_all) = parse_resume_args(&format!("{id}.jsonl --all")).unwrap();
    assert_eq!(parsed_all, id);
    assert_eq!(scope_all, HistoryScope::AllProjects);
    assert!(parse_resume_args("--all").is_err());
}

#[test]
fn ide_selection_and_trusted_root_validation() {
    assert_eq!(parse_selection("", 3), Ok(None));
    assert_eq!(parse_selection("cancel", 3), Ok(None));
    assert_eq!(parse_selection("\x1b", 3), Ok(None));
    assert_eq!(parse_selection("2", 3), Ok(Some(1)));
    assert!(parse_selection("0", 3).is_err());
    assert!(parse_selection("4", 3).is_err());

    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let good = root.path().join("Code.exe");
    let bad_ext = root.path().join("Code.cmd");
    let outside = other.path().join("Code.exe");
    fs::write(&good, b"").unwrap();
    fs::write(&bad_ext, b"").unwrap();
    fs::write(&outside, b"").unwrap();

    assert!(validate_trusted_executable(&good, root.path()).is_some());
    assert!(validate_trusted_executable(&bad_ext, root.path()).is_none());
    assert!(validate_trusted_executable(&outside, root.path()).is_none());
    assert!(validate_trusted_executable(Path::new("relative.exe"), root.path()).is_none());
}

#[test]
fn status_hint_formats_active_worktree() {
    let status = json!({
        "worktree": {
            "state": "active",
            "name": "w1",
            "branchState": "attached",
            "branch": "worktree-w1",
            "path": "D:\\repo\\.openclaude\\worktrees\\w1"
        }
    });
    assert!(status_hint(&status).unwrap().contains("worktree: w1"));
}

#[test]
fn branch_state_distinguishes_unreadable_head_from_detachment() {
    for (state, branch, expected) in [
        ("attached", Some("feature"), "feature"),
        ("detached", None, "detached HEAD"),
        ("unknown", None, "unknown"),
        ("unknown", Some("stale"), "unknown"),
    ] {
        let summary = json!({"state": "active", "name": "w1", "branchState": state, "branch": branch});
        let exit = format_exit_summary(&summary);
        assert!(exit.lines().any(|line| line == format!("  Branch:    {expected}")));
        let hint = status_hint(&json!({"worktree": summary})).unwrap();
        assert!(hint.contains(&format!(" · {expected} · ")));
    }
}
