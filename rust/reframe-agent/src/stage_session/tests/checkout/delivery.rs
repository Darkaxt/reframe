use super::*;
use reframe_stage::{Error, Gh};

const ENDPOINT: &str = "repos/fixture/checkout/issues/42";
const FROM_B: &str = "Continue work queued in B";
const FROM_A: &str = "Continue work on main";

struct Remote {
    offline: Cell<bool>,
    bodies: RefCell<Vec<String>>,
}

impl Gh for Remote {
    fn request(&self, args: &[&str], _: Option<&Path>, input: Option<&Value>) -> Result<Value, Error> {
        if self.offline.get() {
            return Err(Error::Offline);
        }
        Ok(match args {
            ["api", ENDPOINT] => json!({
                "html_url": "https://github.com/fixture/checkout/issues/42",
                "number": 42,
                "title": "Checkout delivery",
                "milestone": {"number": 1},
                "labels": [{"name": "stage"}],
                "state": "open",
                "author_association": "OWNER",
                "user": {"login": "fixture"},
                "body": self.bodies.borrow().last().unwrap(),
            }),
            ["api", "repos/fixture/checkout"] => json!({"visibility": "public"}),
            ["api", "--paginate", "--slurp", "repos/fixture/checkout/issues/42/comments?per_page=100"] => {
                json!([[]])
            }
            ["api", "--paginate", "--slurp", path]
                if path.starts_with("repos/fixture/checkout/commits/")
                    && path.ends_with("/check-runs?per_page=100") =>
            {
                json!([{"check_runs": []}])
            }
            ["api", "-X", "PATCH", ENDPOINT, "--input", "-"] => {
                self.bodies
                    .borrow_mut()
                    .push(input.unwrap()["body"].as_str().unwrap().to_owned());
                json!({})
            }
            ["api", "graphql", ..] => {
                let edits: Vec<_> = self
                    .bodies
                    .borrow()
                    .iter()
                    .rev()
                    .map(|body| json!({"diff": body}))
                    .collect();
                json!({"data": {"repository": {"issue": {"userContentEdits": {"nodes": edits}}}}})
            }
            _ => panic!("unexpected GitHub request: {args:?}"),
        })
    }
}

struct Audits<'a> {
    roster: &'a Roster,
    main: (&'a Path, &'a str),
    worktree: (&'a Path, &'a str),
}

impl HostServices for Audits<'_> {
    fn read_threads(&self, profile: &Path) -> Result<Vec<Value>, String> {
        self.roster.read_threads(profile)
    }

    fn stage_verdict(&self, _: &Path, checkout: &Path) -> Option<String> {
        let at = checkout.canonicalize().unwrap();
        if at == self.main.0.canonicalize().unwrap() {
            Some(format!("AUTHORIZE at {}", self.main.1))
        } else {
            assert_eq!(at, self.worktree.0.canonicalize().unwrap());
            Some(format!("HOLD at {}", self.worktree.1))
        }
    }

    fn stage_task(&self, _: &Path, _: &str, _: &str, _: &str) -> Option<String> {
        None
    }
}

// Same live claim, observer and resolved checkout as StageSession::call, with
// only the external GitHub and host services replaced. Never invokes the CLI.
fn update(stage: &StageSession, session: &Session, raw: Value, remote: &Remote, host: &Audits<'_>) -> String {
    reframe_stage::call_session_with_gh(
        &stage.profile,
        &stage.lease,
        &stage.claim(session).unwrap(),
        &OBSERVER,
        &stage_checkout(session).unwrap(),
        &raw,
        remote,
        host,
    )
    .unwrap()
}

