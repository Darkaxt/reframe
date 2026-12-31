//! Independent Git backend for session worktrees (#402).
//! Adapted from OpenClaude `src/utils/worktree.ts` (commit 2fb88b8) for native
//! Windows safety: cross-process common-Git locking, Windows file identity,
//! reparse-point guards, non-interactive Git, CAS branch deletion, and retained
//! partial-failure reporting.

mod identity;
mod lock;
mod repo;
mod setup;
mod slug;

#[cfg(test)]
mod tests;

pub(super) use crate::process::worktree::ScopedGitConfig;
pub(super) use identity::{file_identity, guard_no_reparse_ancestors, is_reparse_point, FileIdentity};
pub(super) use repo::{resolve_main_repo, MainRepoInfo};
pub(super) use setup::SetupReport;
pub(super) use slug::{validate_slug, ValidatedSlug};

use crate::process::worktree::{git_path_arg, run_git};
use lock::CommonGitLock;
use repo::{
    branch_checked_out_elsewhere, build_creation_failure_message, detect_default_branch, has_origin_remote,
    inspect_worktree_status, ref_commit, resolve_worktree_git_dir, rev_parse_commit, GIT_MUTATION_TIMEOUT,
    GIT_OUTPUT_LIMIT, GIT_QUERY_TIMEOUT,
};
use serde_json::Value;
use slug::{worktree_path_for, worktrees_dir};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GitWorktreeConfig {
    pub(super) long_paths: bool,
    pub(super) sparse_paths: Vec<String>,
    pub(super) symlink_directories: Vec<String>,
    pub(super) copy_local_settings: bool,
    pub(super) configure_hooks_path: bool,
    pub(super) copy_worktree_include: bool,
    pub(super) allow_network_fetch: bool,
}

impl Default for GitWorktreeConfig {
    fn default() -> Self {
        Self {
            long_paths: true,
            sparse_paths: Vec::new(),
            symlink_directories: Vec::new(),
            copy_local_settings: true,
            configure_hooks_path: true,
            copy_worktree_include: true,
            allow_network_fetch: false,
        }
    }
}

