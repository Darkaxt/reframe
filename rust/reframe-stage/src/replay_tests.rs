use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use serde_json::json;

use super::audit_tests::{init_git_repo, ScriptedGh};
use super::tests::{tests_support::TestHost, Profile, ISSUE};
use super::{checkout, host::HostServices, record, Error, Gh, Writer};

struct ReplayHost(TestHost, BTreeMap<std::path::PathBuf, String>);

impl HostServices for ReplayHost {
    fn read_threads(&self, profile: &Path) -> Result<Vec<serde_json::Value>, String> {
        self.0.read_threads(profile)
    }

    fn stage_verdict(&self, _profile: &Path, checkout: &Path) -> Option<String> {
        self.1.get(checkout).cloned()
    }

    fn stage_task(&self, profile: &Path, thread: &str, issue: &str, url: &str) -> Option<String> {
        self.0.stage_task(profile, thread, issue, url)
    }
}

fn handle(profile: &Path, id: &str, raw: &serde_json::Value, gh: &impl Gh) -> Result<String, Error> {
    let verdicts = std::fs::read(profile.join("fixture-verdicts.json"))
        .ok()
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
        .unwrap_or_default();
    super::handle(profile, id, raw, gh, &ReplayHost(TestHost::default(), verdicts))
}

fn commit_in(dir: &Path, file: &str, content: &str, msg: &str) -> String {
    std::fs::write(dir.join(file), content).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    run(&["add", file]);
    run(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-m",
        msg,
    ]);
    run(&["rev-parse", "HEAD"])
}

fn write_verdicts(profile: &Path, entries: &[(&Path, &str, &str, &str, i64)]) {
    let verdicts: BTreeMap<_, _> = entries
        .iter()
        .map(|(path, _, verdict, head, _)| (path.to_path_buf(), format!("{verdict} at {head}")))
        .collect();
    std::fs::write(
        profile.join("fixture-verdicts.json"),
        serde_json::to_vec(&verdicts).unwrap(),
    )
    .unwrap();
}

#[test]
fn named_criterion_changed_text_refuses_tick_and_done_on_replay() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.edits.borrow_mut() = vec!["## Criteria\n- [ ] R1 Build\n".into()];
    handle(&profile.0, "first", &json!({"issue": ISSUE}), &gh).unwrap();

    gh.offline.set(true);
    handle(
        &profile.0,
        "first",
        &json!({"met": {"R1": "build passed"}, "status": "done"}),
        &gh,
    )
    .unwrap();

    gh.edits
        .borrow_mut()
        .push("## Criteria\n- [ ] R1 Verify recovery\n".into());
    gh.offline.set(false);
    // Another thread's call drains "first"'s queue; refusal stays visible to "first".
    let _ = handle(&profile.0, "other", &json!({"issue": ISSUE}), &gh);
    assert!(!gh.closed.get());
    assert!(gh.comments.borrow().is_empty());
    assert!(gh.edits.borrow().last().unwrap().contains("- [ ] R1 Verify recovery"));

    let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert!(reply.contains("Earlier queued update refused:"));
    assert!(reply.contains("Acceptance criterion R1 changed since it was queued"));
}

#[test]
fn named_criterion_allows_reordering_whitespace_and_already_ticked() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.edits.borrow_mut() = vec!["## Criteria\n- [x] R1 First\n- [ ] R2 Build the thing\n".into()];
    handle(&profile.0, "first", &json!({"issue": ISSUE}), &gh).unwrap();

    gh.offline.set(true);
    handle(
        &profile.0,
        "first",
        &json!({"met": {"R2": "verified"}, "status": "done"}),
        &gh,
    )
    .unwrap();

    gh.edits
        .borrow_mut()
        .push("## Criteria\n- [ ] R2   Build  the   thing\n- [x] R1 First\n".into());
    gh.offline.set(false);
    let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert!(!reply.contains("refused"), "{reply}");
    assert!(gh.closed.get());
    assert!(gh
        .edits
        .borrow()
        .last()
        .unwrap()
        .contains("- [x] R2   Build  the   thing"));

    // Also allowed when the criterion was already ticked online before replay.
    let profile2 = Profile::new();
    let gh2 = ScriptedGh::default();
    *gh2.edits.borrow_mut() = vec!["## Criteria\n- [ ] R1 Build\n".into()];
    handle(&profile2.0, "first", &json!({"issue": ISSUE}), &gh2).unwrap();
    gh2.offline.set(true);
    handle(&profile2.0, "first", &json!({"met": {"R1": "verified"}}), &gh2).unwrap();
    gh2.edits.borrow_mut().push("## Criteria\n- [x] R1 Build\n".into());
    gh2.offline.set(false);
    let reply2 = handle(&profile2.0, "first", &json!({}), &gh2).unwrap();
    assert!(!reply2.contains("refused"), "{reply2}");
}