#[test]
fn offline_worktree_update_after_keep_and_restart_is_not_attributed_to_main() {
    let (f, _store) = git_fixture();
    let (mut session, proof) = f.fresh();
    let stage = f.register(proof).unwrap();
    let generation = stage.lease.generation();
    let main_head = git(&f.root, &["rev-parse", "HEAD"]);
    session.configured = true;
    let (slug, tree) = create(&mut session, &f.root);
    // Add the shared origin only after network-free creation. Stage uses it for
    // local identity checks; all GitHub requests below go through Remote.
    git(
        &f.root,
        &["remote", "add", "origin", "https://github.com/fixture/checkout.git"],
    );
    let branch = format!("worktree-{slug}");
    fs::write(tree.join("src/a.txt"), "only in B").unwrap();
    commit(&tree, "worktree-only commit");
    let worktree_head = git(&tree, &["rev-parse", "HEAD"]);
    assert_ne!(main_head, worktree_head);
    assert_checkout(&session, &tree, &branch, &worktree_head);
    let host = Audits {
        roster: &f.roster,
        main: (&f.root, &main_head),
        worktree: (&tree, &worktree_head),
    };
    let remote = Remote {
        offline: Cell::new(false),
        bodies: RefCell::new(vec![
            "## Objective\nVerify checkout provenance\n\n## Criteria\n- [ ] R1 Verify delivery\n".into(),
        ]),
    };
    update(&stage, &session, json!({"issue": ISSUE}), &remote, &host);
    remote.offline.set(true);
    assert!(update(&stage, &session, json!({"next": FROM_B}), &remote, &host).contains("update queued"));
    let dir = record::dir(&f.profile);
    let queued_snapshot = stage.inspect(&session, &f.roster).unwrap().unwrap();
    let queued = queued_snapshot.record();
    assert_eq!(queued.issue, ISSUE);
    assert_eq!(queued.checkout.canonicalize().unwrap(), tree.canonicalize().unwrap());
    let [pending] = queued.pending.as_slice() else {
        panic!("expected one queued update")
    };
    assert!(!pending.started);
    let cached = serde_json::to_value(queued).unwrap();
    let saved = &cached["pending"][0];
    assert_eq!(saved["session_origin"]["generation"], generation);
    let snapshot = &saved["checkout_snapshot"]["Verified"];
    assert_eq!(snapshot["checkout"], json!(queued.checkout));
    assert_eq!(
        snapshot["head"],
        json!({"reference": format!("refs/heads/{branch}"), "oid": worktree_head})
    );
    assert_eq!(snapshot["audit"], json!({"verdict": "HOLD", "oid": worktree_head}));
    assert!(passive_status(&f, &stage, &mut session, &cached).contains("Current worktree branch:"));

    fs::write(tree.join("src/a.txt"), DIRTY).unwrap();
    let mut choice = Choice(Some(("ExitWorktree", "leave the worktree and keep it on disk")), None);
    session
        .call("ExitWorktree", &json!({"action": "keep"}), "keep", &mut choice, false)
        .unwrap();
    assert_eq!(choice.1.unwrap()["worktreeBranch"], branch);
    assert_checkout(&session, &f.root, "main", &main_head);
    let status_before = passive_status(&f, &stage, &mut session, &cached);
    drop(stage);
    drop(session);

    let mut lifecycle = Lifecycle::new(true);
    let mut session = lifecycle
        .resume_turn(&f.root, &f.path, provider(), Arc::default())
        .unwrap();
    let stage = StageSession::reopen_recovery(&f.profile, "thread", &f.folder, &session, &f.roster).unwrap();
    assert_eq!(stage.lease.generation(), generation + 1);
    assert_checkout(&session, &f.root, "main", &main_head);
    let status = passive_status(&f, &stage, &mut session, &cached);
    assert_eq!(status, status_before);
    assert!(!status.contains("Current worktree branch:"));
    assert_eq!(remote.bodies.borrow().len(), 1);

    // Updating from A changes the selection before draining, so the first edit
    // must use B's historical facts even though a valid A audit is available.
    remote.offline.set(false);
    let reply = update(&stage, &session, json!({"next": FROM_A}), &remote, &host);
    assert!(reply.starts_with(&format!("Updated {ISSUE}.")), "{reply}");
    let bodies = remote.bodies.borrow();
    let [_, from_b, from_a] = bodies.as_slice() else {
        panic!("expected two edits: {bodies:?}")
    };
    assert!(from_b.contains(FROM_B), "{from_b}");
    assert!(
        from_b.contains(&format!("**Audit:** HOLD at {worktree_head} (stale)")),
        "{from_b}"
    );
    assert!(
        from_b.contains(&format!("**Commit:** {} (historical)", &worktree_head[..12])),
        "{from_b}"
    );
    assert!(
        !from_b.contains("**Branch:**") && !from_b.contains("AUTHORIZE"),
        "{from_b}"
    );
    assert!(
        from_a.contains(FROM_A) && from_a.contains("**Branch:** main"),
        "{from_a}"
    );
    assert!(
        from_a.contains(&format!("**Audit:** AUTHORIZE at {main_head}")),
        "{from_a}"
    );
    assert!(!from_a.contains("HOLD") && !from_a.contains("(historical)"), "{from_a}");
    let drained_snapshot = stage.inspect(&session, &f.roster).unwrap().unwrap();
    let drained = drained_snapshot.record();
    assert_eq!(drained.issue, ISSUE);
    assert_eq!(drained.owner_epoch, queued.owner_epoch);
    assert_eq!(drained.checkout.canonicalize().unwrap(), f.root.canonicalize().unwrap());
    assert_eq!(drained.branch, "main");
    assert_eq!(drained.commit, main_head);
    assert!(drained.pending.is_empty() && drained.last_error.is_empty());
    assert!(!dir.join("pending.flag").exists());
    assert_eq!(fs::read_to_string(tree.join("src/a.txt")).unwrap(), DIRTY);
}
