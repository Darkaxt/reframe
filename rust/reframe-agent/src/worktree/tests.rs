//! Transition, ownership and recovery checks with disposable repositories.
use super::*;

mod ownership;
use crate::{process, Provider};
use std::{
    fs,
    sync::Arc,
    time::{Duration, SystemTime},
};

struct Prompt<'a> {
    allow: bool,
    interactive: bool,
    seen: Vec<(String, Value)>,
    during: Box<dyn FnMut() + 'a>,
}
impl<'a> Prompt<'a> {
    fn new(allow: bool) -> Self {
        Self {
            allow,
            interactive: true,
            seen: vec![],
            during: Box::new(|| {}),
        }
    }
    fn during(action: impl FnMut() + 'a) -> Self {
        Self {
            during: Box::new(action),
            ..Self::new(true)
        }
    }
}
impl Ui for Prompt<'_> {
    fn interactive(&self) -> bool {
        self.interactive
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        self.seen.push((name.into(), input.clone()));
        (self.during)();
        self.allow
    }
    fn delta(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = process::worktree::run_git(
        root,
        args,
        true,
        Duration::from_secs(30),
        &AtomicBool::new(false),
        1024 * 1024,
    )
    .unwrap();
    assert!(out.success(), "git {args:?}: {}", out.stderr_lossy());
    out.stdout_lossy().trim().to_owned()
}

struct Fixture {
    _store: Option<TestStore>,
    _temp: tempfile::TempDir,
    root: PathBuf,
    transcript: PathBuf,
}
impl Fixture {
    fn new(repository: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        fs::create_dir(&root).unwrap();
        if repository {
            git(&root, &["init", "-b", "main"]);
            git(&root, &["config", "user.name", "Test"]);
            git(&root, &["config", "user.email", "test@example.com"]);
            fs::write(root.join("a.txt"), "original\n").unwrap();
            git(&root, &["add", "a.txt"]);
            git(&root, &["commit", "-m", "init"]);
        }
        let store = set_test_store(temp.path().join("receipts"));
        let transcript = temp.path().join(format!("{}.jsonl", Uuid::new_v4()));
        Self {
            _store: Some(store),
            _temp: temp,
            root,
            transcript,
        }
    }
    fn session(&self, resume: bool) -> Session {
        let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
        Session::open(&self.root, &self.transcript, resume, provider, Arc::default()).unwrap()
    }
    /// A new chat in the same workspace, without the earlier transcript.
    fn other(&self) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let transcript = folder.path().join(format!("{}.jsonl", Uuid::new_v4()));
        Self {
            _store: None,
            _temp: folder,
            root: self.root.clone(),
            transcript,
        }
    }
    fn history(&self) -> History {
        History::open(&self.transcript, &self.root, "chatgpt", true).unwrap()
    }
}

fn call(session: &mut Session, name: &str, input: Value, ui: &mut Prompt) -> Result<Value, String> {
    session
        .worktree_call(name, &input, ui)
        .map(|s| serde_json::from_str(&s).unwrap())
}
fn checkout(result: &Value) -> PathBuf {
    PathBuf::from(result["worktreePath"].as_str().unwrap())
}

#[test]
fn inputs_are_strict_and_allow_provider_nulls() {
    assert_eq!(enter_name(&json!({})).unwrap(), None);
    assert_eq!(enter_name(&json!({"name":null})).unwrap(), None);
    assert_eq!(enter_name(&json!({"name":"a"})).unwrap(), Some("a"));
    for bad in [json!({"name":1}), json!({"path":"x"}), json!([])] {
        assert!(enter_name(&bad).is_err());
    }
    assert_eq!(
        exit_action(&json!({"action":"remove","discard_changes":null})).unwrap(),
        (true, false)
    );
    for bad in [
        json!({}),
        json!({"action":"delete"}),
        json!({"action":"remove","discard_changes":"true"}),
        json!({"action":"keep","path":"x"}),
    ] {
        assert!(exit_action(&bad).is_err());
    }
    for _ in 0..50 {
        git::validate_slug(&generated_name()).unwrap();
    }
}