#[test]
fn done_refused_when_ticked_criterion_replaced_by_open_or_new_open_added() {
    for (online_body, expected) in [
        ("## Criteria\n- [ ] R1 Reopened\n", "R1"),
        ("## Criteria\n- [x] R1 Done\n- [ ] R2 Added\n", "R2"),
    ] {
        let profile = Profile::new();
        let gh = ScriptedGh::default();
        *gh.edits.borrow_mut() = vec!["## Criteria\n- [x] R1 Done\n".into()];
        handle(&profile.0, "first", &json!({"issue": ISSUE}), &gh).unwrap();

        gh.offline.set(true);
        handle(&profile.0, "first", &json!({"status": "done"}), &gh).unwrap();

        gh.edits.borrow_mut().push(online_body.into());
        gh.offline.set(false);
        let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
        assert!(reply.contains("Stage still has unticked criteria"), "{reply}");
        assert!(reply.contains(expected), "{reply}");
        assert!(!gh.closed.get());
    }
}

#[test]
fn legacy_queued_update_without_caption_for_named_criterion_is_refused() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.edits.borrow_mut() = vec!["## Criteria\n- [ ] R1 Build\n".into()];
    handle(&profile.0, "first", &json!({"issue": ISSUE}), &gh).unwrap();

    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"met": {"R1": "ev"}}), &gh).unwrap();

    // Simulate a queued update written by an older version that only stored positional captions.
    let dir = record::dir(&profile.0);
    let mut rec = record::read(&dir, "first").unwrap();
    assert!(matches!(
        rec.pending[0].checkout_snapshot,
        Some(checkout::CheckoutSnapshot::Unknown)
    ));
    rec.pending[0].captions = BTreeMap::new();
    let writer = Writer::wait(&dir).unwrap();
    writer.save("first", &rec).unwrap();
    drop(writer);

    gh.edits.borrow_mut().push("## Criteria\n- [ ] R1 Different\n".into());
    gh.offline.set(false);
    let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert!(
        reply.contains("has no recorded text from when it was queued"),
        "{reply}"
    );
    assert!(gh.edits.borrow().last().unwrap().contains("- [ ] R1 Different"));
    assert!(gh.comments.borrow().is_empty());
}

#[test]
fn capture_with_rejects_equal_tip_branch_switch_and_commit_move() {
    let oid1 = "a".repeat(40);
    let oid2 = "b".repeat(40);

    for (before, after, final_oid) in [
        ("refs/heads/branch-a", "refs/heads/branch-b", oid1.as_str()),
        ("refs/heads/main", "refs/heads/main", oid2.as_str()),
    ] {
        let mut seq = [before, oid1.as_str(), after, final_oid].into_iter();
        assert!(checkout::read_head(|_| seq.next().map(str::to_owned)).is_none());
    }
    let mut seq = ["refs/heads/main", &oid1, "refs/heads/main", &oid1].into_iter();
    let head = checkout::read_head(|_| seq.next().map(str::to_owned)).unwrap();
    assert_eq!(head.oid, oid1);
    assert_eq!(head.branch(), "main");
}

