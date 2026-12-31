use super::*;
use crate::Ui;
use std::{sync::atomic::AtomicBool, time::Duration};

mod delivery;

const ISSUE: &str = "fixture/checkout#42";
const DIRTY: &str = "keep this uncommitted edit";

// Model an exact foreground choice, never blanket approval. In particular,
// refuse to reach any setup, network, stage update, or destructive prompt.
struct Choice(Option<(&'static str, &'static str)>, Option<Value>);

impl Ui for Choice {
    fn approve(&mut self, tool: &str, view: &Value) -> bool {
        let (expected_tool, action) = self.0.take().expect("unexpected approval request");
        assert_eq!(tool, expected_tool);
        assert_eq!(view["action"], action);
        if action == "create a Git worktree and work in it" {
            assert_eq!(view["network"], "None");
        }
        self.1 = Some(view.clone());
        true
    }

    fn delta(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = crate::process::worktree::run_git(
        root,
        args,
        true,
        Duration::from_secs(30),
        &AtomicBool::new(false),
        1 << 20,
    )
    .unwrap();
    assert!(out.success(), "git {args:?}: {}", out.stderr_lossy());
    out.stdout_lossy().trim().to_owned()
}

fn commit(root: &Path, message: &str) {
    git(root, &["add", "src/a.txt"]);
    git(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            message,
        ],
    );
}

fn git_fixture() -> (Fixture, crate::worktree::TestStore) {
    let f = Fixture::new();
    let store = crate::worktree::set_test_store(f._temp.path().join("worktree-store"));
    git(&f.root, &["init", "-b", "main"]);
    fs::create_dir(f.root.join("src")).unwrap();
    fs::write(f.root.join("src/a.txt"), "original").unwrap();
    commit(&f.root, "initial checkout");
    (f, store)
}

fn enter(session: &mut Session, input: Value, action: &'static str) -> Value {
    let mut choice = Choice(Some(("EnterWorktree", action)), None);
    session
        .call("EnterWorktree", &input, "enter", &mut choice, false)
        .unwrap();
    choice.1.expect("enter did not reach its foreground approval")
}

fn create(session: &mut Session, root: &Path) -> (String, PathBuf) {
    // Omit the name to avoid cross-session receipt discovery. The owning
    // session can reenter this exact name from its own persisted history.
    let view = enter(session, json!({}), "create a Git worktree and work in it");
    let slug = view["name"].as_str().unwrap().to_owned();
    let path = root.join(".openclaude/worktrees").join(&slug);
    (slug, path)
}

fn assert_checkout(session: &Session, expected: &Path, branch: &str, head: &str) {
    let actual = stage_checkout(session).unwrap();
    assert_eq!(actual.canonicalize().unwrap(), expected.canonicalize().unwrap());
    assert_eq!(git(&actual, &["symbolic-ref", "--short", "HEAD"]), branch);
    assert_eq!(git(&actual, &["rev-parse", "HEAD"]), head);
}

// Existing cached selection, not a simulated writer claim. The original host
// registration and the exclusive live session lease are real.
fn seed_cache(f: &Fixture, checkout: &Path, branch: &str, commit: &str) -> Value {
    let mut entry = Record::default();
    entry.issue = ISSUE.into();
    entry.checkout = checkout.to_owned();
    entry.branch = branch.into();
    entry.commit = commit.into();
    entry.open = true;
    entry.owner_epoch = 7;
    let mut pending = Pending::default();
    pending.id = "waiting-receipt".into();
    entry.pending.push(pending);
    Writer::open(&record::dir(&f.profile))
        .unwrap()
        .save("thread", &entry)
        .unwrap();
    serde_json::to_value(entry).unwrap()
}

fn passive_status(f: &Fixture, stage: &StageSession, session: &mut Session, cached: &Value) -> String {
    let status = session
        .stage_command("/stage status", Some(stage), &f.roster, &mut Choice(None, None))
        .unwrap()
        .unwrap();
    assert!(status.contains("(passive status)"));
    assert!(status.contains("Local cache only"));
    assert!(status.contains("Pending updates: 1."));
    assert_eq!(stage.lease.thread_id(), "thread");
    let after = stage.inspect(session, &f.roster).unwrap().unwrap();
    assert_eq!(&serde_json::to_value(after.record()).unwrap(), cached);
    assert!(record::dir(&f.profile).join("pending.flag").is_file());
    status
}

