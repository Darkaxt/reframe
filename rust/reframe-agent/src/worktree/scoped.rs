//! Git options that belong to one checkout (long paths and the hook directory),
//! after OpenClaude src/utils/worktree.ts @ 2fb88b8. A saved record or receipt
//! only repeats an earlier choice. What may run is decided again from the
//! verified repository and its present configuration.
use super::{
    git::{self, GitWorktreeConfig, ScopedGitConfig},
    git_line, text, verify, FileIdentity, Role, Session,
};
use serde_json::Value;
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

/// Only this repository's own `.husky` or `.git/hooks`. None when it is gone:
/// Git then uses its default, which is the main `.git/hooks` as well.
fn approved_hooks(saved: &str, main_root: &Path) -> Result<Option<String>, String> {
    let known = [main_root.join(".husky"), main_root.join(".git").join("hooks")]
        .into_iter()
        .find(|p| crate::process::worktree::git_path_arg(p).eq_ignore_ascii_case(saved))
        .ok_or("The saved Git hook directory is not one of this repository's own; Git was not configured with it")?;
    match known.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Ok(m) if m.is_dir() && git::guard_no_reparse_ancestors(&known, main_root).is_ok() => Ok(Some(saved.to_owned())),
        _ => Err("The Git hook directory was redirected or cannot be read; Git was not configured with it".into()),
    }
}

/// `record` must have passed `verify` just before.
pub(super) fn effective(record: &Value, settings: &Value, cancel: &AtomicBool) -> Result<ScopedGitConfig, String> {
    if record["scoped_git"].is_null() {
        return Ok(ScopedGitConfig::default());
    }
    let mut scope = ScopedGitConfig::from_value(&record["scoped_git"])?;
    // An opt-out made since then counts.
    scope.long_paths &= GitWorktreeConfig::from_settings_value(settings).long_paths;
    let checkout = Path::new(text(record, "worktree_path"));
    let repo = git::resolve_main_repo(checkout, cancel)?;
    if !FileIdentity::from_value(&record["main_identity"])?.same_object(&repo.main_identity) {
        return Err("Worktree belongs to a different repository".into());
    }
    let saved = scope.hooks_path.take();
    let now = git_line(checkout, &["config", "--get", "core.hooksPath"], cancel)?;
    let ours = scope.persisted_in_worktree_config && now.is_some() && now == saved;
    scope.custom_hooks_path_preserved = now.is_some() && !ours;
    if let Some(saved) = saved.filter(|_| !scope.custom_hooks_path_preserved) {
        scope.hooks_path = approved_hooks(&saved, &repo.main_root)?;
    }
    // Never repeat a stored command line.
    scope.manual_invocation = scope.format_manual_invocation();
    Ok(scope)
}

/// For the user's own terminal. Only shown, so a problem just hides it.
pub(super) fn manual(record: &Value, settings: &Value, cancel: &AtomicBool) -> Option<String> {
    effective(record, settings, cancel).ok()?.manual_invocation
}

impl Session {
    /// Checkout root and options for Git started by this session. None without
    /// an active Git worktree under this conversation's lease. On an error, do
    /// not run the command without the options.
    pub(crate) fn active_scoped_git(&self) -> Result<Option<(PathBuf, ScopedGitConfig)>, String> {
        let state = &self.history.worktree;
        let saved = state.saved();
        let record = &saved.active;
        if record["backend"] != "git" || !saved.operation.is_null() {
            return Ok(None);
        }
        let role = Role::of(record)?;
        if !state
            .lease()
            .is_some_and(|lease| lease.held_for(state.conversation(), role))
        {
            return Ok(None);
        }
        verify(record, state.conversation(), &self.cancel)?;
        let scope = effective(record, &self.worktree_settings, &self.cancel)?;
        Ok(Some((PathBuf::from(text(record, "effective_root")), scope)))
    }
}