#[test]
fn queued_update_uses_originating_checkout_audit_not_current_checkout() {
    let profile = Profile::new();
    let repo_a = profile.0.join("repo-a");
    let repo_b = profile.0.join("repo-b");
    let head_a = init_git_repo(&repo_a, "https://github.com/example/roadmap.git");
    let out = Command::new("git")
        .current_dir(&repo_a)
        .args(["worktree", "add", "-b", "branch-b", repo_b.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let head_b = commit_in(&repo_b, "b.txt", "B only", "B only");
    assert_ne!(head_b, head_a);
    write_verdicts(
        &profile.0,
        &[
            (&repo_b, "rb", "HOLD", &head_b, 100),
            (&repo_a, "ra", "AUTHORIZE", &head_a, 200),
        ],
    );

    let gh = ScriptedGh::default();
    handle(
        &profile.0,
        "first",
        &json!({"issue": ISSUE, "repository": repo_b.to_string_lossy()}),
        &gh,
    )
    .unwrap();

    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"next": "From B"}), &gh).unwrap();

    // Thread moves to checkout A before replay.
    let dir = record::dir(&profile.0);
    let mut rec = record::read(&dir, "first").unwrap();
    rec.checkout = repo_a.clone();
    let writer = Writer::wait(&dir).unwrap();
    writer.save("first", &rec).unwrap();
    drop(writer);

    gh.offline.set(false);
    handle(&profile.0, "first", &json!({}), &gh).unwrap();
    let body = gh.edits.borrow().last().unwrap().clone();
    assert!(body.contains(&format!("**Audit:** HOLD at {head_b} (stale)")), "{body}");
    assert!(
        body.contains(&format!("**Commit:** {} (historical)", &head_b[..12])),
        "{body}"
    );
    assert!(!body.contains("AUTHORIZE"), "{body}");
    assert!(!body.contains("repo-b"), "{body}");
    let cached = record::read(&dir, "first").unwrap();
    assert_eq!(cached.checkout, repo_a);
    assert!(cached.branch.is_empty() && cached.commit.is_empty());

    let git_a = |args: &[&str]| {
        let out = Command::new("git").current_dir(&repo_a).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    for replaced in [true, false] {
        let set_checkout = |checkout: &Path| {
            let mut rec = record::read(&dir, "first").unwrap();
            rec.checkout = checkout.to_path_buf();
            Writer::wait(&dir).unwrap().save("first", &rec).unwrap();
        };
        set_checkout(&repo_b);
        gh.offline.set(true);
        handle(
            &profile.0,
            "first",
            &json!({"next": format!("B replaced: {replaced}")}),
            &gh,
        )
        .unwrap();
        set_checkout(&repo_a);
        let path = repo_b.to_str().unwrap();
        if replaced {
            // Same common directory, same object at the same path, different worktree.
            let kept = profile.0.join("kept-b");
            git_a(&["worktree", "move", path, kept.to_str().unwrap()]);
            git_a(&["worktree", "add", "--detach", path, &head_b]);
        } else {
            git_a(&["worktree", "remove", path]);
        }
        gh.offline.set(false);
        handle(&profile.0, "first", &json!({}), &gh).unwrap();
        let body = gh.edits.borrow().last().unwrap().clone();
        assert!(body.contains(&format!("B replaced: {replaced}")), "{body}");
        assert_no_checkout_facts(&body);
        let cached = record::read(&dir, "first").unwrap();
        assert_eq!(cached.checkout, repo_a);
        assert!(cached.branch.is_empty() && cached.commit.is_empty());
    }
}