#[test]
fn dirty_keep_and_recovery_resume_do_not_relabel_the_cached_worktree_as_main() {
    let (f, _store) = git_fixture();
    let (mut session, proof) = f.fresh();
    let stage = f.register(proof).unwrap();
    let generation = stage.lease.generation();
    let main_head = git(&f.root, &["rev-parse", "HEAD"]);
    assert_checkout(&session, &f.root, "main", &main_head);

    session.configured = true; // No setup, providers or MCP in this fixture.
    let (slug, tree) = create(&mut session, &f.root);
    let branch = format!("worktree-{slug}");
    assert_checkout(&session, &tree, &branch, &main_head);
    fs::write(tree.join("src/a.txt"), "worktree commit").unwrap();
    commit(&tree, "worktree-only commit");
    let worktree_head = git(&tree, &["rev-parse", "HEAD"]);
    assert_ne!(worktree_head, main_head);
    fs::write(tree.join("src/a.txt"), DIRTY).unwrap();
    session.change_directory("src", &mut Choice(None, None)).unwrap();
    assert_checkout(&session, &tree, &branch, &worktree_head);
    let cached = seed_cache(&f, &tree, &branch, &worktree_head);
    let status = passive_status(&f, &stage, &mut session, &cached);
    assert!(status.contains(&format!("Current worktree branch: {branch} (passive status)")));

    let mut choice = Choice(Some(("ExitWorktree", "leave the worktree and keep it on disk")), None);
    session
        .call("ExitWorktree", &json!({"action":"keep"}), "keep", &mut choice, false)
        .unwrap();
    assert_eq!(choice.1.unwrap()["worktreeBranch"], branch);
    assert_checkout(&session, &f.root, "main", &main_head);
    let status = passive_status(&f, &stage, &mut session, &cached);
    assert!(status.contains(&format!("Session checkout (recorded): {}\n", f.root.display())));
    assert!(status.contains("Current branch: unobserved (passive status)"));
    assert!(!status.contains("Current worktree branch:"));
    assert!(status.contains(&format!(
        "Cached stage: {ISSUE} · cached checkout: {} · cached branch: {branch}",
        tree.display()
    )));
    assert_eq!(fs::read_to_string(f.root.join("src/a.txt")).unwrap(), "original");
    assert_eq!(fs::read_to_string(tree.join("src/a.txt")).unwrap(), DIRTY);
    assert_eq!(stage.lease.generation(), generation);

    enter(&mut session, json!({"name":slug}), "return to a kept worktree");
    drop(stage);
    drop(session);
    // Fresh lifecycle, not same-instance workspace retention.
    let mut lifecycle = Lifecycle::new(true);
    let mut session = lifecycle
        .resume_turn(&f.root, &f.path, provider(), Arc::default())
        .unwrap();
    let stage = StageSession::reopen_recovery(&f.profile, "thread", &f.folder, &session, &f.roster).unwrap();
    assert_eq!(stage.lease.generation(), generation + 1);
    assert_checkout(&session, &tree, &branch, &worktree_head);
    let status = passive_status(&f, &stage, &mut session, &cached);
    assert!(status.contains(&format!("Current worktree branch: {branch} (passive status)")));
    git(&tree, &["switch", "--detach"]);
    let status = passive_status(&f, &stage, &mut session, &cached);
    assert!(status.contains("Current worktree branch: detached HEAD (passive status)"));
    assert!(status.contains(&format!("cached branch: {branch}")));
    assert_eq!(fs::read_to_string(tree.join("src/a.txt")).unwrap(), DIRTY);
}

#[test]
fn missing_entered_checkout_never_falls_back_to_main_for_stage_updates() {
    let (f, _store) = git_fixture();
    let (mut session, proof) = f.fresh();
    let stage = f.register(proof).unwrap();
    session.configured = true;
    let (slug, tree) = create(&mut session, &f.root);
    let head = git(&tree, &["rev-parse", "HEAD"]);
    let cached = seed_cache(&f, &tree, &format!("worktree-{slug}"), &head);
    fs::write(tree.join("src/a.txt"), DIRTY).unwrap();
    drop(stage);
    drop(session);
    let displaced = f.root.with_file_name("displaced-checkout");
    fs::rename(&tree, &displaced).unwrap();
    assert!(!tree.exists());

    let mut lifecycle = Lifecycle::new(true);
    let mut session = lifecycle
        .resume_turn(&f.root, &f.path, provider(), Arc::default())
        .unwrap();
    let stage = StageSession::reopen_recovery(&f.profile, "thread", &f.folder, &session, &f.roster).unwrap();
    // Ordinary recovery can open at launch, but that is not permission to
    // send a stage update from launch. This repo has no remote even if the
    // fail-closed check regresses; the harness cannot reach GitHub.
    assert_eq!(session.root, f.root);
    let unavailable = stage_checkout(&session).unwrap_err();
    let err = stage.call(&session, &json!({"issue":ISSUE}), &f.roster).unwrap_err();
    assert_eq!(err, unavailable, "update did not refuse at checkout validation");
    let status = passive_status(&f, &stage, &mut session, &cached);
    assert!(status.starts_with("Stage checkout is unverified:"));
    assert!(!status.contains("Session checkout (recorded):"));
    assert!(status.contains("Current worktree branch: unknown (passive status)"));
    assert_eq!(git(&f.root, &["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(fs::read_to_string(f.root.join("src/a.txt")).unwrap(), "original");
    assert_eq!(fs::read_to_string(displaced.join("src/a.txt")).unwrap(), DIRTY);
}
