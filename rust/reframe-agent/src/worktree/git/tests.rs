//! Focused synthetic Windows unit tests for the Git worktree backend (T2–T6, T8–T9).
//! Written for Windows CI verification; no local execution performed.

use super::*;
use crate::process::worktree::run_git;
use serde_json::json;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tempfile::TempDir;

mod checkout_setup;
mod ignored;

fn init_synthetic_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let cancel = AtomicBool::new(false);
    let run = |args: &[&str]| {
        let out = run_git(dir.path(), args, true, Duration::from_secs(30), &cancel, 1024 * 1024).expect("git");
        assert!(out.success(), "git {:?} failed: {}", args, out.stderr_lossy());
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@example.com"]);
    fs::write(dir.path().join("README.md"), "hello\n").expect("write");
    run(&["add", "README.md"]);
    run(&["commit", "-m", "init"]);
    dir
}

#[test]
fn slug_validation_enforces_length_traversal_and_windows_reserved_names() {
    let ok = validate_slug("user/feature-1_a.b").expect("valid slug");
    assert_eq!(ok.flat, "user+feature-1_a.b");
    assert_eq!(ok.branch, "worktree-user+feature-1_a.b");

    assert!(validate_slug(&"a".repeat(64)).is_ok());
    assert!(validate_slug(&"a".repeat(65)).is_err());
    assert!(validate_slug("../escape").is_err());
    assert!(validate_slug("a/./b").is_err());
    assert!(validate_slug("CON").is_err());
    assert!(validate_slug("team/nul.txt").is_err());
    assert!(validate_slug("bad..ref").is_err());
    assert!(validate_slug("bad.lock").is_err());
    assert!(validate_slug("-leading-dash").is_err());
}

#[test]
fn create_refuses_branch_collision_without_resetting_existing_branch() {
    let repo = init_synthetic_repo();
    let cancel = AtomicBool::new(false);
    let out = run_git(
        repo.path(),
        &["branch", "worktree-collide"],
        true,
        Duration::from_secs(30),
        &cancel,
        1024 * 1024,
    )
    .expect("git branch");
    assert!(out.success());

    let cfg = GitWorktreeConfig::default();
    let err = prepare_create(repo.path(), "collide", None, &cfg, &cancel).unwrap_err();
    assert!(err.contains("already exists"), "unexpected error: {err}");
}

#[test]
fn create_resume_and_remove_verify_identity_and_block_replacement() {
    let repo = init_synthetic_repo();
    let cancel = AtomicBool::new(false);
    let cfg = GitWorktreeConfig::default();

    let plan = prepare_create(repo.path(), "feat-a", None, &cfg, &cancel).expect("prepare_create");
    assert!(!plan.network_fetch_required);
    assert!(plan.local_fallback_used);

    let created = execute_create(&plan, &cfg, &cancel).expect("execute_create");
    assert!(created.worktree_path.is_dir());
    assert!(created.git_dir.is_dir());

    // execute_create must not adopt an existing checkout.
    assert!(prepare_create(repo.path(), "feat-a", None, &cfg, &cancel).is_err());

    let saved = json!({
        "conversation_id": "conv-1",
        "worktree_path": created.worktree_path.to_string_lossy(),
        "worktree_identity": created.worktree_identity.to_value(),
        "git_dir": created.git_dir.to_string_lossy(),
        "git_identity": created.git_identity.to_value(),
        "main_root": plan.repo.main_root.to_string_lossy(),
        "main_identity": plan.repo.main_identity.to_value(),
        "common_git_dir": plan.repo.common_git_dir.to_string_lossy(),
        "common_git_identity": plan.repo.common_git_identity.to_value(),
        "branch": created.branch,
        "original_head_commit": created.head_commit,
    });

    // Wrong conversation cannot resume.
    let wrong_conv = validate_resume(&saved, "conv-2", &cancel).expect("validate_resume");
    assert!(!wrong_conv.valid);

    // Original conversation resumes cleanly.
    let right_conv = validate_resume(&saved, "conv-1", &cancel).expect("validate_resume");
    assert!(right_conv.valid);

    // Prepare remove on clean checkout, then dirty it after approval -> must refuse.
    let rm_plan = prepare_remove(&saved, "conv-1", &cancel).expect("prepare_remove");
    assert!(!rm_plan.is_dirty_or_ahead);

    fs::write(created.worktree_path.join("untracked.txt"), "dirty").expect("write dirty");
    let err = execute_remove(&rm_plan, true, &cancel).unwrap_err();
    assert!(err.contains("changed after approval"), "unexpected error: {err}");

    // Re-prepare with dirty file, then mutate its content -> fingerprint mismatch must refuse.
    let rm_plan2 = prepare_remove(&saved, "conv-1", &cancel).expect("prepare_remove 2");
    assert!(rm_plan2.is_dirty_or_ahead);
    assert_eq!(rm_plan2.untracked_count, 1);
    assert_eq!(rm_plan2.changed_paths, vec!["untracked.txt".to_owned()]);

    fs::write(created.worktree_path.join("untracked.txt"), "dirty-v2").expect("mutate dirty");
    let err2 = execute_remove(&rm_plan2, true, &cancel).unwrap_err();
    assert!(err2.contains("changed after approval"), "unexpected error: {err2}");

    // Re-prepare after content edit, approve discard -> removes checkout and CAS-deletes branch.
    let rm_plan3 = prepare_remove(&saved, "conv-1", &cancel).expect("prepare_remove 3");
    let outcome = execute_remove(&rm_plan3, true, &cancel).expect("execute_remove");
    assert!(outcome.worktree_removed);
    assert!(outcome.branch_deleted);
    assert!(!created.worktree_path.exists());
}