#[test]
fn queued_update_shows_audit_from_ancestor_commit_and_omits_later_commit() {
    // 1. Verdict at an earlier commit on the same branch is shown with its own revision.
    let profile = Profile::new();
    let repo = profile.0.join("ancestor-repo");
    let audited = init_git_repo(&repo, "https://github.com/example/roadmap.git");
    let _later = commit_in(&repo, "notes.txt", "release notes\n", "release notes");
    write_verdicts(&profile.0, &[(&repo, "r1", "AUTHORIZE", &audited, 100)]);
    let gh = ScriptedGh::default();
    handle(
        &profile.0,
        "first",
        &json!({"issue": ISSUE, "repository": repo.to_string_lossy()}),
        &gh,
    )
    .unwrap();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"next": "After audit"}), &gh).unwrap();
    gh.offline.set(false);
    handle(&profile.0, "first", &json!({}), &gh).unwrap();
    let body = gh.edits.borrow().last().unwrap().clone();
    assert!(
        body.contains(&format!("**Audit:** AUTHORIZE at {audited} (stale)")),
        "{body}"
    );

    // 2. Verdict at a later commit than the queued one is left out.
    let profile2 = Profile::new();
    let repo2 = profile2.0.join("later-repo");
    let _base = init_git_repo(&repo2, "https://github.com/example/roadmap.git");
    let gh2 = ScriptedGh::default();
    handle(
        &profile2.0,
        "first",
        &json!({"issue": ISSUE, "repository": repo2.to_string_lossy()}),
        &gh2,
    )
    .unwrap();
    gh2.offline.set(true);
    handle(&profile2.0, "first", &json!({"next": "Before newer audit"}), &gh2).unwrap();
    let newer = commit_in(&repo2, "b.txt", "second\n", "second");
    write_verdicts(&profile2.0, &[(&repo2, "r2", "AUTHORIZE", &newer, 200)]);
    gh2.offline.set(false);
    handle(&profile2.0, "first", &json!({}), &gh2).unwrap();
    assert!(!gh2.edits.borrow().last().unwrap().contains("**Audit:**"));
}

