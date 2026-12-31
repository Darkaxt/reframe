use super::*;

fn git(root: &Path, args: &[&str]) -> String {
    let cancel = AtomicBool::new(false);
    let out = run_git(root, args, true, Duration::from_secs(30), &cancel, 1024 * 1024).expect("run fixture git");
    assert!(out.success(), "git {args:?}: {}", out.stderr_lossy());
    out.stdout_lossy().trim().to_owned()
}

fn write(root: &Path, rel: &str, contents: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).expect("create fixture parent");
    fs::write(path, contents).expect("write fixture file");
}

fn contents(root: &Path, rel: &str, expected: &str) {
    assert_eq!(fs::read(root.join(rel)).expect(rel), expected.as_bytes(), "{rel}");
}

fn absent(root: &Path, rel: &str) {
    assert_eq!(
        fs::symlink_metadata(root.join(rel)).expect_err(rel).kind(),
        std::io::ErrorKind::NotFound,
        "{rel}"
    );
}

fn warned(outcome: &CreateOutcome, path: &str) -> bool {
    outcome.setup.warnings.iter().any(|warning| warning.contains(path))
}

fn create(root: &Path, slug: &str, base: Option<&str>, cfg: &GitWorktreeConfig) -> (CreatePlan, CreateOutcome) {
    let cancel = AtomicBool::new(false);
    let plan = prepare_create(root, slug, base, cfg, &cancel).expect("prepare worktree");
    let outcome = execute_create(&plan, cfg, &cancel).expect("create worktree");
    (plan, outcome)
}