impl GitWorktreeConfig {
    /// Parses worktree settings from a `serde_json::Value` (supports both
    /// `autoConfigureLongPaths` and legacy `enableGitLongPaths`, T5).
    pub(super) fn from_settings_value(v: &Value) -> Self {
        let mut cfg = Self::default();
        let wt = v.get("worktree").unwrap_or(v);
        if let Some(b) = wt
            .get("autoConfigureLongPaths")
            .and_then(Value::as_bool)
            .or_else(|| wt.get("enableGitLongPaths").and_then(Value::as_bool))
        {
            cfg.long_paths = b;
        }
        if let Some(arr) = wt.get("sparsePaths").and_then(Value::as_array) {
            cfg.sparse_paths = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
        }
        if let Some(arr) = wt.get("symlinkDirectories").and_then(Value::as_array) {
            cfg.symlink_directories = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
        }
        cfg
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PartialFailure {
    pub(super) stage: String,
    pub(super) message: String,
    pub(super) retained_path: Option<PathBuf>,
    pub(super) retained_branch: Option<String>,
    pub(super) recovery_hint: String,
}

#[derive(Clone, Debug)]
pub(super) struct CreatePlan {
    pub(super) slug: ValidatedSlug,
    pub(super) repo: MainRepoInfo,
    pub(super) destination: PathBuf,
    pub(super) branch: String,
    pub(super) base_ref: String,
    pub(super) base_commit: Option<String>,
    pub(super) network_fetch_required: bool,
    pub(super) local_fallback_used: bool,
    pub(super) setup_effects: Vec<String>,
}

#[derive(Clone, Debug)]
pub(super) struct CreateOutcome {
    pub(super) worktree_path: PathBuf,
    pub(super) worktree_identity: FileIdentity,
    pub(super) git_dir: PathBuf,
    pub(super) git_identity: FileIdentity,
    pub(super) branch: String,
    pub(super) head_commit: String,
    pub(super) base_ref: String,
    pub(super) local_fallback_used: bool,
    pub(super) scoped_git: ScopedGitConfig,
    pub(super) setup: SetupReport,
    pub(super) partial_failure: Option<PartialFailure>,
}

#[derive(Clone, Debug)]
pub(super) struct ResumeCheck {
    pub(super) valid: bool,
    pub(super) worktree_path: PathBuf,
    pub(super) worktree_identity: Option<FileIdentity>,
    pub(super) git_dir: Option<PathBuf>,
    pub(super) git_identity: Option<FileIdentity>,
    pub(super) head_commit: Option<String>,
    pub(super) branch: Option<String>,
    pub(super) scoped_git: Option<ScopedGitConfig>,
    pub(super) reason: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct RemovePlan {
    pub(super) worktree_path: PathBuf,
    pub(super) worktree_identity: FileIdentity,
    pub(super) git_dir: PathBuf,
    pub(super) git_identity: FileIdentity,
    pub(super) main_root: PathBuf,
    pub(super) main_identity: FileIdentity,
    pub(super) common_git_dir: PathBuf,
    pub(super) common_git_identity: FileIdentity,
    pub(super) branch: Option<String>,
    pub(super) branch_tip: Option<String>,
    pub(super) original_head_commit: Option<String>,
    pub(super) staged_count: usize,
    pub(super) unstaged_count: usize,
    pub(super) untracked_count: usize,
    pub(super) ignored_count: usize,
    pub(super) changed_paths: Vec<String>,
    pub(super) status_fingerprint: String,
    pub(super) commits_ahead: Option<usize>,
    pub(super) status_known: bool,
    pub(super) status_error: Option<String>,
    pub(super) is_dirty_or_ahead: bool,
}

#[derive(Clone, Debug)]
pub(super) struct RemoveOutcome {
    pub(super) worktree_removed: bool,
    pub(super) branch_deleted: bool,
    pub(super) retained_worktree: bool,
    pub(super) retained_branch: Option<String>,
    pub(super) discarded_files: Option<usize>,
    pub(super) discarded_commits: Option<usize>,
    pub(super) partial_failure: Option<PartialFailure>,
    pub(super) warnings: Vec<String>,
}

/// Prepares a worktree creation plan without mutating the repository or hitting
/// the network. Callers present this plan for approval before calling `execute_create`.
pub(super) fn prepare_create(
    cwd: &Path,
    slug: &str,
    explicit_base: Option<&str>,
    config: &GitWorktreeConfig,
    cancel: &AtomicBool,
) -> Result<CreatePlan, String> {
    let validated = validate_slug(slug)?;
    let repo = resolve_main_repo(cwd, cancel)?;
    let destination = worktree_path_for(&repo.main_root, &validated);
    let branch = validated.branch.clone();

    guard_no_reparse_ancestors(&destination, &repo.main_root)?;

    if destination.symlink_metadata().is_ok() {
        return Err(format!(
            "Destination {} already exists; refusing to adopt an existing checkout (use validate_resume for a retained record)",
            destination.display()
        ));
    }

    // Refuse branch collisions up front; never reset an existing branch with `-B`.
    let full_branch_ref = format!("refs/heads/{branch}");
    if ref_commit(&repo.main_root, &full_branch_ref, cancel)?.is_some() {
        return Err(format!(
            "Branch \"{branch}\" already exists; refusing to overwrite or reset an existing branch"
        ));
    }

    let (base_ref, base_commit, network_fetch_required, local_fallback_used) = if let Some(explicit) = explicit_base {
        let sha = rev_parse_commit(&repo.main_root, explicit, cancel)?;
        (explicit.to_owned(), Some(sha), false, false)
    } else {
        let default_branch = detect_default_branch(&repo.main_root, cancel)?;
        let origin_full = format!("refs/remotes/origin/{default_branch}");
        if let Some(sha) = ref_commit(&repo.main_root, &origin_full, cancel)? {
            (format!("origin/{default_branch}"), Some(sha), false, false)
        } else if config.allow_network_fetch && has_origin_remote(&repo.main_root, cancel)? {
            (format!("origin/{default_branch}"), None, true, false)
        } else {
            let sha = rev_parse_commit(&repo.main_root, "HEAD", cancel)?;
            ("HEAD".to_owned(), Some(sha), false, true)
        }
    };

    let setup_effects = setup::describe_setup_effects(&repo.main_root, config);

    Ok(CreatePlan {
        slug: validated,
        repo,
        destination,
        branch,
        base_ref,
        base_commit,
        network_fetch_required,
        local_fallback_used,
        setup_effects,
    })
}

/// Executes an approved `CreatePlan` under the cross-process common Git mutation lock.
/// Refuses to adopt an existing destination path; callers use `validate_resume` on a
/// prior retained record instead.
pub(super) fn execute_create(
    plan: &CreatePlan,
    config: &GitWorktreeConfig,
    cancel: &AtomicBool,
) -> Result<CreateOutcome, String> {
    let _lock = CommonGitLock::acquire(&plan.repo.common_git_dir)?;
    guard_no_reparse_ancestors(&plan.destination, &plan.repo.main_root)?;

    // Revalidate canonical main and common Git identities after approval.
    let current_main_id = file_identity(&plan.repo.main_root)?;
    let current_common_id = file_identity(&plan.repo.common_git_dir)?;
    if !current_main_id.same_object(&plan.repo.main_identity)
        || !current_common_id.same_object(&plan.repo.common_git_identity)
    {
        return Err("Refusing creation: repository root or common Git directory changed after approval".into());
    }

    if plan.destination.symlink_metadata().is_ok() {
        return Err(format!(
            "Destination {} already exists; refusing to adopt an existing checkout",
            plan.destination.display()
        ));
    }

    // Re-check branch collision under lock; never reset with `-B`.
    let full_branch_ref = format!("refs/heads/{}", plan.branch);
    if ref_commit(&plan.repo.main_root, &full_branch_ref, cancel)?.is_some() {
        return Err(format!(
            "Branch \"{}\" already exists; refusing to overwrite or reset an existing branch",
            plan.branch
        ));
    }

    let parent_dir = worktrees_dir(&plan.repo.main_root);
    fs::create_dir_all(&parent_dir)
        .map_err(|e| format!("Failed to create worktrees directory {}: {e}", parent_dir.display()))?;
    guard_no_reparse_ancestors(&parent_dir, &plan.repo.main_root)?;

    let mut base_ref = plan.base_ref.clone();
    let mut local_fallback_used = plan.local_fallback_used;
    let mut base_commit = plan.base_commit.clone();

    if plan.network_fetch_required && config.allow_network_fetch {
        let default_branch = base_ref.strip_prefix("origin/").unwrap_or(&base_ref);
        let fetch_out = run_git(
            &plan.repo.main_root,
            &["fetch", "origin", default_branch],
            config.long_paths,
            GIT_MUTATION_TIMEOUT,
            cancel,
            GIT_OUTPUT_LIMIT,
        )?;
        if !fetch_out.success() {
            base_ref = "HEAD".to_owned();
            local_fallback_used = true;
            base_commit = None;
        }
    }

    let resolved_commit = match &base_commit {
        Some(expected) => {
            let current = rev_parse_commit(&plan.repo.main_root, &base_ref, cancel)?;
            if &current != expected {
                return Err(format!(
                    "Refusing creation: base \"{base_ref}\" moved from {expected} to {current} after approval"
                ));
            }
            current
        }
        None => rev_parse_commit(&plan.repo.main_root, &base_ref, cancel)?,
    };

    let dest_str = git_path_arg(&plan.destination);
    let mut add_args = vec!["worktree", "add"];
    if !config.sparse_paths.is_empty() {
        add_args.push("--no-checkout");
    }
    add_args.extend(["-b", &plan.branch, &dest_str, &resolved_commit]);

    let add_out = run_git(
        &plan.repo.main_root,
        &add_args,
        config.long_paths,
        GIT_MUTATION_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if !add_out.success() {
        // Never clean a path blindly just because add failed (T5).
        let msg = build_creation_failure_message(&add_out.stderr_lossy());
        return Err(msg);
    }

    let wt_id = file_identity(&plan.destination)?;
    let git_identity = resolve_worktree_git_dir(&wt_id.canonical_path, &plan.repo.common_git_identity, cancel)?;
    let partial_failure = if !config.sparse_paths.is_empty() {
        apply_sparse_checkout(
            &wt_id.canonical_path,
            &plan.branch,
            &config.sparse_paths,
            config.long_paths,
            cancel,
        )
    } else {
        None
    };

    let setup = if partial_failure.is_none() {
        setup::perform_post_creation_setup(&plan.repo.main_root, &wt_id.canonical_path, config, cancel)
    } else {
        SetupReport::default()
    };

    let scoped_git = setup.scoped_git.clone();
    Ok(CreateOutcome {
        worktree_path: wt_id.canonical_path.clone(),
        worktree_identity: wt_id,
        git_dir: git_identity.canonical_path.clone(),
        git_identity,
        branch: plan.branch.clone(),
        head_commit: resolved_commit,
        base_ref,
        local_fallback_used,
        scoped_git,
        setup,
        partial_failure,
    })
}

fn apply_sparse_checkout(
    worktree_path: &Path,
    branch: &str,
    sparse_paths: &[String],
    long_paths: bool,
    cancel: &AtomicBool,
) -> Option<PartialFailure> {
    let run_step = |args: &[&str]| match run_git(
        worktree_path,
        args,
        long_paths,
        GIT_MUTATION_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    ) {
        Ok(out) if out.success() => Ok(()),
        Ok(out) => Err(out.stderr_lossy().trim().to_owned()),
        Err(error) => Err(error),
    };
    let failure = |stage: &str, message: String, recovery_hint: &str| PartialFailure {
        stage: stage.into(),
        message,
        retained_path: Some(worktree_path.to_path_buf()),
        retained_branch: Some(branch.to_owned()),
        recovery_hint: recovery_hint.into(),
    };
    let mut sparse_args = vec!["sparse-checkout", "set", "--cone", "--"];
    sparse_args.extend(sparse_paths.iter().map(String::as_str));
    if let Err(error) = run_step(&sparse_args) {
        return Some(failure(
            "sparse-checkout",
            format!("Failed to configure sparse-checkout: {error}"),
            "Inspect the retained worktree and remove it explicitly or fix sparsePaths.",
        ));
    }
    run_step(&["checkout", "HEAD"]).err().map(|error| {
        failure(
            "sparse-checkout-head",
            format!("Failed to checkout sparse worktree: {error}"),
            "Inspect the retained worktree and remove it explicitly or retry checkout.",
        )
    })
}

fn invalid_resume(worktree_path: PathBuf, reason: impl Into<String>) -> ResumeCheck {
    ResumeCheck {
        valid: false,
        worktree_path,
        worktree_identity: None,
        git_dir: None,
        git_identity: None,
        head_commit: None,
        branch: None,
        scoped_git: None,
        reason: Some(reason.into()),
    }
}

/// Validates that a saved worktree record still belongs to `expected_conversation_id`
/// and matches its recorded Windows filesystem identities before resuming (T4).
pub(super) fn validate_resume(
    saved_record: &Value,
    expected_conversation_id: &str,
    cancel: &AtomicBool,
) -> Result<ResumeCheck, String> {
    let record_conv = saved_record
        .get("conversation_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "Saved worktree record missing conversation_id".to_owned())?;
    let wt_path_str = saved_record
        .get("worktree_path")
        .and_then(Value::as_str)
        .ok_or_else(|| "Saved worktree record missing worktree_path".to_owned())?;
    let wt_path = PathBuf::from(wt_path_str);

    if record_conv != expected_conversation_id {
        return Ok(invalid_resume(wt_path, "Worktree belongs to a different conversation"));
    }

    let saved_wt_id = FileIdentity::from_value(
        saved_record
            .get("worktree_identity")
            .ok_or_else(|| "Saved worktree record missing worktree_identity".to_owned())?,
    )?;
    let saved_git_id = FileIdentity::from_value(
        saved_record
            .get("git_identity")
            .ok_or_else(|| "Saved worktree record missing git_identity".to_owned())?,
    )?;
    let saved_main_id = FileIdentity::from_value(
        saved_record
            .get("main_identity")
            .ok_or_else(|| "Saved worktree record missing main_identity".to_owned())?,
    )?;
    let saved_common_id = FileIdentity::from_value(
        saved_record
            .get("common_git_identity")
            .ok_or_else(|| "Saved worktree record missing common_git_identity".to_owned())?,
    )?;

    let git_dir = PathBuf::from(
        saved_record
            .get("git_dir")
            .and_then(Value::as_str)
            .ok_or_else(|| "Saved worktree record missing git_dir".to_owned())?,
    );
    let main_root = PathBuf::from(
        saved_record
            .get("main_root")
            .and_then(Value::as_str)
            .ok_or_else(|| "Saved worktree record missing main_root".to_owned())?,
    );
    let common_git_dir = PathBuf::from(
        saved_record
            .get("common_git_dir")
            .and_then(Value::as_str)
            .ok_or_else(|| "Saved worktree record missing common_git_dir".to_owned())?,
    );

    if guard_no_reparse_ancestors(&wt_path, &main_root).is_err()
        || guard_no_reparse_ancestors(&git_dir, &common_git_dir).is_err()
    {
        return Ok(invalid_resume(
            wt_path,
            "Worktree path or Git admin dir is now a reparse point",
        ));
    }

    let current_main_id = match file_identity(&main_root) {
        Ok(id) => id,
        Err(e) => {
            return Ok(invalid_resume(
                wt_path,
                format!("Main repository root unavailable: {e}"),
            ))
        }
    };
    let current_common_id = match file_identity(&common_git_dir) {
        Ok(id) => id,
        Err(e) => {
            return Ok(invalid_resume(
                wt_path,
                format!("Common Git directory unavailable: {e}"),
            ))
        }
    };
    let current_wt_id = match file_identity(&wt_path) {
        Ok(id) => id,
        Err(e) => return Ok(invalid_resume(wt_path, format!("Worktree path unavailable: {e}"))),
    };
    let current_git_id = match resolve_worktree_git_dir(&current_wt_id.canonical_path, &current_common_id, cancel) {
        Ok(id) => id,
        Err(e) => {
            return Ok(invalid_resume(
                wt_path,
                format!("Worktree Git admin dir unavailable: {e}"),
            ))
        }
    };

    if !current_main_id.same_object(&saved_main_id)
        || !current_common_id.same_object(&saved_common_id)
        || !current_wt_id.same_object(&saved_wt_id)
        || !current_git_id.same_object(&saved_git_id)
        || current_wt_id.is_reparse_point
        || current_git_id.is_reparse_point
    {
        return Ok(invalid_resume(
            wt_path,
            "Filesystem identity mismatch: worktree, admin dir, or repository was replaced",
        ));
    }

    let head = match rev_parse_commit(&current_wt_id.canonical_path, "HEAD", cancel) {
        Ok(sha) => sha,
        Err(e) => {
            return Ok(invalid_resume(
                current_wt_id.canonical_path,
                format!("Worktree HEAD unreadable: {e}"),
            ))
        }
    };

    let main_identity = FileIdentity::from_value(
        saved_record
            .get("main_identity")
            .ok_or_else(|| "Saved worktree record missing main_identity".to_owned())?,
    )?;
    let common_git_identity = FileIdentity::from_value(
        saved_record
            .get("common_git_identity")
            .ok_or_else(|| "Saved worktree record missing common_git_identity".to_owned())?,
    )?;
    let branch = saved_record.get("branch").and_then(Value::as_str).map(str::to_owned);
    let scoped_git = match saved_record.get("scoped_git") {
        None | Some(Value::Null) => None,
        Some(v) => Some(ScopedGitConfig::from_value(v)?),
    };

    Ok(ResumeCheck {
        valid: true,
        worktree_path: current_wt_id.canonical_path.clone(),
        worktree_identity: Some(current_wt_id),
        git_dir: Some(current_git_id.canonical_path.clone()),
        git_identity: Some(current_git_id),
        head_commit: Some(head),
        branch,
        scoped_git,
        reason: None,
    })
}

/// Inspects a saved worktree record and builds a `RemovePlan` with exact status,
/// commit counts, ignored files, and tip snapshot for approval (T8).
pub(super) fn prepare_remove(
    saved_record: &Value,
    expected_conversation_id: &str,
    cancel: &AtomicBool,
) -> Result<RemovePlan, String> {
    let resume = validate_resume(saved_record, expected_conversation_id, cancel)?;
    if !resume.valid {
        return Err(resume
            .reason
            .unwrap_or_else(|| "Worktree ownership or identity validation failed".into()));
    }
    let wt_id = resume
        .worktree_identity
        .ok_or_else(|| "Missing verified worktree identity".to_owned())?;
    let git_identity = resume
        .git_identity
        .ok_or_else(|| "Missing verified Git admin dir identity".to_owned())?;
    let main_root = PathBuf::from(
        saved_record
            .get("main_root")
            .and_then(Value::as_str)
            .ok_or_else(|| "Saved worktree record missing main_root".to_owned())?,
    );
    let common_git_dir = PathBuf::from(
        saved_record
            .get("common_git_dir")
            .and_then(Value::as_str)
            .ok_or_else(|| "Saved worktree record missing common_git_dir".to_owned())?,
    );
    let main_identity = FileIdentity::from_value(
        saved_record
            .get("main_identity")
            .ok_or_else(|| "Saved worktree record missing main_identity".to_owned())?,
    )?;
    let common_git_identity = FileIdentity::from_value(
        saved_record
            .get("common_git_identity")
            .ok_or_else(|| "Saved worktree record missing common_git_identity".to_owned())?,
    )?;
    let branch = saved_record.get("branch").and_then(Value::as_str).map(str::to_owned);
    let original_head_commit = saved_record
        .get("original_head_commit")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let status = inspect_worktree_status(&wt_id.canonical_path, original_head_commit.as_deref(), cancel);
    if status.branch_tip.is_some() && branch.is_some() && status.current_branch != branch {
        return Err(format!(
            "Refusing removal: worktree symbolic branch changed from {} to {}",
            branch.as_deref().unwrap_or("<none>"),
            status.current_branch.as_deref().unwrap_or("<detached HEAD>")
        ));
    }
    let is_dirty_or_ahead = !status.status_known
        || status.staged_count > 0
        || status.unstaged_count > 0
        || status.untracked_count > 0
        || status.ignored_count > 0
        || status.commits_ahead.unwrap_or(1) > 0;

    Ok(RemovePlan {
        worktree_path: wt_id.canonical_path.clone(),
        worktree_identity: wt_id,
        git_dir: git_identity.canonical_path.clone(),
        git_identity,
        main_root,
        main_identity,
        common_git_dir,
        common_git_identity,
        branch,
        branch_tip: status.branch_tip,
        original_head_commit,
        staged_count: status.staged_count,
        unstaged_count: status.unstaged_count,
        untracked_count: status.untracked_count,
        ignored_count: status.ignored_count,
        changed_paths: status.changed_paths,
        status_fingerprint: status.status_fingerprint,
        commits_ahead: status.commits_ahead,
        status_known: status.status_known,
        status_error: status.status_error,
        is_dirty_or_ahead,
    })
}

/// Revalidates identity and observed state under the common Git mutation lock,
/// then removes the worktree and CAS-deletes its owned branch (T8–T9).
pub(super) fn execute_remove(
    plan: &RemovePlan,
    discard_approved: bool,
    cancel: &AtomicBool,
) -> Result<RemoveOutcome, String> {
    let _lock = CommonGitLock::acquire(&plan.common_git_dir)?;
    guard_no_reparse_ancestors(&plan.worktree_path, &plan.main_root)?;
    guard_no_reparse_ancestors(&plan.git_dir, &plan.common_git_dir)?;

    let current_main_id = file_identity(&plan.main_root)?;
    let current_common_id = file_identity(&plan.common_git_dir)?;
    let current_wt_id = file_identity(&plan.worktree_path)?;
    let current_git_id = resolve_worktree_git_dir(&current_wt_id.canonical_path, &plan.common_git_identity, cancel)?;
    if !current_main_id.same_object(&plan.main_identity)
        || !current_common_id.same_object(&plan.common_git_identity)
        || !current_wt_id.same_object(&plan.worktree_identity)
        || !current_git_id.same_object(&plan.git_identity)
        || current_wt_id.is_reparse_point
        || current_git_id.is_reparse_point
    {
        return Err(
            "Refusing removal: worktree, Git admin dir, or repository was replaced or redirected after approval".into(),
        );
    }

    let recheck = inspect_worktree_status(
        &current_wt_id.canonical_path,
        plan.original_head_commit.as_deref(),
        cancel,
    );

    if !recheck.status_known {
        return Err(format!(
            "Refusing removal: worktree state is uncertain ({})",
            recheck.status_error.unwrap_or_else(|| "unknown status".into())
        ));
    }

    let branch_changed = plan.branch.is_some() && recheck.current_branch != plan.branch;
    let state_changed = branch_changed
        || recheck.branch_tip != plan.branch_tip
        || recheck.status_fingerprint != plan.status_fingerprint
        || recheck.changed_paths != plan.changed_paths
        || recheck.commits_ahead != plan.commits_ahead;
    if state_changed {
        return Err("Refusing removal: worktree files or commits changed after approval; re-prepare removal".into());
    }

    let has_changes = recheck.staged_count > 0
        || recheck.unstaged_count > 0
        || recheck.untracked_count > 0
        || recheck.ignored_count > 0
        || recheck.commits_ahead.unwrap_or(0) > 0;

    if has_changes && !discard_approved {
        return Err(
            "Refusing removal: worktree has uncommitted changes or unique commits without discard approval".into(),
        );
    }

    let wt_str = git_path_arg(&current_wt_id.canonical_path);
    let mut rm_args = vec!["worktree", "remove"];
    if discard_approved && has_changes {
        rm_args.push("--force");
    }
    rm_args.push(&wt_str);

    let rm_out = run_git(
        &plan.main_root,
        &rm_args,
        true,
        GIT_MUTATION_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;

    let still_exists = plan.worktree_path.symlink_metadata().is_ok();
    if !rm_out.success() || still_exists {
        return Ok(RemoveOutcome {
            worktree_removed: false,
            branch_deleted: false,
            retained_worktree: still_exists,
            retained_branch: plan.branch.clone(),
            discarded_files: None,
            discarded_commits: None,
            partial_failure: Some(PartialFailure {
                stage: "worktree-remove".into(),
                message: format!("Failed to remove worktree: {}", rm_out.stderr_lossy().trim()),
                retained_path: still_exists.then(|| plan.worktree_path.clone()),
                retained_branch: plan.branch.clone(),
                recovery_hint: "Close any process holding files in the worktree and retry removal.".into(),
            }),
            warnings: Vec::new(),
        });
    }

    let total_files = recheck.staged_count + recheck.unstaged_count + recheck.untracked_count + recheck.ignored_count;
    let (branch_deleted, retained_branch, partial_failure, warnings) = delete_owned_branch_cas(plan, cancel)?;

    Ok(RemoveOutcome {
        worktree_removed: true,
        branch_deleted,
        retained_worktree: false,
        retained_branch,
        discarded_files: Some(total_files),
        discarded_commits: recheck.commits_ahead,
        partial_failure,
        warnings,
    })
}

fn delete_owned_branch_cas(
    plan: &RemovePlan,
    cancel: &AtomicBool,
) -> Result<(bool, Option<String>, Option<PartialFailure>, Vec<String>), String> {
    let Some(branch) = &plan.branch else {
        return Ok((false, None, None, Vec::new()));
    };
    let mut warnings = Vec::new();
    match (
        &plan.branch_tip,
        branch_checked_out_elsewhere(&plan.main_root, branch, &plan.worktree_path, cancel),
    ) {
        (Some(expected_tip), Ok(false)) => {
            let full_ref = format!("refs/heads/{branch}");
            let cas_out = run_git(
                &plan.main_root,
                &["update-ref", "-d", &full_ref, expected_tip],
                true,
                GIT_QUERY_TIMEOUT,
                cancel,
                GIT_OUTPUT_LIMIT,
            )?;
            let still_there = ref_commit(&plan.main_root, &full_ref, cancel)?.is_some();
            if cas_out.success() && !still_there {
                Ok((true, None, None, warnings))
            } else {
                Ok((
                    false,
                    Some(branch.clone()),
                    Some(PartialFailure {
                        stage: "branch-delete-cas".into(),
                        message: format!(
                            "Worktree removed, but branch \"{branch}\" could not be deleted at verified tip {expected_tip}: {}",
                            cas_out.stderr_lossy().trim()
                        ),
                        retained_path: None,
                        retained_branch: Some(branch.clone()),
                        recovery_hint: format!("Inspect branch \"{branch}\" and delete it manually if no longer needed."),
                    }),
                    warnings,
                ))
            }
        }
        (_, Ok(true)) => {
            warnings.push(format!(
                "Retained branch \"{branch}\" because it is checked out in another worktree"
            ));
            Ok((false, Some(branch.clone()), None, warnings))
        }
        (None, _) => {
            warnings.push(format!(
                "Retained branch \"{branch}\" because its verified tip commit was unknown"
            ));
            Ok((false, Some(branch.clone()), None, warnings))
        }
        (_, Err(e)) => {
            warnings.push(format!("Retained branch \"{branch}\": {e}"));
            Ok((false, Some(branch.clone()), None, warnings))
        }
    }
}
