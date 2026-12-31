use super::*;

#[test]
fn ignored_directory_files_are_previewed_and_content_edits_require_fresh_discard() {
    let repo = init_synthetic_repo();
    let cancel = AtomicBool::new(false);
    let cfg = GitWorktreeConfig::default();
    let plan = prepare_create(repo.path(), "ignored-cache", None, &cfg, &cancel).expect("prepare create");
    let created = execute_create(&plan, &cfg, &cancel).expect("create");
    let saved = json!({
        "conversation_id": "conv-ignored",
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
    let root = &created.worktree_path;
    fs::write(root.join(".gitignore"), "cache/\n").expect("ignore directory explicitly");
    fs::create_dir_all(root.join("cache/nested")).expect("create ignored directories");
    let edited = root.join("cache/nested/b.txt");
    fs::write(root.join("cache/a.txt"), "keep").expect("write ignored file");
    fs::write(&edited, "old").expect("write nested ignored file");

    let preview = prepare_remove(&saved, "conv-ignored", &cancel).expect("preview");
    assert!(preview.status_known, "{:?}", preview.status_error);
    assert_eq!(preview.ignored_count, 2);
    assert_eq!(preview.untracked_count, 1);
    assert_eq!(
        preview.changed_paths,
        [".gitignore", "cache/a.txt", "cache/nested/b.txt"]
    );
    assert!(execute_remove(&preview, false, &cancel).is_err());

    fs::write(&edited, "new").expect("edit ignored file without changing length or path");
    let error = execute_remove(&preview, true, &cancel).unwrap_err();
    assert!(error.contains("changed after approval"), "{error}");
    assert_eq!(fs::read_to_string(&edited).expect("edited file survives"), "new");

    let fresh = prepare_remove(&saved, "conv-ignored", &cancel).expect("fresh preview");
    let outcome = execute_remove(&fresh, true, &cancel).expect("fresh discard");
    assert!(outcome.worktree_removed);
    assert!(outcome.branch_deleted);
    assert!(!root.exists());
}