#[test]
fn sparse_checkout_populates_selected_cone_without_changing_other_checkouts() {
    let repo = init_synthetic_repo();
    let root = repo.path();
    write(root, "keep/nested/selected.txt", "selected");
    write(root, "omit/unselected.txt", "unselected");
    git(root, &["add", "keep", "omit"]);
    git(root, &["commit", "-m", "sparse fixture"]);
    let tip = git(root, &["rev-parse", "HEAD"]);
    let (_, sibling) = create(root, "sparse-sibling", None, &GitWorktreeConfig::default());
    write(&sibling.worktree_path, "omit/unselected.txt", "sibling edit");
    let cfg = GitWorktreeConfig::from_settings_value(&json!({"worktree": {"sparsePaths": ["keep"]}}));
    let (_, sparse) = create(root, "sparse-ok", None, &cfg);
    let checkout = &sparse.worktree_path;

    assert!(sparse.partial_failure.is_none(), "{:?}", sparse.partial_failure);
    contents(checkout, "keep/nested/selected.txt", "selected");
    assert!(checkout.join("README.md").is_file(), "cone keeps root files");
    absent(checkout, "omit/unselected.txt");
    for key in ["core.sparseCheckout", "core.sparseCheckoutCone"] {
        let value = git(checkout, &["config", "--worktree", "--get", key]);
        assert_eq!(value, "true", "{key}");
    }
    let branch = git(checkout, &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(branch, "worktree-sparse-ok");
    assert_eq!(git(checkout, &["rev-parse", "HEAD"]), tip);
    assert_eq!(git(checkout, &["status", "--porcelain"]), "");
    contents(root, "omit/unselected.txt", "unselected");
    contents(&sibling.worktree_path, "omit/unselected.txt", "sibling edit");
    assert_eq!(git(root, &["rev-parse", "refs/heads/main"]), tip);
    assert_eq!(git(root, &["rev-parse", "refs/heads/worktree-sparse-sibling"]), tip);
    let shared = fs::read_to_string(root.join(".git/config")).expect("shared config");
    assert!(!shared.to_ascii_lowercase().contains("sparsecheckout"));
}

#[test]
fn sparse_failure_retains_owned_artifacts_and_leaves_existing_work_untouched() {
    let repo = init_synthetic_repo();
    let root = repo.path();
    let tip = git(root, &["rev-parse", "HEAD"]);
    let (_, sibling) = create(root, "failure-sibling", None, &GitWorktreeConfig::default());
    write(root, ".openclaude/settings.local.json", "{\"synthetic\":true}");
    write(root, "main-unsaved.txt", "main draft");
    write(&sibling.worktree_path, "sibling-unsaved.txt", "sibling draft");
    let cfg = GitWorktreeConfig::from_settings_value(&json!({"worktree": {"sparsePaths": ["*invalid*"]}}));
    let (_, failed) = create(root, "sparse-failed", None, &cfg);
    let partial = failed.partial_failure.as_ref().expect("unsafe sparse path must fail");
    assert!(partial.stage.starts_with("sparse-checkout"));
    assert_eq!(partial.retained_path.as_deref(), Some(failed.worktree_path.as_path()));
    assert_eq!(partial.retained_branch.as_deref(), Some("worktree-sparse-failed"));
    assert!(!partial.recovery_hint.is_empty());
    assert!(failed.worktree_path.join(".git").is_file());
    assert!(failed.git_dir.is_dir());
    assert_eq!(git(root, &["rev-parse", "refs/heads/worktree-sparse-failed"]), tip);
    assert_eq!(git(root, &["rev-parse", "refs/heads/main"]), tip);
    assert_eq!(git(root, &["rev-parse", "refs/heads/worktree-failure-sibling"]), tip);
    absent(&failed.worktree_path, ".openclaude/settings.local.json");
    contents(root, "main-unsaved.txt", "main draft");
    contents(&sibling.worktree_path, "sibling-unsaved.txt", "sibling draft");
}

#[test]
fn cancellation_after_checkout_creation_reports_the_artifacts_that_remain() {
    let repo = init_synthetic_repo();
    let root = repo.path();
    let (_, created) = create(root, "cancel-sparse", None, &GitWorktreeConfig::default());
    let checkout = &created.worktree_path;
    write(checkout, "unsaved.txt", "keep this draft");
    let partial = apply_sparse_checkout(
        checkout,
        &created.branch,
        &["keep".into()],
        true,
        &AtomicBool::new(true),
    )
    .expect("cancelled Git runner must report a retained checkout");
    assert_eq!(partial.stage, "sparse-checkout");
    assert!(partial.message.contains("cancelled"));
    assert_eq!(partial.retained_path.as_deref(), Some(checkout.as_path()));
    let branch = "worktree-cancel-sparse";
    assert_eq!(partial.retained_branch.as_deref(), Some(branch));
    assert!(!partial.recovery_hint.is_empty());
    assert!(checkout.join(".git").is_file());
    assert!(created.git_dir.is_dir());
    assert_eq!(git(root, &["rev-parse", branch]), created.head_commit);
    contents(checkout, "unsaved.txt", "keep this draft");
}

#[test]
fn include_copies_only_selected_ignored_files_and_resume_does_not_repeat_setup() {
    let repo = init_synthetic_repo();
    let root = repo.path();
    write(root, ".gitignore", "/cache/\n/.openclaude/settings.local.json\n");
    // Match private's entries, not the directory itself: Git does not apply
    // negations inside a directory that is already matched by a positive rule.
    let rules = "# synthetic rules\n\n/cache/sub dir/**\n/cache/private/*\n!/cache/private/*\n/cache/private/allowed.txt\nnot-ignored.txt\n";
    write(root, ".worktreeinclude", rules);
    git(root, &["add", ".gitignore", ".worktreeinclude"]);
    git(root, &["commit", "-m", "include fixture"]);
    write(root, "cache/sub dir/selected.txt", "included bytes");
    write(root, "cache/private/allowed.txt", "re-included bytes");
    write(root, "cache/private/blocked.bin", "excluded bytes");
    write(root, "cache/unselected.txt", "ignored but not selected");
    write(root, "not-ignored.txt", "ordinary untracked bytes");
    write(root, ".openclaude/settings.local.json", "{\"fixture\":1}");
    let (plan, created) = create(root, "include-resume", None, &GitWorktreeConfig::default());
    let checkout = &created.worktree_path;
    for name in [".worktreeinclude", "settings.local.json"] {
        assert!(plan.setup_effects.iter().any(|effect| effect.contains(name)));
    }
    assert!(created.setup.copied_settings);
    let mut copied = created.setup.copied_include_files.clone();
    copied.sort();
    assert_eq!(copied, ["cache/private/allowed.txt", "cache/sub dir/selected.txt"]);
    contents(checkout, "cache/sub dir/selected.txt", "included bytes");
    contents(checkout, "cache/private/allowed.txt", "re-included bytes");
    contents(checkout, ".openclaude/settings.local.json", "{\"fixture\":1}");
    absent(checkout, "cache/private/blocked.bin");
    absent(checkout, "cache/unselected.txt");
    absent(checkout, "not-ignored.txt");

    write(checkout, ".openclaude/settings.local.json", "{\"edited\":true}");
    fs::remove_file(checkout.join("cache/sub dir/selected.txt")).expect("remove copied fixture file");
    write(root, "cache/sub dir/newly-added.txt", "must not appear on resume");
    let saved = json!({
        "conversation_id": "include-resume",
        "worktree_path": checkout,
        "worktree_identity": created.worktree_identity.to_value(),
        "git_dir": created.git_dir,
        "git_identity": created.git_identity.to_value(),
        "main_root": plan.repo.main_root,
        "main_identity": plan.repo.main_identity.to_value(),
        "common_git_dir": plan.repo.common_git_dir,
        "common_git_identity": plan.repo.common_git_identity.to_value(),
        "branch": created.branch,
        "original_head_commit": created.head_commit,
        "scoped_git": created.scoped_git.to_value(),
    });
    let resumed = validate_resume(&saved, "include-resume", &AtomicBool::new(false)).expect("resume checkout");
    assert!(resumed.valid, "{:?}", resumed.reason);
    contents(checkout, ".openclaude/settings.local.json", "{\"edited\":true}");
    absent(checkout, "cache/sub dir/selected.txt");
    absent(checkout, "cache/sub dir/newly-added.txt");
    contents(root, "cache/sub dir/selected.txt", "included bytes");
}

#[test]
fn include_uses_git_parent_matching_and_anchored_wildcards() {
    let repo = init_synthetic_repo();
    let root = repo.path();
    write(root, ".git/info/exclude", "*.txt\n*.key\n");
    write(
        root,
        ".worktreeinclude",
        "/config/*.txt\n*.key\nlogs/\n!nested/logs/private/skip.txt\n!blocked.key\n",
    );
    for path in [
        "config/direct.txt",
        "config/deep/skip.txt",
        "nested/config/skip.txt",
        "nested/token.key",
        "nested/blocked.key",
        "nested/logs/private/skip.txt",
        "nested/logs/deep/keep.txt",
        "nested/logs.txt",
    ] {
        write(root, path, path);
    }
    let (_, created) = create(root, "include-git-rules", None, &GitWorktreeConfig::default());
    let mut copied = created.setup.copied_include_files;
    copied.sort();
    assert_eq!(
        copied,
        [
            "config/direct.txt",
            "nested/logs/deep/keep.txt",
            "nested/logs/private/skip.txt", // A file cannot be excluded from a matched parent directory.
            "nested/token.key",
        ]
    );
    contents(&created.worktree_path, "nested/token.key", "nested/token.key");
    absent(&created.worktree_path, "config/deep/skip.txt");
}

#[test]
fn include_refuses_unsafe_patterns_before_copying_any_matches() {
    let repo = init_synthetic_repo();
    let root = repo.path();
    write(root, ".git/info/exclude", "/cache/\n");
    write(root, "cache/selected.txt", "would match the first rule");
    write(root, ".worktreeinclude", "cache/**\n../outside/**\n");
    let (_, created) = create(root, "unsafe-include", None, &GitWorktreeConfig::default());
    assert!(created.partial_failure.is_none());
    assert!(created.setup.copied_include_files.is_empty());
    assert!(warned(&created, "../outside/**"));
    absent(&created.worktree_path, "cache/selected.txt");
    contents(root, "cache/selected.txt", "would match the first rule");
}

#[test]
fn partial_include_copy_leaves_existing_checkout_entries_and_copies_independent_matches() {
    let repo = init_synthetic_repo();
    let root = repo.path();
    write(root, "a-blocked", "tracked file blocks directory creation");
    write(root, "b-existing.txt", "tracked destination");
    write(root, ".openclaude/settings.local.json", "{\"checkout\":true}");
    let settings = ".openclaude/settings.local.json";
    git(root, &["add", "a-blocked", "b-existing.txt", settings]);
    git(root, &["commit", "-m", "checkout destination fixtures"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    git(root, &["rm", "a-blocked", "b-existing.txt", settings]);
    git(root, &["commit", "-m", "remove destination fixtures from main"]);
    write(root, ".git/info/exclude", "/a-blocked/\n/b-existing.txt\n/z-copy.txt\n");
    write(root, ".worktreeinclude", "a-blocked/**\nb-existing.txt\nz-copy.txt\n");
    write(root, "a-blocked/child.txt", "cannot copy past tracked file");
    write(root, "b-existing.txt", "must not overwrite tracked file");
    write(root, "z-copy.txt", "independent match");
    write(root, ".openclaude/settings.local.json", "{\"main\":true}");
    let (_, created) = create(root, "partial-include", Some(&base), &GitWorktreeConfig::default());
    let checkout = &created.worktree_path;
    assert!(created.partial_failure.is_none());
    assert!(warned(&created, "a-blocked/child.txt"));
    assert_eq!(created.setup.copied_include_files, ["z-copy.txt"]);
    assert!(!created.setup.copied_settings);
    contents(checkout, "a-blocked", "tracked file blocks directory creation");
    contents(checkout, "b-existing.txt", "tracked destination");
    contents(checkout, "z-copy.txt", "independent match");
    contents(checkout, ".openclaude/settings.local.json", "{\"checkout\":true}");
    contents(root, "a-blocked/child.txt", "cannot copy past tracked file");
}

#[test]
fn directory_links_obey_native_privilege_and_never_redirect_include_copies() {
    use std::os::windows::fs::symlink_dir;

    let repo = init_synthetic_repo();
    let root = repo.path();
    let outside = TempDir::new().expect("synthetic separate root");
    write(outside.path(), "guard.txt", "outside sentinel");
    write(root, "shared/ignored.txt", "shared contents");
    write(root, "occupied/main.txt", "source directory");
    write(root, "occupied/tracked.txt", "existing checkout directory");
    git(root, &["add", "occupied/tracked.txt"]);
    git(root, &["commit", "-m", "existing directory fixture"]);
    write(root, ".git/info/exclude", "/shared/\n");
    write(root, ".worktreeinclude", "shared/**\n");
    let probe = symlink_dir(outside.path(), root.join("redirected"));
    if let Err(err) = &probe {
        assert_eq!(err.raw_os_error(), Some(1314), "symlink probe: {err}");
    }
    let cfg = GitWorktreeConfig::from_settings_value(&json!({"worktree": {"symlinkDirectories": [
        "shared", "occupied", "missing", "../outside", "redirected"
    ]}}));
    let (_, created) = create(root, "link-setup", None, &cfg);
    let checkout = &created.worktree_path;
    assert!(created.partial_failure.is_none());
    contents(checkout, "occupied/tracked.txt", "existing checkout directory");
    absent(checkout, "occupied/main.txt");
    absent(checkout, "missing");
    absent(checkout, "redirected");
    assert!(warned(&created, "../outside"));
    let shared = checkout.join("shared");
    let is_link = fs::symlink_metadata(&shared).unwrap().file_type().is_symlink();
    if probe.is_ok() {
        assert_eq!(created.setup.symlinked_dirs, ["shared"]);
        assert!(is_link);
        let source = fs::canonicalize(root.join("shared")).unwrap();
        assert_eq!(fs::canonicalize(shared).unwrap(), source);
        assert!(created.setup.copied_include_files.is_empty());
        for refused in ["redirected", "shared/ignored.txt"] {
            assert!(warned(&created, refused), "missing refusal for {refused}");
        }
    } else {
        assert!(created.setup.symlinked_dirs.is_empty());
        assert!(!is_link);
        assert!(warned(&created, "privilege"));
        assert_eq!(created.setup.copied_include_files, ["shared/ignored.txt"]);
    }
    contents(checkout, "shared/ignored.txt", "shared contents");
    contents(outside.path(), "guard.txt", "outside sentinel");
}