#[test]
fn git_worktree_survives_reopen_keep_and_reentry_then_removes_only_with_consent() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    let mut ui = Prompt::new(true);
    let entered = call(&mut session, "EnterWorktree", json!({"name":"team/one"}), &mut ui).unwrap();
    let path = checkout(&entered);
    assert_eq!(entered["worktreeBranch"], "worktree-team+one");
    assert_eq!(ui.seen[0].1["worktreeBranch"], "worktree-team+one");
    assert_eq!(session.root, path);
    assert_eq!(session.history.launch_root(), fixture.root);
    assert_eq!(session.worktree_status()["state"], "active");
    assert!(call(&mut session, "EnterWorktree", json!({}), &mut ui)
        .unwrap_err()
        .contains("Already"));

    session
        .history
        .append(
            "chatgpt",
            json!({"role":"user","content":"summary"}),
            "compact_boundary",
        )
        .unwrap();
    drop(session);
    let mut session = fixture.session(true);
    assert_eq!(session.root, path);
    assert!(!session
        .history
        .messages
        .iter()
        .any(|m| m.to_string().contains("worktree")));

    fs::write(path.join("new.txt"), "work").unwrap();
    let refused = call(&mut session, "ExitWorktree", json!({"action":"remove"}), &mut ui).unwrap_err();
    assert!(refused.contains("1 uncommitted file"), "{refused}");
    assert_eq!(ui.seen.len(), 1);
    call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    assert_eq!(session.root, fixture.root);
    assert!(path.join("new.txt").is_file());
    drop(session);

    let mut session = fixture.session(true);
    assert_eq!(session.root, fixture.root);
    assert_eq!(session.worktree_status()["retained"][0]["name"], "team/one");
    let again = call(&mut session, "EnterWorktree", json!({"name":"team/one"}), &mut ui).unwrap();
    assert_eq!(checkout(&again), path);

    let discard = json!({"action":"remove","discard_changes":true});
    let mut no = Prompt::new(false);
    assert!(call(&mut session, "ExitWorktree", discard.clone(), &mut no).is_err());
    assert_eq!(session.root, path);
    let removed = call(&mut session, "ExitWorktree", discard, &mut ui).unwrap();
    assert_eq!(removed["discardedFiles"], 1);
    assert!(!path.exists());
    assert_eq!(git(&fixture.root, &["branch", "--list", "worktree-*"]), "");
    assert_eq!(session.root, fixture.root);
    assert_eq!(session.worktree_status()["state"], "none");
    assert!(call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui)
        .unwrap_err()
        .starts_with("No-op"));
}

#[test]
fn nothing_changes_without_consent_or_an_interactive_main_session() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    let before = fs::read(&fixture.transcript).unwrap();
    assert!(call(
        &mut session,
        "EnterWorktree",
        json!({"name":"a"}),
        &mut Prompt::new(false)
    )
    .is_err());
    let mut unattended = Prompt::new(true);
    unattended.interactive = false;
    assert!(call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut unattended).is_err());
    session.history.plan.transition(true);
    assert!(call(
        &mut session,
        "EnterWorktree",
        json!({"name":"a"}),
        &mut Prompt::new(true)
    )
    .is_err());
    assert!(!fixture.root.join(".openclaude").exists());
    assert_eq!(fs::read(&fixture.transcript).unwrap(), before);
}

#[test]
fn an_edit_during_approval_stops_removal() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    let entered = call(
        &mut session,
        "EnterWorktree",
        json!({"name":"a"}),
        &mut Prompt::new(true),
    )
    .unwrap();
    let path = checkout(&entered);
    fs::write(path.join("a.txt"), "one\n").unwrap();
    let edited = path.join("a.txt");
    // Same number of changed files, different content.
    let mut ui = Prompt::during(move || fs::write(&edited, "two two\n").unwrap());
    let error = call(
        &mut session,
        "ExitWorktree",
        json!({"action":"remove","discard_changes":true}),
        &mut ui,
    )
    .unwrap_err();
    assert!(error.contains("changed during approval"), "{error}");
    assert_eq!(session.root, path);
    assert_eq!(fs::read_to_string(path.join("a.txt")).unwrap(), "two two\n");
}

