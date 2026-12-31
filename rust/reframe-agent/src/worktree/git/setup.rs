//! Post-creation worktree setup (T6):
//! - Scoped `.openclaude/settings.local.json` copy (no overwrite, no escape)
//! - Scoped Git `core.hooksPath` (never rewrites shared `.git/config`)
//! - `symlinkDirectories` (guarded against traversal/reparse, no elevation)
//! - `.worktreeinclude` ignored file copy (guarded, Git ignore syntax)
//!
//! No commit attribution hook.

mod guarded;
mod include;

use self::guarded::GuardedTree;
use super::identity::{guard_no_reparse_ancestors, FileIdentity};
use super::repo::{GIT_OUTPUT_LIMIT, GIT_QUERY_TIMEOUT};
use super::GitWorktreeConfig;
use crate::process::worktree::{git_path_arg, run_git, ScopedGitConfig};
use std::fs;
use std::os::windows::fs::symlink_dir;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::worktree) struct SetupReport {
    pub copied_settings: bool,
    pub configured_hooks_path: Option<String>,
    pub scoped_git: ScopedGitConfig,
    pub symlinked_dirs: Vec<String>,
    pub copied_include_files: Vec<String>,
    pub warnings: Vec<String>,
}

fn is_safe_relative(rel: &Path) -> bool {
    !rel.is_absolute() && rel.components().all(|c| matches!(c, Component::Normal(_)))
}

fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(format!("Invalid relative path: \"{rel}\""));
    }
    let rel_path = Path::new(trimmed);
    if !is_safe_relative(rel_path) {
        return Err(format!("Refusing path outside repository root: \"{rel}\""));
    }
    let joined = root.join(rel_path);
    guard_no_reparse_ancestors(&joined, root)?;
    Ok(joined)
}

/// Summarizes planned setup effects before user consent (T6).
pub(super) fn describe_setup_effects(main_root: &Path, config: &GitWorktreeConfig) -> Vec<String> {
    let mut effects = Vec::new();
    if config.copy_local_settings && main_root.join(".openclaude").join("settings.local.json").is_file() {
        effects.push("Copy .openclaude/settings.local.json into the new worktree".into());
    }
    if config.configure_hooks_path {
        if main_root.join(".husky").is_dir() {
            effects.push("Configure worktree-local core.hooksPath to main repo .husky".into());
        } else if main_root.join(".git").join("hooks").is_dir() {
            effects.push("Configure worktree-local core.hooksPath to main repo .git/hooks".into());
        }
    }
    if !config.symlink_directories.is_empty() {
        effects.push(format!(
            "Symlink configured directories: {}",
            config.symlink_directories.join(", ")
        ));
    }
    if config.copy_worktree_include && main_root.join(".worktreeinclude").is_file() {
        effects.push("Copy ignored files matching .worktreeinclude".into());
    }
    effects
}

pub(super) fn perform_post_creation_setup(
    main: &FileIdentity,
    worktree: &FileIdentity,
    config: &GitWorktreeConfig,
    cancel: &AtomicBool,
) -> SetupReport {
    let mut report = SetupReport::default();
    let trees = if config.copy_local_settings || config.copy_worktree_include {
        match GuardedTree::open(main).and_then(|src| Ok((src, GuardedTree::open(worktree)?))) {
            Ok(pair) => Some(pair),
            Err(e) => {
                report
                    .warnings
                    .push(format!("Skipped setup copies: could not secure selected roots: {e}"));
                // Do not perform other setup in roots we know we could not hold or verify.
                return report;
            }
        }
    } else {
        None
    };
    if let Some((src, dst)) = &trees {
        if config.copy_local_settings {
            let rel = ".openclaude/settings.local.json";
            match src.copy_to(dst, Path::new(rel)) {
                Ok(copied) => report.copied_settings = copied,
                Err(e) => report.warnings.push(format!("Failed to copy {rel}: {e}")),
            }
        }
    }
    let main_root = &main.canonical_path;
    let worktree_path = &worktree.canonical_path;
    configure_scoped_git_options(main_root, worktree_path, config, cancel, &mut report);
    if !config.symlink_directories.is_empty() {
        symlink_configured_dirs(main_root, worktree_path, &config.symlink_directories, &mut report);
    }
    if let Some((src, dst)) = &trees {
        if config.copy_worktree_include {
            include::copy_worktree_include(main_root, src, dst, cancel, &mut report);
        }
    }
    report
}

