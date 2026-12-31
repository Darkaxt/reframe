use super::*;

#[test]
fn a_hook_reusing_an_existing_directory_can_only_keep_it() {
    let fixture = Fixture::new(false);
    let existing = fixture.root.parent().unwrap().join("existing");
    fs::create_dir(&existing).unwrap();
    let user_file = existing.join("work.txt");
    fs::write(&user_file, "keep this").unwrap();
    let shell = existing.display().to_string().replace('\\', "/");
    let config = json!({"hooks":{
        "WorktreeCreate":[{"hooks":[{"type":"command","command":format!("printf '%s' '{shell}'")}]}],
        "WorktreeRemove":[{"hooks":[{"type":"command","command":"cat > remove-ran.json"}]}]
    }});
    let mut session = fixture.session(false);
    session.extensions = process::Extensions::open(&fixture.root, &config, &session.cancel).unwrap();
    let mut ui = Prompt::new(true);
    let enter = json!({"name":"existing"});
    call(&mut session, "EnterWorktree", enter.clone(), &mut ui).unwrap();
    call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    drop(session);

    let mut session = fixture.session(true);
    session.extensions = process::Extensions::open(&fixture.root, &config, &session.cancel).unwrap();
    call(&mut session, "EnterWorktree", enter, &mut ui).unwrap();
    assert_eq!(session.worktree_status()["canRemove"], false);
    assert_eq!(session.worktree_exit_summary()["canRemove"], false);
    ui.seen.clear();
    let error = call(
        &mut session,
        "ExitWorktree",
        json!({"action":"remove","discard_changes":true}),
        &mut ui,
    )
    .unwrap_err();
    assert!(error.contains(hooks::KEEP_ONLY), "{error}");
    assert!(ui.seen.is_empty());
    assert!(!fixture.root.join("remove-ran.json").exists());
    assert_eq!(fs::read_to_string(user_file).unwrap(), "keep this");
}

#[test]
fn separate_processes_with_different_temp_roots_share_checkout_reservation() {
    const CHECKOUT: &str = "REFRAME_TEST_RESERVATION_CHECKOUT";
    const STORE: &str = "REFRAME_TEST_RESERVATION_STORE";
    const EXPECT: &str = "REFRAME_TEST_RESERVATION_EXPECT";
    if let Some(checkout) = std::env::var_os(CHECKOUT) {
        let store = PathBuf::from(std::env::var_os(STORE).unwrap());
        let _store = set_test_store(store);
        assert_eq!(
            std::env::temp_dir().canonicalize().unwrap(),
            PathBuf::from(std::env::var_os("TMP").unwrap()).canonicalize().unwrap()
        );
        let id = file_identity(Path::new(&checkout)).unwrap();
        let attempt = Lease::acquire(&id, "recovery", Role::Consumer);
        if std::env::var(EXPECT).unwrap() == "blocked" {
            assert!(matches!(attempt, Err(e) if e.contains("in use by another process")));
        } else {
            assert!(attempt.is_ok());
        }
        return;
    }

    let fixture = Fixture::new(false);
    let other_temp = fixture._temp.path().join("recovery-temp");
    fs::create_dir(&other_temp).unwrap();
    assert_ne!(other_temp, std::env::temp_dir());
    let id = file_identity(&fixture.root).unwrap();
    let run_recovery = |expected| {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::separate_processes_with_different_temp_roots_share_checkout_reservation"
                )
                .split_once("::")
                .unwrap()
                .1,
            ])
            .env(CHECKOUT, &fixture.root)
            .env(STORE, fixture._temp.path().join("receipts"))
            .env(EXPECT, expected)
            .env("TEMP", &other_temp)
            .env("TMP", &other_temp)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let lease = Lease::acquire(&id, "host", Role::Owner).unwrap();
    run_recovery("blocked");
    drop(lease);
    run_recovery("available");
}

#[test]
fn owner_reentry_checks_equal_tip_branches_without_reassigning_the_owned_ref() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    let mut ui = Prompt::new(true);
    let enter = json!({"name":"a"});
    let entered = call(&mut session, "EnterWorktree", enter.clone(), &mut ui).unwrap();
    let path = checkout(&entered);
    call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    let original_tip = git(&path, &["rev-parse", "HEAD"]);
    git(&path, &["switch", "-c", "equal-tip"]);
    let mut during = Prompt::during(|| {
        git(&path, &["switch", "-c", "another-equal-tip"]);
    });
    let before = fs::read(&fixture.transcript).unwrap();
    let error = call(&mut session, "EnterWorktree", enter.clone(), &mut during).unwrap_err();
    assert!(error.contains("branch changed during approval"), "{error}");
    assert_eq!(during.seen[0].1["worktreeBranch"], "equal-tip");
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), original_tip);
    assert_eq!(session.root, fixture.root);
    assert_eq!(fs::read(&fixture.transcript).unwrap(), before);

    let entered = call(&mut session, "EnterWorktree", enter, &mut ui).unwrap();
    assert_eq!(ui.seen.last().unwrap().1["worktreeBranch"], "another-equal-tip");
    assert_eq!(entered["worktreeBranch"], "another-equal-tip");
    assert_eq!(session.worktree_status()["branch"], "another-equal-tip");
    assert!(session.worktree_text(true).contains("branch: another-equal-tip"));
    assert_eq!(session.history.worktree.saved().active["branch"], "worktree-a");
    let error = call(
        &mut session,
        "ExitWorktree",
        json!({"action":"remove","discard_changes":true}),
        &mut ui,
    )
    .unwrap_err();
    assert!(
        error.contains("symbolic branch changed from worktree-a to another-equal-tip"),
        "{error}"
    );
    assert!(path.exists());

    git(&path, &["switch", "--detach"]);
    drop(session);
    let restored = fixture.session(true);
    let status = restored.worktree_status();
    assert_eq!(status["state"], "active");
    assert_eq!(status["branchState"], "detached");
    assert!(status["branch"].is_null());
    assert!(restored.worktree_text(true).contains("branch: detached HEAD"));
    assert_eq!(restored.history.worktree.saved().active["branch"], "worktree-a");
}