#[test]
fn copies_and_forks_never_inherit_ownership() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    session
        .history
        .append("chatgpt", json!({"role":"user","content":"start"}), "")
        .unwrap();
    call(
        &mut session,
        "EnterWorktree",
        json!({"name":"a"}),
        &mut Prompt::new(true),
    )
    .unwrap();
    session
        .history
        .append("chatgpt", json!({"role":"assistant","content":"done"}), "")
        .unwrap();
    let leaf = session.history.parent.clone().unwrap();
    drop(session);

    let other = fixture.root.parent().unwrap().join("copy");
    fs::create_dir(&other).unwrap();
    let copy = other.join(fixture.transcript.file_name().unwrap());
    fs::copy(&fixture.transcript, &copy).unwrap();
    let fork = other.join(format!("{}.jsonl", Uuid::new_v4()));
    crate::fork_session(&fixture.transcript, &fork, &fixture.root, "chatgpt", &leaf, false).unwrap();
    for path in [copy, fork] {
        let history = History::open(&path, &fixture.root, "chatgpt", true).unwrap();
        assert!(history.worktree.saved().active.is_null());
        assert!(history.worktree.foreign().is_some());
        let root = restore_root(&history, &fixture.root, &AtomicBool::new(false)).unwrap();
        assert_eq!(root, fixture.root);
        assert!(history.worktree.recovery().unwrap().contains("does not own"));
    }
    assert!(!fixture.history().worktree.saved().active.is_null());
}

#[test]
fn interrupted_enter_is_closed_once_and_needs_acknowledgement() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    session
        .history
        .append(
            "chatgpt",
            json!({"role":"assistant","content":[{"type":"tool_use","id":"t","name":"EnterWorktree","input":{}}]}),
            "",
        )
        .unwrap();
    let partial = fixture.root.join("partial");
    let next = Snapshot {
        operation: json!({"id":"1","action":"enter","backend":"git","worktree_path":partial,"branch":"worktree-x"}),
        ..Default::default()
    };
    session.save_worktree(next).unwrap();
    drop(session);
    fs::create_dir(&partial).unwrap();

    let mut session = fixture.session(true);
    let result = &session.history.messages.last().unwrap()["content"][0];
    assert_eq!(result["is_error"], true);
    assert!(result["content"].as_str().unwrap().contains("Nothing was replayed"));
    let messages = session.history.messages.len();
    assert_eq!(session.root, fixture.root);
    assert_eq!(session.worktree_status()["state"], "recovery");
    let mut ui = Prompt::new(true);
    for (name, input) in [
        ("EnterWorktree", json!({"name":"b"})),
        ("ExitWorktree", json!({"action":"remove","discard_changes":true})),
    ] {
        assert!(call(&mut session, name, input, &mut ui).is_err());
    }
    assert!(ui.seen.is_empty());
    call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    assert!(partial.is_dir());
    drop(session);
    let session = fixture.session(true);
    assert_eq!(session.history.messages.len(), messages);
    assert_eq!(session.worktree_status()["state"], "none");
}

#[test]
fn a_replaced_checkout_is_neither_entered_nor_removed() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    let entered = call(
        &mut session,
        "EnterWorktree",
        json!({"name":"a"}),
        &mut Prompt::new(true),
    )
    .unwrap();
    let path = checkout(&entered);
    drop(session);
    fs::rename(&path, path.with_file_name("moved")).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("other.txt"), "someone else").unwrap();
    let mut session = fixture.session(true);
    assert_eq!(session.root, fixture.root);
    let mut ui = Prompt::new(true);
    let discard = json!({"action":"remove","discard_changes":true});
    assert!(call(&mut session, "ExitWorktree", discard, &mut ui).is_err());
    call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    assert!(call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut ui).is_err());
    assert!(path.join("other.txt").is_file());
}