fn configure_scoped_git_options(
    main_root: &Path,
    worktree_path: &Path,
    config: &GitWorktreeConfig,
    cancel: &AtomicBool,
    report: &mut SetupReport,
) {
    // Preserve any existing custom core.hooksPath; never rewrite shared .git/config.
    let existing_hooks = run_git(
        worktree_path,
        &["config", "--get", "core.hooksPath"],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )
    .ok()
    .is_some_and(|o| o.success() && !o.stdout_lossy().trim().is_empty());

    let resolved_hooks = if !config.configure_hooks_path || existing_hooks {
        None
    } else {
        [main_root.join(".husky"), main_root.join(".git").join("hooks")]
            .into_iter()
            .find(|p| p.is_dir() && guard_no_reparse_ancestors(p, main_root).is_ok())
            .map(|p| git_path_arg(&p))
    };

    // Only write checkout-local config when extensions.worktreeConfig is already enabled;
    // otherwise keep options in ScopedGitConfig for managed GIT_CONFIG_* env + external hint.
    let wt_cfg_enabled = run_git(
        worktree_path,
        &["config", "--bool", "--get", "extensions.worktreeConfig"],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )
    .ok()
    .is_some_and(|o| o.success() && o.stdout_lossy().trim() == "true");

    let mut persisted = wt_cfg_enabled && (config.long_paths || resolved_hooks.is_some());

    if wt_cfg_enabled && config.long_paths {
        match run_git(
            worktree_path,
            &["config", "--worktree", "core.longpaths", "true"],
            true,
            GIT_QUERY_TIMEOUT,
            cancel,
            GIT_OUTPUT_LIMIT,
        ) {
            Ok(o) if o.success() => {}
            Ok(o) => {
                persisted = false;
                report.warnings.push(format!(
                    "Failed to set worktree-local core.longpaths: {}",
                    o.stderr_lossy().trim()
                ));
            }
            Err(e) => {
                persisted = false;
                report
                    .warnings
                    .push(format!("Failed to set worktree-local core.longpaths: {e}"));
            }
        }
    }

    if wt_cfg_enabled {
        if let Some(hooks_str) = &resolved_hooks {
            match run_git(
                worktree_path,
                &["config", "--worktree", "core.hooksPath", hooks_str],
                true,
                GIT_QUERY_TIMEOUT,
                cancel,
                GIT_OUTPUT_LIMIT,
            ) {
                Ok(o) if o.success() => report.configured_hooks_path = Some(hooks_str.clone()),
                Ok(o) => {
                    persisted = false;
                    report.warnings.push(format!(
                        "Failed to set worktree-local core.hooksPath: {}",
                        o.stderr_lossy().trim()
                    ));
                }
                Err(e) => {
                    persisted = false;
                    report
                        .warnings
                        .push(format!("Failed to set worktree-local core.hooksPath: {e}"));
                }
            }
        }
    } else if let Some(hooks_str) = &resolved_hooks {
        report.configured_hooks_path = Some(hooks_str.clone());
    }

    let mut scoped = ScopedGitConfig {
        long_paths: config.long_paths,
        hooks_path: resolved_hooks,
        custom_hooks_path_preserved: existing_hooks,
        persisted_in_worktree_config: persisted,
        manual_invocation: None,
    };
    scoped.manual_invocation = scoped.format_manual_invocation();
    report.scoped_git = scoped;
}

fn symlink_configured_dirs(main_root: &Path, worktree_path: &Path, dirs: &[String], report: &mut SetupReport) {
    for dir in dirs {
        let (src, dst) = match (safe_join(main_root, dir), safe_join(worktree_path, dir)) {
            (Ok(s), Ok(d)) => (s, d),
            (Err(e), _) | (_, Err(e)) => {
                report.warnings.push(format!("Skipped symlink \"{dir}\": {e}"));
                continue;
            }
        };
        if !src.is_dir() || dst.symlink_metadata().is_ok() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                report
                    .warnings
                    .push(format!("Failed to create parent for symlink \"{dir}\": {e}"));
                continue;
            }
        }
        match symlink_dir(&src, &dst) {
            Ok(()) => report.symlinked_dirs.push(dir.clone()),
            Err(e) => report.warnings.push(format!(
                "Could not symlink \"{dir}\" (Windows Developer Mode or symlink privilege may be unavailable): {e}"
            )),
        }
    }
}
