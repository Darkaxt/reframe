//! Shared workspace history discovery, local worktree reports, and
//! transactional session switching for `/resume` and `/branch` (#402 T16/T18).
//!
//! Adapted from OpenClaude `src/utils/{listSessionsImpl.ts,crossProjectResume.ts,taskReport.ts}`
//! (https://github.com/Twigpine/openclaude @ 2fb88b8f9820f2cb2a3fc3389091feb118ca4e78).
//!
//! Read operations never acquire transcript `.lock` files or worktree leases,
//! and never search outside the caller's trusted session store directory.

mod archive;
mod commands;
mod report;
mod store;
mod switch;
mod timeline;

#[cfg(test)]
mod tests;

use serde_json::Value;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub use archive::{list_archived_sessions, set_session_archived, ArchiveRequest};
pub use commands::{
    parse_history_command, render_replay_row, render_replay_summary, run_history_command, run_history_command_host,
    CommandOutput, HistoryCommand,
};
pub use report::{build_worktree_report, render_worktree_report, ReportFormat, WorktreeReport};
pub use store::{find_session_by_id, list_sessions, plan_handoff, replay_session, select_sessions};
pub use switch::{
    parse_branch_command, prepare_branch_switch, prepare_branch_switch_with_options, prepare_resume_switch,
    prepare_resume_switch_with_options, BranchRequest, PreparedSwitch, SwitchOptions, SAME_CHECKOUT_ADVISORY,
};
pub use timeline::{replay_page, ReplayQuery, ReplayView};

/// Scope for enumerating or looking up sessions in the trusted session store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryScope {
    /// Only sessions whose recorded launch directory matches `current_root`.
    CurrentWorkspace,
    /// Default (T16): `current_root` plus verified sibling worktrees sharing
    /// the same canonical Git common directory.
    #[default]
    VerifiedSiblings,
    /// Explicit all-projects listing from the trusted session store.
    AllProjects,
}

/// Verified relationship between a session's recorded launch directory and the
/// caller's current workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceRelation {
    CurrentWorkspace,
    SiblingWorktree,
    OtherProject,
}

/// Query and pagination options for [`list_sessions`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryFilter {
    pub scope: HistoryScope,
    pub provider: Option<String>,
    pub query: Option<String>,
    pub limit: Option<usize>,
    pub offset: usize,
}

/// Read-only summary of one transcript in the trusted session store.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionSummary {
    pub id: Uuid,
    pub selection_token: String,
    pub transcript_path: PathBuf,
    pub provider: String,
    pub recorded_cwd: PathBuf,
    pub relation: WorkspaceRelation,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub title: Option<String>,
    pub goal: Option<String>,
    pub preview: Option<String>,
    pub message_count: usize,
    pub worktree: Option<Value>,
}

/// Read-only replay of a transcript's active messages and worktree history.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayTranscript {
    pub summary: SessionSummary,
    pub messages: Vec<Value>,
    pub worktree_history: Vec<Value>,
}

/// Explicit destination handoff for selecting a session (T16).
///
/// In `AllProjects` scope, cross-workspace selections never silently change
/// scope or emulate internal identity; they return a `SwitchDirectory` handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffPlan {
    InPlace {
        session_id: Uuid,
        transcript_path: PathBuf,
        recorded_cwd: PathBuf,
    },
    SwitchDirectory {
        session_id: Uuid,
        destination: PathBuf,
        command: String,
        is_same_repo_sibling: bool,
    },
}

/// Validate that a session store directory is an existing absolute directory.
pub(crate) fn validate_store_dir(store_dir: &Path) -> Result<PathBuf, String> {
    if !store_dir.is_absolute() {
        return Err("Session store directory must be an absolute path".into());
    }
    let meta = std::fs::symlink_metadata(store_dir).map_err(|e| format!("Session store directory unavailable: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("Session store must be a real directory".into());
    }
    std::fs::canonicalize(store_dir).map_err(|e| format!("Cannot resolve session store: {e}"))
}

/// Resolve `UUID.jsonl` directly inside `store_dir` without traversal or symlinks.
pub(crate) fn trusted_transcript_path(store_dir: &Path, id: Uuid) -> Result<PathBuf, String> {
    let store = validate_store_dir(store_dir)?;
    let path = store.join(format!("{id}.jsonl"));
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Transcript path must be a regular file".into());
        }
    }
    Ok(path)
}