#[test]
fn hook_worktrees_use_no_git_and_are_removed_only_by_their_hook() {
    let fixture = Fixture::new(false);
    let made = fixture.root.parent().unwrap().join("made");
    let shell = made.display().to_string().replace('\\', "/");
    let config = |remove: &str| {
        json!({"hooks":{
            "WorktreeCreate":[{"hooks":[{"type":"command","command":format!("cat > create.json; mkdir '{shell}' && printf '%s' '{shell}'")}]}],
            "WorktreeRemove":[{"hooks":[{"type":"command","command":remove}]}]
        }})
    };
    let mut session = fixture.session(false);
    session.extensions =
        process::Extensions::open(&fixture.root, &config("cat > remove.json; exit 2"), &session.cancel).unwrap();
    let mut ui = Prompt::new(true);
    let entered = call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap();
    assert!(entered.get("worktreeBranch").is_none());
    let sent: Value = serde_json::from_slice(&fs::read(fixture.root.join("create.json")).unwrap()).unwrap();
    assert_eq!(sent["name"], "a");
    assert!(call(&mut session, "ExitWorktree", json!({"action":"remove"}), &mut ui)
        .unwrap_err()
        .contains("no baseline"));
    let discard = json!({"action":"remove","discard_changes":true});
    // A failed hook leaves the checkout, and the session returns without claiming success.
    assert!(call(&mut session, "ExitWorktree", discard.clone(), &mut ui)
        .unwrap_err()
        .contains("not removed"));
    assert!(made.is_dir());
    assert_eq!(session.root, fixture.root);
    let sent: Value = serde_json::from_slice(&fs::read(fixture.root.join("remove.json")).unwrap()).unwrap();
    assert_eq!(
        Path::new(sent["cwd"].as_str().unwrap()).canonicalize().unwrap(),
        fixture.root.canonicalize().unwrap()
    );

    session.extensions =
        process::Extensions::open(&fixture.root, &config(&format!("rmdir '{shell}'")), &session.cancel).unwrap();
    // Re-entry must not run the create hook: mkdir would fail.
    call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap();
    let removed = call(&mut session, "ExitWorktree", discard, &mut ui).unwrap();
    assert!(removed.get("discardedFiles").is_none());
    assert!(!made.exists());
}

#[test]
fn hook_paths_must_be_one_separate_absolute_directory() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    let good = temp.path().join("good");
    let file = temp.path().join("file");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&good).unwrap();
    fs::write(&file, "").unwrap();
    let check = |raw: &str, started| hooks::check_reported(raw, &[&root], started);
    let show = |p: &Path| p.display().to_string();
    let now = SystemTime::now();
    let created = fs::metadata(&good).unwrap().created().unwrap();
    assert!(
        check(&format!(" {}\r\n", show(&good)), created - Duration::from_secs(1))
            .unwrap()
            .created_during_hook
    );
    for started in [created, created + Duration::from_secs(1)] {
        assert!(!check(&show(&good), started).unwrap().created_during_hook);
    }
    for bad in [
        String::new(),
        "relative/path".into(),
        show(&root),
        show(temp.path()),
        show(&file),
        show(&temp.path().join("missing")),
        format!("{}\n{}", show(&good), show(&root)),
    ] {
        assert!(check(&bad, now).is_err(), "{bad}");
    }
}

#[test]
fn a_checkout_lease_is_shared_only_within_its_conversation() {
    let fixture = Fixture::new(false);
    let id = file_identity(&fixture.root).unwrap();
    let take = |who| Lease::acquire(&id, who, Role::Owner);
    let first = take("one").unwrap();
    let second = take("one").unwrap();
    assert!(take("two").is_err());
    assert!(Lease::acquire(&id, "one", Role::Consumer).is_err());
    drop(first);
    assert!(take("two").is_err());
    drop(second.lend("two", Role::Consumer));
    assert!(second.held_for("one", Role::Owner));
    second.lend("two", Role::Consumer).commit();
    assert!(second.held_for("two", Role::Consumer));
    drop(second);
    assert!(take("two").is_ok());
}