#[test]
fn settings_config_supports_long_paths_opt_out_and_legacy_alias() {
    let opt_out = GitWorktreeConfig::from_settings_value(&json!({
        "worktree": { "autoConfigureLongPaths": false }
    }));
    assert!(!opt_out.long_paths);

    let legacy = GitWorktreeConfig::from_settings_value(&json!({
        "worktree": { "enableGitLongPaths": false }
    }));
    assert!(!legacy.long_paths);
}

#[test]
fn canonical_main_lookup_resolves_main_root_from_linked_worktree_subdir() {
    let repo = init_synthetic_repo();
    let cancel = AtomicBool::new(false);
    let cfg = GitWorktreeConfig::default();

    let plan = prepare_create(repo.path(), "nested-check", None, &cfg, &cancel).expect("prepare");
    let created = execute_create(&plan, &cfg, &cancel).expect("create");
    let sub = created.worktree_path.join("sub");
    fs::create_dir_all(&sub).expect("mkdir sub");

    let resolved = resolve_main_repo(&sub, &cancel).expect("resolve from linked subdir");
    assert!(resolved.is_linked_worktree);
    assert!(resolved.main_identity.same_object(&plan.repo.main_identity));
    assert!(Path::new(&resolved.main_root).is_dir());
}

#[test]
fn no_origin_repo_falls_back_to_local_head_even_when_fetch_allowed() {
    let repo = init_synthetic_repo();
    let cancel = AtomicBool::new(false);
    let cfg = GitWorktreeConfig {
        allow_network_fetch: true,
        ..GitWorktreeConfig::default()
    };

    let plan = prepare_create(repo.path(), "no-origin", None, &cfg, &cancel).expect("prepare");
    assert!(!plan.network_fetch_required);
    assert!(plan.local_fallback_used);
    assert_eq!(plan.base_ref, "HEAD");
    assert!(plan.base_commit.is_some());
}

#[test]
fn prepare_remove_rejects_switched_symbolic_branch() {
    let repo = init_synthetic_repo();
    let cancel = AtomicBool::new(false);
    let cfg = GitWorktreeConfig::default();

    let plan = prepare_create(repo.path(), "branch-check", None, &cfg, &cancel).expect("prepare");
    let created = execute_create(&plan, &cfg, &cancel).expect("create");

    let saved = json!({
        "conversation_id": "conv-switch",
        "worktree_path": created.worktree_path.to_string_lossy(),
        "worktree_identity": created.worktree_identity.to_value(),
        "git_dir": created.git_dir.to_string_lossy(),
        "git_identity": created.git_identity.to_value(),
        "main_root": plan.repo.main_root.to_string_lossy(),
        "main_identity": plan.repo.main_identity.to_value(),
        "common_git_dir": plan.repo.common_git_dir.to_string_lossy(),
        "common_git_identity": plan.repo.common_git_identity.to_value(),
        "branch": created.branch,
        "original_head_commit": created.head_commit,
    });

    let switch = run_git(
        &created.worktree_path,
        &["checkout", "-b", "other-branch"],
        true,
        Duration::from_secs(30),
        &cancel,
        1024 * 1024,
    )
    .expect("git checkout");
    assert!(switch.success());

    let err = prepare_remove(&saved, "conv-switch", &cancel).unwrap_err();
    assert!(err.contains("symbolic branch changed"), "unexpected error: {err}");
}

#[test]
fn current_long_path_key_beats_conflicting_legacy_key() {
    let current_false = GitWorktreeConfig::from_settings_value(&json!({
        "worktree": {
            "autoConfigureLongPaths": false,
            "enableGitLongPaths": true
        }
    }));
    assert!(!current_false.long_paths);

    let current_true = GitWorktreeConfig::from_settings_value(&json!({
        "worktree": {
            "autoConfigureLongPaths": true,
            "enableGitLongPaths": false
        }
    }));
    assert!(current_true.long_paths);
}

