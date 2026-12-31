//! Interactive console exit flow for active worktrees (#402 T11, T19).
//! Adapted from OpenClaude `src/commands/exit/exit.tsx` and
//! `src/components/WorktreeExitDialog.tsx` @ 2fb88b8.
//!
//! Never deletes silently on clean; routes all mutations through
//! `Session::turn("/worktree keep|remove [--discard]")` and confirms effective
//! result via `session.status()["worktree"]` before closing.

use super::input::{read_modal_line, ModalInput};
use reframe_agent::{Lifecycle, Session, Ui};
use serde_json::Value;
use std::{
    io::{self, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitOutcome {
    /// Safe to close the console normally.
    Close,
    /// Stay in the current session (user cancelled, or removal failed/rejected).
    Stay,
    /// Input broke or reached EOF during the prompt; close while preserving checkout for recovery.
    ClosePreserve,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitChoice {
    Keep,
    Remove,
    Cancel,
}

/// Format the human-readable worktree exit summary for the foreground prompt.
pub fn format_exit_summary(summary: &Value) -> String {
    let name = summary["name"].as_str().unwrap_or("unnamed");
    let path = summary["path"].as_str().unwrap_or("(unknown path)");
    let branch = summary["branch"].as_str().unwrap_or("(no branch)");
    let backend = summary["backend"].as_str().unwrap_or("unknown");
    let return_to = summary["returnTo"].as_str().unwrap_or("(original directory)");
    let state = summary["state"].as_str().unwrap_or("unknown");

    let mut lines = vec![
        format!("Active worktree: {name} ({backend})"),
        format!("  Path:      {path}"),
        format!("  Branch:    {branch}"),
        format!("  Return to: {return_to}"),
    ];

    match state {
        "clean" => {
            lines.push(
                "  Status:    clean (no tracked/untracked changes detected; ignored files may still exist)".into(),
            );
        }
        "changed" => {
            let files = summary["files"].as_u64();
            let ignored = summary["ignored"].as_u64().unwrap_or(0);
            let commits = summary["commits"].as_u64();
            let mut parts = Vec::new();
            if let Some(f) = files {
                if f > 0 {
                    parts.push(format!("{f} changed file(s)"));
                }
            }
            if let Some(c) = commits {
                if c > 0 {
                    parts.push(format!("{c} commit(s) ahead"));
                }
            }
            if ignored > 0 {
                parts.push(format!("{ignored} ignored file(s)"));
            }
            let desc = if parts.is_empty() {
                "changes present".into()
            } else {
                parts.join(", ")
            };
            lines.push(format!("  Status:    changed ({desc})"));
        }
        _ => {
            lines.push("  Status:    unknown (treated as potentially containing unsaved work)".into());
        }
    }

    if let Some(bg) = summary["backgroundCommands"].as_u64().filter(|&n| n > 0) {
        lines.push(format!("  Background commands still running in worktree: {bg}"));
    }
    if let Some(reason) = summary["reason"].as_str().filter(|r| !r.is_empty()) {
        lines.push(format!("  Note:      {reason}"));
    }
    lines.join("\n")
}

/// Parse the user's choice from the exit menu. Empty/Enter defaults to Keep.
pub fn parse_exit_choice(input: &str, can_remove: bool) -> Result<ExitChoice, String> {
    let trimmed = input.trim();
    if trimmed.contains('\x1b')
        || trimmed.eq_ignore_ascii_case("cancel")
        || trimmed.eq_ignore_ascii_case("c")
        || trimmed == "3"
    {
        return Ok(ExitChoice::Cancel);
    }
    if trimmed.is_empty() || trimmed == "1" || trimmed.eq_ignore_ascii_case("keep") || trimmed.eq_ignore_ascii_case("k")
    {
        return Ok(ExitChoice::Keep);
    }
    if trimmed == "2" || trimmed.eq_ignore_ascii_case("remove") || trimmed.eq_ignore_ascii_case("r") {
        if !can_remove {
            return Err("Removal is currently blocked; choose Keep or Cancel.".into());
        }
        return Ok(ExitChoice::Remove);
    }
    Err("Enter 1 (Keep), 2 (Remove), or 3 (Cancel).".into())
}

/// Exact consent phrase required before dispatching `/worktree remove`.
pub fn required_remove_phrase(discard_required: bool) -> &'static str {
    if discard_required {
        "discard"
    } else {
        "remove"
    }
}

/// Run the interactive foreground exit flow when the user requests `/exit`, `/quit`,
/// or idle double Ctrl+C/Ctrl+D.
pub fn handle_interactive_exit(
    lifecycle: &mut Lifecycle,
    session: &mut Session,
    config: Option<&Path>,
    ui: &mut dyn Ui,
) -> ExitOutcome {
    if !ui.interactive() {
        return ExitOutcome::ClosePreserve;
    }
    let summary = session.worktree_exit_summary();
    if summary["active"] != true {
        return ExitOutcome::Close;
    }

    let can_remove = summary["canRemove"] == true;
    let discard_required = summary["discardRequired"] != false;

    eprintln!("\n{}", format_exit_summary(&summary));
    eprintln!("\nChoose how to leave this worktree:");
    eprintln!("  1. Keep worktree on disk and exit (default)");
    if can_remove {
        eprintln!("  2. Remove worktree (and owned Git branch if eligible)");
    } else {
        eprintln!("  2. Remove (unavailable — see note above)");
    }
    eprintln!("  3. Cancel and return to this session");
    eprint!("Choice [1]: ");
    let _ = io::stderr().flush();

    let line = match read_modal_line(ui.interactive()) {
        Ok(ModalInput::Line(l)) => l,
        Ok(ModalInput::Escape) => {
            eprintln!("Exit cancelled; staying in the current session.");
            return ExitOutcome::Stay;
        }
        Ok(ModalInput::Eof) | Err(_) => {
            eprintln!("\nInput ended; preserving worktree for recovery.");
            return ExitOutcome::ClosePreserve;
        }
    };

    let choice = match parse_exit_choice(&line, can_remove) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitOutcome::Stay;
        }
    };

    match choice {
        ExitChoice::Cancel => {
            eprintln!("Exit cancelled; staying in the current session.");
            ExitOutcome::Stay
        }
        ExitChoice::Keep => dispatch_exit_action(lifecycle, session, config, ui, "/worktree keep"),
        ExitChoice::Remove => {
            let phrase = required_remove_phrase(discard_required);
            let path = summary["path"].as_str().unwrap_or("(unknown path)");
            let branch = summary["branch"].as_str().unwrap_or("(no branch)");
            eprintln!("\nWARNING: Removing worktree {path} (branch: {branch}) cannot be undone.");
            if discard_required {
                eprintln!("Uncommitted and ignored files will be permanently lost on successful removal, and unmerged commits can be lost if the branch is deleted.");
            } else {
                eprintln!("Any ignored files or external changes inside this directory will also be deleted.");
            }
            eprint!("Type '{phrase}' to confirm removal, or anything else to cancel: ");
            let _ = io::stderr().flush();

            let confirm = match read_modal_line(ui.interactive()) {
                Ok(ModalInput::Line(l)) => l,
                Ok(ModalInput::Escape) => {
                    eprintln!("Removal cancelled; staying in the current session.");
                    return ExitOutcome::Stay;
                }
                Ok(ModalInput::Eof) | Err(_) => {
                    eprintln!("\nInput ended; preserving worktree for recovery.");
                    return ExitOutcome::ClosePreserve;
                }
            };
            if confirm.trim() != phrase {
                eprintln!("Removal not confirmed; staying in the current session.");
                return ExitOutcome::Stay;
            }
            let cmd = if discard_required {
                "/worktree remove --discard"
            } else {
                "/worktree remove"
            };
            dispatch_exit_action(lifecycle, session, config, ui, cmd)
        }
    }
}

fn dispatch_exit_action(
    lifecycle: &mut Lifecycle,
    session: &mut Session,
    config: Option<&Path>,
    ui: &mut dyn Ui,
    command: &str,
) -> ExitOutcome {
    if let Err(e) = lifecycle.console_input(session, config, command, &mut Default::default(), ui) {
        eprintln!("\nWorktree exit failed: {e}");
        eprintln!("Staying in the current session; inspect worktree and branch state before retrying.");
        return ExitOutcome::Stay;
    }
    let after = session.status();
    let state = after["worktree"]["state"].as_str().unwrap_or("unknown");
    if state != "none" {
        eprintln!(
            "\nWorktree did not reach clean exited state after {command} (state: {state}); staying in the current session. Inspect worktree and branch state before retrying."
        );
        return ExitOutcome::Stay;
    }
    ExitOutcome::Close
}