#[test]
fn a_new_chat_reuses_a_kept_name_without_setup_or_removal_rights() {
    let owner = Fixture::new(true);
    git(&owner.root, &["branch", "-m", "trunk"]);
    let mut session = owner.session(false);
    let mut ui = Prompt::new(true);
    let entered = call(&mut session, "EnterWorktree", json!({"name":"team/one"}), &mut ui).unwrap();
    let path = checkout(&entered);
    fs::write(path.join("note.txt"), "unfinished").unwrap();
    git(&path, &["add", "note.txt"]);
    git(&path, &["commit", "-m", "work"]);
    let tip = git(&path, &["rev-parse", "HEAD"]);

    let guest = owner.other();
    let mut second = guest.session(false);
    // Occupied: there is no receipt yet, and the existing path is not adopted.
    assert!(call(&mut second, "EnterWorktree", json!({"name":"team/one"}), &mut ui).is_err());
    call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    call(&mut session, "EnterWorktree", json!({"name":"team/one"}), &mut ui).unwrap();
    let busy = call(&mut second, "EnterWorktree", json!({"name":"team/one"}), &mut ui).unwrap_err();
    assert!(busy.contains("in use"), "{busy}");
    call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    drop(session);
    let hidden = owner.transcript.with_extension("away");
    fs::rename(&owner.transcript, &hidden).unwrap();

    let reused = call(&mut second, "EnterWorktree", json!({"name":"team/one"}), &mut ui).unwrap();
    assert_eq!(checkout(&reused), path);
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), tip);
    let status = second.worktree_status();
    assert_eq!(status["role"], "consumer");
    assert_eq!(status["canRemove"], false);
    assert_eq!(status["originalBranch"], "trunk");
    assert_ne!(status["baselineCommit"], json!(tip));
    let discard = json!({"action":"remove","discard_changes":true});
    for restart in [false, true] {
        if restart {
            drop(second);
            second = guest.session(true);
            assert_eq!(second.root, path);
        }
        let prompts = ui.seen.len();
        assert!(call(&mut second, "ExitWorktree", discard.clone(), &mut ui)
            .unwrap_err()
            .contains("does not own"));
        assert_eq!(ui.seen.len(), prompts);
    }

    // The owner cannot take it back or remove it while the guest works there.
    fs::rename(&hidden, &owner.transcript).unwrap();
    let mut session = owner.session(true);
    assert!(call(&mut session, "EnterWorktree", json!({"name":"team/one"}), &mut ui).is_err());
    call(&mut second, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    assert_eq!(second.worktree_status()["retained"], json!([]));
    call(&mut session, "EnterWorktree", json!({"name":"team/one"}), &mut ui).unwrap();
    call(&mut session, "ExitWorktree", discard, &mut ui).unwrap();
    assert!(!path.exists());
    assert!(retained::find(&file_identity(&owner.root).unwrap(), "team/one")
        .unwrap()
        .is_none());
}

#[test]
fn reuse_refuses_a_replaced_checkout_or_one_on_another_branch() {
    let owner = Fixture::new(true);
    let mut session = owner.session(false);
    let mut ui = Prompt::new(true);
    let entered = call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap();
    let path = checkout(&entered);
    call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    let guest = owner.other();
    let mut second = guest.session(false);
    git(&path, &["switch", "-c", "elsewhere"]);
    let error = call(&mut second, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap_err();
    assert!(error.contains("branch changed"), "{error}");
    git(&path, &["switch", "worktree-a"]);
    fs::rename(&path, path.with_file_name("moved")).unwrap();
    fs::create_dir(&path).unwrap();
    let error = call(&mut second, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap_err();
    assert!(error.contains("replaced"), "{error}");
    assert_eq!(second.root, owner.root);
}

#[test]
fn an_in_place_branch_takes_the_checkout_over_but_never_the_right_to_remove_it() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    let entered = call(
        &mut session,
        "EnterWorktree",
        json!({"name":"a"}),
        &mut Prompt::new(true),
    )
    .unwrap();
    let path = checkout(&entered);
    let branch = fixture.other();
    let mut target = History::open(&branch.transcript, &fixture.root, "chatgpt", false).unwrap();
    bind_branch(&session, &mut target).unwrap();
    let cancel = AtomicBool::new(false);
    let lease = session.worktree_lease();
    // A failed switch gives the checkout back.
    let (_, handover) = switch_root(&target, &fixture.root, lease.as_ref(), &cancel).unwrap();
    assert_eq!(session.worktree_status()["canRemove"], false);
    drop(handover);
    assert_eq!(session.worktree_status()["canRemove"], true);

    let (root, handover) = switch_root(&target, &fixture.root, lease.as_ref(), &cancel).unwrap();
    handover.unwrap().commit();
    assert_eq!(root, path);
    drop((session, lease, target));
    let session = branch.session(true);
    assert_eq!(session.root, path);
    assert_eq!(session.worktree_status()["role"], "consumer");
    // The owner is told, and stays out, while the branch works there.
    let owner = fixture.session(true);
    assert_eq!(owner.root, fixture.root);
    assert_eq!(owner.worktree_status()["state"], "recovery");
}

#[test]
fn history_rows_report_active_and_cleared_worktrees() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    let mut ui = Prompt::new(true);
    call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap();
    call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    let head = git(&fixture.root, &["rev-parse", "HEAD"]);
    let views: Vec<Value> = fs::read_to_string(&fixture.transcript)
        .unwrap()
        .lines()
        .filter_map(|line| project_row(&serde_json::from_str::<Value>(line).unwrap()["agentWorktree"]))
        .collect();
    let states: Vec<_> = views.iter().map(|v| v["state"].as_str().unwrap()).collect();
    assert_eq!(states, ["interrupted", "active", "cleared"]);
    for view in &views[1..] {
        assert_eq!(view["name"], "a");
        assert_eq!(view["originalBranch"], "main");
        assert_eq!(view["originalHead"], json!(head));
        assert!(!view.to_string().contains("identity"));
    }
}