#[test]
fn scoped_git_config_without_worktree_config_keeps_shared_config_clean_and_roundtrips() {
    let repo = init_synthetic_repo();
    fs::create_dir_all(repo.path().join(".husky")).expect("mkdir .husky");
    let cancel = AtomicBool::new(false);
    let cfg = GitWorktreeConfig::default();

    let plan = prepare_create(repo.path(), "t20-env", None, &cfg, &cancel).expect("prepare");
    let created = execute_create(&plan, &cfg, &cancel).expect("create");

    assert!(!created.scoped_git.persisted_in_worktree_config);
    assert!(created.scoped_git.long_paths);
    assert!(!created.scoped_git.custom_hooks_path_preserved);
    assert!(created
        .scoped_git
        .hooks_path
        .as_deref()
        .is_some_and(|p| p.ends_with(".husky")));
    let manual = created
        .scoped_git
        .manual_invocation
        .as_deref()
        .expect("manual invocation");
    assert!(manual.contains("-c core.longpaths=true"));
    assert!(manual.contains("-c 'core.hooksPath="));
    assert!(manual.ends_with("<git-subcommand>"));

    // Main repo shared config must remain untouched.
    let main_hooks = run_git(
        repo.path(),
        &["config", "--local", "--get", "core.hooksPath"],
        true,
        Duration::from_secs(30),
        &cancel,
        1024 * 1024,
    )
    .expect("git config");
    assert!(!main_hooks.success());

    // Roundtrip via JSON and apply to a Command without touching process env.
    let val = created.scoped_git.to_value();
    let restored = ScopedGitConfig::from_value(&val).expect("from_value");
    assert_eq!(restored, created.scoped_git);
    let mut cmd = std::process::Command::new("git");
    let applied =
        crate::process::worktree::apply_scoped_git_config(&mut cmd, &created.worktree_path, &restored).expect("apply");
    assert!(applied);
    let envs: Vec<(String, String)> = cmd
        .get_envs()
        .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v?.to_str()?.to_owned())))
        .collect();
    assert!(envs.iter().any(|(k, v)| k == "GIT_CONFIG_COUNT" && v == "2"));
}

#[test]
fn scoped_git_config_preserves_existing_custom_hooks_path() {
    let repo = init_synthetic_repo();
    fs::create_dir_all(repo.path().join(".husky")).expect("mkdir .husky");
    let cancel = AtomicBool::new(false);
    let set_custom = run_git(
        repo.path(),
        &["config", "--local", "core.hooksPath", "custom-hooks"],
        true,
        Duration::from_secs(30),
        &cancel,
        1024 * 1024,
    )
    .expect("set custom hooksPath");
    assert!(set_custom.success());

    let cfg = GitWorktreeConfig::default();
    let plan = prepare_create(repo.path(), "t20-custom-hooks", None, &cfg, &cancel).expect("prepare");
    let created = execute_create(&plan, &cfg, &cancel).expect("create");

    assert!(created.scoped_git.custom_hooks_path_preserved);
    assert!(created.scoped_git.hooks_path.is_none());
    let pairs = created.scoped_git.env_pairs().expect("env_pairs");
    assert!(!pairs.iter().any(|(_, v)| v == "core.hooksPath"));
}

#[test]
fn scoped_git_config_persists_in_worktree_config_when_extension_enabled() {
    let repo = init_synthetic_repo();
    fs::create_dir_all(repo.path().join(".husky")).expect("mkdir .husky");
    let cancel = AtomicBool::new(false);
    let enable = run_git(
        repo.path(),
        &["config", "--local", "extensions.worktreeConfig", "true"],
        true,
        Duration::from_secs(30),
        &cancel,
        1024 * 1024,
    )
    .expect("enable worktreeConfig");
    assert!(enable.success());

    let cfg = GitWorktreeConfig::default();
    let plan = prepare_create(repo.path(), "t20-wtcfg", None, &cfg, &cancel).expect("prepare");
    let created = execute_create(&plan, &cfg, &cancel).expect("create");

    assert!(created.scoped_git.persisted_in_worktree_config);
    assert!(created.scoped_git.manual_invocation.is_none());
    assert!(created.scoped_git.env_pairs().expect("env_pairs").is_empty());

    let wt_lp = run_git(
        &created.worktree_path,
        &["config", "--worktree", "--get", "core.longpaths"],
        true,
        Duration::from_secs(30),
        &cancel,
        1024 * 1024,
    )
    .expect("worktree longpaths");
    assert!(wt_lp.success());
    assert_eq!(wt_lp.stdout_lossy().trim(), "true");
}

#[test]
fn manual_invocation_uses_literal_powershell_single_quotes() {
    let scoped = ScopedGitConfig {
        long_paths: true,
        hooks_path: Some(r"C:\work\a$b`c's repo\.husky".to_owned()),
        custom_hooks_path_preserved: false,
        persisted_in_worktree_config: false,
        manual_invocation: None,
    };
    let hint = scoped.format_manual_invocation().expect("manual hint");
    assert_eq!(
        hint,
        r"git -c core.longpaths=true -c 'core.hooksPath=C:\work\a$b`c''s repo\.husky' <git-subcommand>"
    );
}