#[test]
fn replay_withholds_facts_for_removed_replaced_sibling_or_legacy_checkout() {
    // 1. Replacement at the same path cannot use the original audit, nor supply its own.
    let profile = Profile::new();
    let repo = profile.0.join("recreated-repo");
    let _older = init_git_repo(&repo, "https://github.com/example/roadmap.git");
    let queued_head = commit_in(&repo, "work.txt", "work\n", "work");
    write_verdicts(&profile.0, &[(&repo, "r1", "HOLD", &queued_head, 100)]);
    let gh = ScriptedGh::default();
    handle(
        &profile.0,
        "first",
        &json!({"issue": ISSUE, "repository": repo.to_string_lossy()}),
        &gh,
    )
    .unwrap();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"next": "Queued"}), &gh).unwrap();

    // Keep the first directory alive so Windows cannot reuse its identity and place a
    // clone at the old name with the exact same object and ref.
    let moved = profile.0.join("moved-original");
    std::fs::rename(&repo, &moved).unwrap();
    let out = Command::new("git")
        .args(["clone", moved.to_str().unwrap(), repo.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new("git")
        .current_dir(&repo)
        .args(["remote", "set-url", "origin", "https://github.com/example/roadmap.git"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    write_verdicts(&profile.0, &[(&repo, "r2", "AUTHORIZE", &queued_head, 200)]);
    gh.offline.set(false);
    handle(&profile.0, "first", &json!({}), &gh).unwrap();
    let body = gh.edits.borrow().last().unwrap().clone();
    assert_no_checkout_facts(&body);

    // 2. A missing originating checkout cannot verify any frozen checkout facts.
    let profile2 = Profile::new();
    let repo2 = profile2.0.join("gone-repo");
    let head2 = init_git_repo(&repo2, "https://github.com/example/roadmap.git");
    write_verdicts(&profile2.0, &[(&repo2, "r1", "AUTHORIZE", &head2, 100)]);
    let gh2 = ScriptedGh::default();
    handle(
        &profile2.0,
        "first",
        &json!({"issue": ISSUE, "repository": repo2.to_string_lossy()}),
        &gh2,
    )
    .unwrap();
    gh2.offline.set(true);
    handle(&profile2.0, "first", &json!({"next": "Queued"}), &gh2).unwrap();
    std::fs::remove_dir_all(&repo2).unwrap();
    gh2.offline.set(false);
    handle(&profile2.0, "first", &json!({}), &gh2).unwrap();
    assert_no_checkout_facts(gh2.edits.borrow().last().unwrap());

    // 3. Verdict in the same checkout is on a sibling branch at queueing: omitted.
    let profile3 = Profile::new();
    let repo3 = profile3.0.join("sibling-repo");
    let _base = init_git_repo(&repo3, "https://github.com/example/roadmap.git");
    let run = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&repo3).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["checkout", "-b", "sibling"]);
    let sibling_head = commit_in(&repo3, "s.txt", "sibling\n", "sibling commit");
    run(&["checkout", "-"]);
    let _main_head = commit_in(&repo3, "m.txt", "main\n", "main commit");
    write_verdicts(&profile3.0, &[(&repo3, "r3", "AUTHORIZE", &sibling_head, 200)]);
    let gh3 = ScriptedGh::default();
    handle(
        &profile3.0,
        "first",
        &json!({"issue": ISSUE, "repository": repo3.to_string_lossy()}),
        &gh3,
    )
    .unwrap();
    gh3.offline.set(true);
    handle(&profile3.0, "first", &json!({"next": "Queued on main"}), &gh3).unwrap();
    gh3.offline.set(false);
    handle(&profile3.0, "first", &json!({}), &gh3).unwrap();
    assert!(!gh3.edits.borrow().last().unwrap().contains("**Audit:**"));

    // 4. Older queued entry without a saved audit verdict sends no audit line.
    let profile4 = Profile::new();
    let repo4 = profile4.0.join("legacy-audit-repo");
    let head4 = init_git_repo(&repo4, "https://github.com/example/roadmap.git");
    write_verdicts(&profile4.0, &[(&repo4, "r4", "AUTHORIZE", &head4, 100)]);
    let gh4 = ScriptedGh::default();
    handle(
        &profile4.0,
        "first",
        &json!({"issue": ISSUE, "repository": repo4.to_string_lossy()}),
        &gh4,
    )
    .unwrap();
    gh4.offline.set(true);
    handle(&profile4.0, "first", &json!({"next": "Legacy queued"}), &gh4).unwrap();
    let dir4 = record::dir(&profile4.0);
    let mut rec4 = record::read(&dir4, "first").unwrap();
    rec4.pending[0].checkout_snapshot = None;
    rec4.pending[0].branch = "main".into();
    rec4.pending[0].commit = head4.clone();
    rec4.pending[0].audit = format!("AUTHORIZE at {head4}");
    let writer4 = Writer::wait(&dir4).unwrap();
    writer4.save("first", &rec4).unwrap();
    drop(writer4);
    gh4.offline.set(false);
    handle(&profile4.0, "first", &json!({}), &gh4).unwrap();
    assert_no_checkout_facts(gh4.edits.borrow().last().unwrap());
}

fn assert_no_checkout_facts(body: &str) {
    for key in ["Branch", "Commit", "CI", "Audit"] {
        assert!(!body.contains(&format!("**{key}:**")), "{body}");
    }
}

#[derive(Default)]
struct CapturingGh {
    inner: ScriptedGh,
    endpoints: std::cell::RefCell<Vec<String>>,
    patches: std::cell::RefCell<Vec<String>>,
}

impl Gh for CapturingGh {
    fn request(
        &self,
        args: &[&str],
        dir: Option<&Path>,
        input: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, Error> {
        if let Some(endpoint) = args.iter().find(|arg| arg.contains("/check-runs?")) {
            self.endpoints.borrow_mut().push((*endpoint).to_owned());
        }
        if args.contains(&"PATCH") {
            if let Some(body) = input.and_then(|payload| payload["body"].as_str()) {
                self.patches.borrow_mut().push(body.to_owned());
            }
        }
        self.inner.request(args, dir, input)
    }
}

#[test]
fn replay_same_tip_ref_switch_queries_frozen_ci_and_does_not_publish_a_current_branch() {
    let profile = Profile::new();
    let repo = profile.0.join("private-checkout-path");
    let head = init_git_repo(&repo, "https://github.com/example/roadmap.git");
    write_verdicts(&profile.0, &[(&repo, "r1", "AUTHORIZE", &head, 100)]);
    let gh = CapturingGh::default();
    *gh.inner.ci_pages.borrow_mut() = vec![json!({"check_runs": [{"status": "completed", "conclusion": "success"}]})];
    handle(
        &profile.0,
        "first",
        &json!({"issue": ISSUE, "repository": repo.to_string_lossy()}),
        &gh,
    )
    .unwrap();
    gh.inner.offline.set(true);
    handle(&profile.0, "first", &json!({"next": "Queued"}), &gh).unwrap();
    gh.endpoints.borrow_mut().clear();
    gh.patches.borrow_mut().clear();
    let out = Command::new("git")
        .current_dir(&repo)
        .args(["checkout", "-b", "same-tip"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    gh.inner.offline.set(false);
    handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert_eq!(
        *gh.endpoints.borrow(),
        vec![format!("repos/example/roadmap/commits/{head}/check-runs?per_page=100")]
    );
    let requests = gh.patches.borrow();
    let body = requests.last().unwrap();
    assert!(
        !body.contains("**Branch:**") && !body.contains("private-checkout-path"),
        "{body}"
    );
    assert!(
        body.contains(&format!("**CI:** success at {} (historical)", &head[..12])),
        "{body}"
    );
    assert!(
        body.contains(&format!("**Audit:** AUTHORIZE at {head} (stale)")),
        "{body}"
    );
}

#[test]
fn done_refused_when_ticked_criterion_rewritten_removed_added_duplicated_or_unrecorded() {
    for (online_body, expected_msg) in [
        (
            "## Criteria\n- [x] R1 Verify recovery\n",
            "Acceptance criterion R1 changed since it was queued",
        ),
        (
            "## Criteria\n",
            "Acceptance criterion R1 was removed since the update was queued",
        ),
        (
            "## Criteria\n- [x] R1 Done\n- [x] R2 Extra\n",
            "Acceptance criterion R2 was added since the update was queued",
        ),
        (
            "## Criteria\n- [x] R1 Done\n- [x] R1 Done\n",
            "Ambiguous duplicate acceptance criterion: R1",
        ),
    ] {
        let profile = Profile::new();
        let gh = ScriptedGh::default();
        *gh.edits.borrow_mut() = vec!["## Criteria\n- [x] R1 Done\n".into()];
        handle(&profile.0, "first", &json!({"issue": ISSUE}), &gh).unwrap();

        gh.offline.set(true);
        handle(&profile.0, "first", &json!({"status": "done"}), &gh).unwrap();

        gh.edits.borrow_mut().push(online_body.into());
        gh.offline.set(false);
        let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
        assert!(reply.contains(expected_msg), "{reply}");
        assert!(!gh.closed.get());
    }

    // Legacy queued `done` without saved criteria list is refused.
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.edits.borrow_mut() = vec!["## Criteria\n- [x] R1 Done\n".into()];
    handle(&profile.0, "first", &json!({"issue": ISSUE}), &gh).unwrap();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"status": "done"}), &gh).unwrap();
    let dir = record::dir(&profile.0);
    let mut rec = record::read(&dir, "first").unwrap();
    rec.pending[0].criteria = None;
    let writer = Writer::wait(&dir).unwrap();
    writer.save("first", &rec).unwrap();
    drop(writer);
    gh.offline.set(false);
    let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert!(
        reply.contains("Stage closure has no recorded acceptance criteria from when it was queued"),
        "{reply}"
    );
    assert!(!gh.closed.get());

    // `status: done` when nothing was seen of the issue at queueing (offline first call) is refused.
    let profile2 = Profile::new();
    let gh2 = ScriptedGh::default();
    gh2.offline.set(true);
    let err = handle(&profile2.0, "first", &json!({"issue": ISSUE, "status": "done"}), &gh2).unwrap_err();
    assert!(
        matches!(err, Error::Refused(ref text) if text.contains("no recorded acceptance criteria")),
        "{err:?}"
    );
    assert!(!gh2.closed.get());
}