#[test]
fn a_mixed_interrupted_batch_reports_unknown_siblings_but_others_still_refuse() {
    let fixture = Fixture::new(false);
    let batch = |names: &[&str]| {
        let calls: Vec<Value> = names
            .iter()
            .map(|n| json!({"type":"tool_use","id":format!("id-{n}"),"name":n,"input":{}}))
            .collect();
        json!({"role":"assistant","content":calls})
    };
    let mut history = History::open(&fixture.transcript, &fixture.root, "chatgpt", false).unwrap();
    history
        .append("chatgpt", batch(&["Bash", "EnterWorktree", "Exec"]), "")
        .unwrap();
    drop(history);
    let mut history = fixture.history();
    let results = history.messages.last().unwrap()["content"].as_array().unwrap().clone();
    assert_eq!(results.len(), 3);
    assert!(results.iter().all(|r| r["is_error"] == true));
    assert!(results[0]["content"].as_str().unwrap().contains("effects are unknown"));
    assert!(results[2]["content"].as_str().unwrap().contains("Exec approval"));
    history.append("chatgpt", batch(&["Bash"]), "").unwrap();
    drop(history);
    assert!(History::open(&fixture.transcript, &fixture.root, "chatgpt", true).is_err());
}

#[test]
fn http_hooks_ask_for_the_exact_request_and_denial_changes_nothing() {
    struct Deny(Vec<Value>);
    impl Ui for Deny {
        fn approve(&mut self, _: &str, input: &Value) -> bool {
            self.0.push(input.clone());
            input.get("url").is_none()
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    let config =
        json!({"hooks":{"WorktreeCreate":[{"hooks":[{"type":"http","url":"https://hooks.example.test/wt"}]}]}});
    session.extensions = process::Extensions::open(&fixture.root, &config, &session.cancel).unwrap();
    let before = fs::read(&fixture.transcript).unwrap();
    let mut ui = Deny(vec![]);
    assert!(session
        .worktree_call("EnterWorktree", &json!({"name":"a"}), &mut ui)
        .is_err());
    let request = ui.0.last().unwrap();
    assert_eq!(request["url"], "https://hooks.example.test/wt");
    assert_eq!(request["payload"]["name"], "a");
    assert_eq!(request["payload"]["hook_event_name"], "WorktreeCreate");
    assert_eq!(fs::read(&fixture.transcript).unwrap(), before);
    assert_eq!(session.root, fixture.root);
    assert!(!fixture.root.join(".openclaude").exists());
}

fn link(from: &Path, to: &Path) {
    let done = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([from, to])
        .output()
        .unwrap();
    assert!(done.status.success());
}
fn tracked_folder(fixture: &Fixture) -> PathBuf {
    let sub = fixture.root.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("b.txt"), "b\n").unwrap();
    git(&fixture.root, &["add", "sub"]);
    git(&fixture.root, &["commit", "-m", "sub"]);
    sub
}

#[test]
fn a_changed_directory_survives_reopening_and_never_leaves_the_workspace() {
    let fixture = Fixture::new(true);
    let sub = tracked_folder(&fixture);
    let outside = fixture.root.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::create_dir_all(fixture.root.join(".openclaude/worktrees/x")).unwrap();
    link(&fixture.root.join("way-out"), &outside);
    let mut session = fixture.session(false);
    let mut ui = Prompt::new(true);
    let before = fs::read(&fixture.transcript).unwrap();
    for bad in [
        "..",
        "missing",
        "a.txt",
        "way-out",
        ".openclaude/worktrees/x",
        outside.to_str().unwrap(),
    ] {
        assert!(session.change_directory(bad, &mut ui).is_err(), "{bad}");
    }
    let mut unattended = Prompt::new(true);
    unattended.interactive = false;
    assert!(session.change_directory("sub", &mut unattended).is_err());
    assert_eq!(session.root, fixture.root);
    assert_eq!(fs::read(&fixture.transcript).unwrap(), before);

    session.change_directory("sub", &mut ui).unwrap();
    assert_eq!(session.root, sub);
    let shown = session.change_directory("", &mut ui).unwrap();
    assert!(shown.ends_with(&sub.display().to_string()), "{shown}");
    drop(session);
    let mut session = fixture.session(true);
    assert_eq!(session.root, sub);
    assert_eq!(session.history.launch_root(), fixture.root);
    assert_eq!(session.worktree_status()["state"], "none");
    session.change_directory("..", &mut ui).unwrap();
    assert_eq!(session.root, fixture.root);
    session.change_directory("sub", &mut ui).unwrap();
    drop(session);

    // Another folder under the same name is not the one that was chosen.
    fs::rename(&sub, fixture.root.join("old")).unwrap();
    fs::create_dir(&sub).unwrap();
    let mut session = fixture.session(true);
    assert_eq!(session.root, fixture.root);
    assert!(session.worktree_guidance().contains("replaced"));
    session.change_directory("sub", &mut ui).unwrap();
    assert_eq!(session.worktree_guidance(), "");
}

#[test]
fn leaving_a_worktree_returns_to_the_directory_it_was_entered_from() {
    let fixture = Fixture::new(true);
    let sub = tracked_folder(&fixture);
    let mut session = fixture.session(false);
    let mut ui = Prompt::new(true);
    session.change_directory("sub", &mut ui).unwrap();
    let entered = call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap();
    let path = checkout(&entered);
    assert_eq!(session.root, path);
    assert!(session.change_directory(sub.to_str().unwrap(), &mut ui).is_err());
    session.change_directory("sub", &mut ui).unwrap();
    drop(session);
    let mut session = fixture.session(true);
    assert_eq!(session.root, path.join("sub"));
    let status = session.worktree_status();
    assert_eq!(status["path"], json!(path));
    assert_eq!(status["cwd"], json!(path.join("sub")));
    assert_eq!(status["originalCwd"], json!(sub));
    let kept = call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    assert_eq!(kept["originalCwd"], json!(sub));
    drop(session);

    let mut session = fixture.session(true);
    assert_eq!(session.root, sub);
    call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap();
    session.change_directory("sub", &mut ui).unwrap();
    // A lost return directory must not trap the session in the worktree.
    fs::remove_dir_all(&sub).unwrap();
    call(&mut session, "ExitWorktree", json!({"action":"remove"}), &mut ui).unwrap();
    assert!(!path.exists());
    assert_eq!(session.root, fixture.root);
    drop(session);
    assert_eq!(fixture.session(true).root, fixture.root);
}

#[test]
fn an_acknowledged_owner_shares_only_a_checkout_that_still_verifies() {
    let fixture = Fixture::new(true);
    let main = file_identity(&fixture.root).unwrap();
    let mut session = fixture.session(false);
    let mut ui = Prompt::new(true);
    for (name, intact) in [("a", true), ("b", false)] {
        let entered = call(&mut session, "EnterWorktree", json!({"name":name}), &mut ui).unwrap();
        session.history.worktree.set_lease(None);
        session.history.worktree.set_recovery(Some("test".into()));
        if !intact {
            let path = checkout(&entered);
            fs::rename(&path, path.with_file_name("moved")).unwrap();
        }
        call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
        assert_eq!(retained::find(&main, name).unwrap().is_some(), intact);
        assert_eq!(session.root, fixture.root);
    }
}

#[test]
fn scoped_git_options_are_saved_but_decided_again() {
    let fixture = Fixture::new(true);
    fs::create_dir(fixture.root.join(".husky")).unwrap();
    let mut session = fixture.session(false);
    let mut ui = Prompt::new(true);
    assert!(session.active_scoped_git().unwrap().is_none());
    let entered = call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap();
    drop(session);
    let mut session = fixture.session(true);
    let (path, scope) = session.active_scoped_git().unwrap().unwrap();
    assert_eq!(path, checkout(&entered));
    assert!(scope.long_paths);
    assert!(scope.hooks_path.as_deref().unwrap().ends_with(".husky"));
    let hint = session.worktree_status()["manualGit"].as_str().unwrap().to_owned();
    assert!(hint.contains("core.hooksPath"), "{hint}");
    session.worktree_settings = json!({"autoConfigureLongPaths":false});
    assert!(!session.active_scoped_git().unwrap().unwrap().1.long_paths);
    session.worktree_settings = Value::Null;

    // A saved record cannot name another hook directory or its own command line.
    let good = session.history.worktree.saved().clone();
    let mut forged = good.clone();
    forged.active["scoped_git"]["manual_invocation"] = json!("evil");
    session.save_worktree(forged.clone()).unwrap();
    let scope = session.active_scoped_git().unwrap().unwrap().1;
    assert_eq!(scope.manual_invocation.as_deref(), Some(hint.as_str()));
    let other = fixture.root.parent().unwrap().join("hooks");
    fs::create_dir(&other).unwrap();
    forged.active["scoped_git"]["hooks_path"] = json!(other);
    session.save_worktree(forged).unwrap();
    assert!(session.active_scoped_git().is_err());
    session.save_worktree(good).unwrap();

    git(&fixture.root, &["config", "core.hooksPath", "custom"]);
    let scope = session.active_scoped_git().unwrap().unwrap().1;
    assert!(scope.hooks_path.is_none() && scope.custom_hooks_path_preserved);
    git(&fixture.root, &["config", "--unset", "core.hooksPath"]);

    let kept = call(&mut session, "ExitWorktree", json!({"action":"keep"}), &mut ui).unwrap();
    assert!(kept["message"].as_str().unwrap().contains(&hint));
    assert!(session.active_scoped_git().unwrap().is_none());
    let main = file_identity(&fixture.root).unwrap();
    let receipt = retained::find(&main, "a").unwrap().unwrap();
    assert!(receipt["scoped_git"]["hooks_path"]
        .as_str()
        .unwrap()
        .ends_with(".husky"));
}

#[test]
fn the_exit_summary_never_calls_an_unknown_checkout_clean() {
    let fixture = Fixture::new(true);
    let mut session = fixture.session(false);
    let mut ui = Prompt::new(true);
    assert_eq!(session.worktree_exit_summary()["state"], "none");
    let entered = call(&mut session, "EnterWorktree", json!({"name":"a"}), &mut ui).unwrap();
    let path = checkout(&entered);
    let saved = fs::read(&fixture.transcript).unwrap();
    // Closing after a cancelled turn must still get an answer.
    session.cancel.store(true, Ordering::Release);
    let clean = session.worktree_exit_summary();
    assert_eq!(clean["state"], "clean", "{clean}");
    assert_eq!(clean["canRemove"], true);
    assert_eq!(clean["discardRequired"], false);
    fs::write(path.join("new.txt"), "work").unwrap();
    let changed = session.worktree_exit_summary();
    assert_eq!(changed["state"], "changed");
    assert_eq!((&changed["files"], &changed["commits"]), (&json!(1), &json!(0)));
    assert_eq!(changed["discardRequired"], true);

    fs::rename(&path, path.with_file_name("moved")).unwrap();
    fs::create_dir(&path).unwrap();
    let unknown = session.worktree_exit_summary();
    assert_eq!(unknown["state"], "unknown");
    assert_eq!(unknown["canRemove"], false);
    assert_eq!(unknown["discardRequired"], true);
    assert!(unknown["files"].is_null() && unknown["reason"].is_string());
    assert_eq!(fs::read(&fixture.transcript).unwrap(), saved);
}

#[test]
fn an_in_place_branch_keeps_the_directory_but_a_copy_starts_at_the_launch_directory() {
    let fixture = Fixture::new(true);
    let sub = tracked_folder(&fixture);
    let mut session = fixture.session(false);
    session.change_directory("sub", &mut Prompt::new(true)).unwrap();
    let branch = fixture.other();
    let mut target = History::open(&branch.transcript, &fixture.root, "chatgpt", false).unwrap();
    bind_branch(&session, &mut target).unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(restore_root(&target, &fixture.root, &cancel).unwrap(), sub);
    drop(session);
    let other = fixture.root.parent().unwrap().join("copy");
    fs::create_dir(&other).unwrap();
    let copy = other.join(fixture.transcript.file_name().unwrap());
    fs::copy(&fixture.transcript, &copy).unwrap();
    let history = History::open(&copy, &fixture.root, "chatgpt", true).unwrap();
    assert_eq!(restore_root(&history, &fixture.root, &cancel).unwrap(), fixture.root);
}

#[cfg(windows)]
mod managed_git;
