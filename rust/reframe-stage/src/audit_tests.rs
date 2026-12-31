use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use super::args::Args;
use super::record::ObservedCriterion;
use super::tests::{
    tests_support::{handle, TestHost},
    Profile, BODY, ISSUE, URL,
};
use super::{record, update, Error, Gh, Issue, Pending, Record};

pub(super) const ISSUE8: &str = "example/roadmap#8";
const URL8: &str = "https://github.com/example/roadmap/issues/8";

pub(super) struct ScriptedGh {
    pub(super) edits: RefCell<Vec<String>>,
    pub(super) comments: RefCell<Vec<Value>>,
    pub(super) labels: RefCell<Vec<String>>,
    pub(super) milestone: Cell<u64>,
    pub(super) closed: Cell<bool>,
    pub(super) public: Cell<bool>,
    pub(super) offline: Cell<bool>,
    pub(super) author_login: RefCell<String>,
    pub(super) author_assoc: RefCell<String>,
    pub(super) permissions: RefCell<HashMap<String, String>>,
    pub(super) collide_body: RefCell<Option<String>>,
    pub(super) fail_comment_at: Cell<usize>,
    pub(super) comment_posts: Cell<usize>,
    pub(super) lose_comment_reply: Cell<bool>,
    pub(super) move_after_reads: Cell<usize>,
    pub(super) read_count: Cell<usize>,
    pub(super) not_found: Cell<bool>,
    pub(super) signed_out: Cell<bool>,
    pub(super) fail_history: Cell<bool>,
    pub(super) lose_body_reply: Cell<bool>,
    pub(super) close_on_body: Cell<bool>,
    pub(super) active_milestones: RefCell<Vec<u64>>,
    pub(super) move_milestone_on_patch: Cell<Option<u64>>,
    pub(super) ci_pages: RefCell<Vec<Value>>,
}

impl Default for ScriptedGh {
    fn default() -> Self {
        Self {
            edits: RefCell::new(vec![BODY.into()]),
            comments: RefCell::default(),
            labels: RefCell::new(vec!["stage".into()]),
            milestone: Cell::new(5),
            closed: Cell::new(false),
            public: Cell::new(true),
            offline: Cell::new(false),
            author_login: RefCell::new("example".into()),
            author_assoc: RefCell::new("OWNER".into()),
            permissions: RefCell::default(),
            collide_body: RefCell::default(),
            fail_comment_at: Cell::new(0),
            comment_posts: Cell::new(0),
            lose_comment_reply: Cell::new(false),
            move_after_reads: Cell::new(0),
            read_count: Cell::new(0),
            not_found: Cell::new(false),
            signed_out: Cell::new(false),
            fail_history: Cell::new(false),
            lose_body_reply: Cell::new(false),
            close_on_body: Cell::new(false),
            active_milestones: RefCell::default(),
            move_milestone_on_patch: Cell::new(None),
            ci_pages: RefCell::new(vec![
                json!({"check_runs":[{"status":"completed","conclusion":"success"}]}),
            ]),
        }
    }
}

impl Gh for ScriptedGh {
    fn request(&self, args: &[&str], _: Option<&Path>, input: Option<&Value>) -> Result<Value, Error> {
        if self.offline.get() {
            return Err(Error::Offline);
        }
        if args[1] == "graphql" {
            if self.fail_history.get() {
                return Err(Error::Refused("history unavailable".into()));
            }
            let nodes = self
                .edits
                .borrow()
                .iter()
                .rev()
                .map(|text| json!({"diff":text}))
                .collect::<Vec<_>>();
            return Ok(json!({"data":{"repository":{"issue":{"userContentEdits":{"nodes":nodes}}}}}));
        }
        if args[1].contains("/collaborators/") && args[1].ends_with("/permission") {
            let login = args[1]
                .split("/collaborators/")
                .nth(1)
                .and_then(|s| s.strip_suffix("/permission"))
                .unwrap_or_default();
            let perm = self
                .permissions
                .borrow()
                .get(login)
                .cloned()
                .unwrap_or_else(|| "none".into());
            return Ok(json!({"permission": perm}));
        }
        if args.iter().any(|arg| arg.contains("?labels=")) {
            let ms = self.milestone.get();
            if self.active_milestones.borrow().contains(&ms) {
                return Ok(json!([[{"number":9,"html_url":"https://github.com/example/roadmap/issues/9"}]]));
            }
            return Ok(json!([[]]));
        }
        if args.iter().any(|arg| arg.ends_with("/comments?per_page=100")) {
            return Ok(json!([*self.comments.borrow()]));
        }
        if args.get(3).is_some_and(|arg| arg.ends_with("/comments")) {
            let n = self.comment_posts.get() + 1;
            self.comment_posts.set(n);
            if self.fail_comment_at.get() == n {
                return Err(Error::Refused("comment rejected".into()));
            }
            self.comments.borrow_mut().push(json!({
                "body": input.unwrap()["body"],
                "author_association": "OWNER",
                "user": {"login": "example"}
            }));
            if self.lose_comment_reply.replace(false) {
                self.offline.set(true);
                return Err(Error::Offline);
            }
            return Ok(json!({}));
        }
        if args.iter().any(|arg| arg.contains("/check-runs?")) {
            return Ok(Value::Array(self.ci_pages.borrow().clone()));
        }
        if args[1] == "repos/example/roadmap" {
            return Ok(json!({"visibility": if self.public.get() { "public" } else { "private" }}));
        }
        if args.get(2) == Some(&"PATCH") {
            if let Some(new) = input.and_then(|body| body["body"].as_str()) {
                let mut edits = self.edits.borrow_mut();
                if let Some(outside) = self.collide_body.borrow_mut().take() {
                    edits.push(outside);
                }
                edits.push(new.into());
                if let Some(ms) = self.move_milestone_on_patch.take() {
                    self.milestone.set(ms);
                }
                if self.close_on_body.replace(false) {
                    self.closed.set(true);
                }
                if self.lose_body_reply.replace(false) {
                    self.offline.set(true);
                    return Err(Error::Offline);
                }
            } else {
                let next_labels: Vec<String> = args
                    .iter()
                    .filter_map(|arg| arg.strip_prefix("labels[]=").map(str::to_owned))
                    .collect();
                if !next_labels.is_empty() {
                    *self.labels.borrow_mut() = next_labels;
                }
            }
            if args.contains(&"state=closed") {
                self.closed.set(true);
            }
            return Ok(json!({}));
        }
        if self.signed_out.get() {
            return Err(Error::Refused("gh: Bad credentials (HTTP 401)".into()));
        }
        if self.not_found.get() {
            return Err(Error::Refused("gh: Not Found (HTTP 404)".into()));
        }
        let reads = self.read_count.get() + 1;
        self.read_count.set(reads);
        let url = if args[1].ends_with("/8") {
            URL8
        } else if self.move_after_reads.get() > 0 && reads > self.move_after_reads.get() {
            "https://github.com/example/other/issues/99"
        } else {
            URL
        };
        let number = if args[1].ends_with("/8") { 8 } else { 7 };
        let labels: Vec<Value> = self.labels.borrow().iter().map(|l| json!({"name": l})).collect();
        Ok(json!({
            "html_url": url,
            "title": "Milestone",
            "number": number,
            "milestone": {"number": self.milestone.get()},
            "labels": labels,
            "state": if self.closed.get() { "closed" } else { "open" },
            "author_association": *self.author_assoc.borrow(),
            "user": {"login": *self.author_login.borrow()},
            "body": self.edits.borrow().last().unwrap()
        }))
    }
}

pub(super) fn init_git_repo(dir: &Path, origin_url: &str) -> String {
    std::fs::create_dir_all(dir).unwrap();
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["remote", "add", "origin", origin_url]);
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    run(&["add", "a.txt"]);
    run(&["commit", "-m", "first"]);
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

// #601
#[test]
fn done_collision_restores_outside_criterion_and_keeps_issue_open() {
    let gh = ScriptedGh::default();
    let initial = "## Objective\nDone\n\n## Criteria\n- [x] R1 Already done\n";
    *gh.edits.borrow_mut() = vec![initial.into()];
    *gh.collide_body.borrow_mut() = Some(format!("{initial}- [ ] R2 Added outside\n"));
    let issue = Issue::parse(ISSUE).unwrap();
    let args: Args = serde_json::from_value(json!({"status":"done"})).unwrap();
    let pending = Pending {
        id: "op".into(),
        captions: BTreeMap::from([("R1".into(), "R1 Demonstrate the result".into())]),
        criteria: Some(vec![ObservedCriterion {
            id: "R1".into(),
            text: "R1 Already done".into(),
            ticked: true,
        }]),
        ..Default::default()
    };
    let err = update::apply(
        &gh,
        &issue,
        &mut Record::default(),
        &args,
        &pending,
        &BTreeMap::new(),
        &[],
        &|| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("R2")));
    assert!(gh.edits.borrow().last().unwrap().contains("- [ ] R2 Added outside"));
    assert!(!gh.closed.get());
}

// #602
#[test]
fn headingless_task_list_keeps_criteria_through_update_and_done() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.edits.borrow_mut() = vec!["Just an objective.\n- [ ] R1 Still open\n".into()];
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    handle(&profile.0, "first", &json!({"next":"Keep working"}), &gh).unwrap();
    let err = handle(&profile.0, "first", &json!({"status":"done"}), &gh).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("R1")));
    assert!(!gh.closed.get());
}

// #603
#[test]
fn duplicate_criterion_id_and_shifted_positional_target_are_refused() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.edits.borrow_mut() = vec!["## Criteria\n- [ ] R1 First\n- [ ] R1 Second\n".into()];
    let err = handle(&profile.0, "first", &json!({"issue":ISSUE,"met":{"R1":"ev"}}), &gh).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("R1")));

    let profile2 = Profile::new();
    let gh2 = ScriptedGh::default();
    *gh2.edits.borrow_mut() = vec!["## Criteria\n- [ ] First task\n- [ ] Second task\n".into()];
    handle(&profile2.0, "first", &json!({"issue":ISSUE}), &gh2).unwrap();
    gh2.offline.set(true);
    handle(&profile2.0, "first", &json!({"met":{"#2":"verified second"}}), &gh2).unwrap();
    gh2.edits
        .borrow_mut()
        .push("## Criteria\n- [ ] First task\n- [ ] Inserted task\n- [ ] Second task\n".into());
    gh2.offline.set(false);
    let reply = handle(&profile2.0, "first", &json!({}), &gh2).unwrap();
    assert!(reply.contains("changed since it was queued"));
    assert!(gh2.edits.borrow().last().unwrap().contains("- [ ] Inserted task"));
}

// #604
#[test]
fn untrusted_author_read_only_member_and_untrusted_receipt_are_rejected() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.author_login.borrow_mut() = "outsider".into();
    *gh.author_assoc.borrow_mut() = "MEMBER".into();
    gh.permissions.borrow_mut().insert("outsider".into(), "read".into());
    let err = handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("write access")));

    let gh2 = ScriptedGh::default();
    gh2.permissions.borrow_mut().insert("reader".into(), "read".into());
    gh2.permissions.borrow_mut().insert("writer".into(), "write".into());
    gh2.comments.borrow_mut().extend([
        json!({"body":"**Stage decision:** Untrusted\n\n<!-- reframe-stage:x:decision -->","author_association":"MEMBER","user":{"login":"reader"}}),
        json!({"body":"**Stage decision:** Trusted\n\n<!-- reframe-stage:y:decision -->","author_association":"COLLABORATOR","user":{"login":"writer"}}),
        json!({"body":"**Stage evidence (R1):** Spoofed\n\n<!-- reframe-stage:op:R1 -->","author_association":"NONE","user":{"login":"reader"}}),
    ]);
    let mut entry = Record::default();
    let args: Args = serde_json::from_value(json!({"met":{"R1":"real evidence"}})).unwrap();
    let pending = Pending {
        id: "op".into(),
        captions: BTreeMap::from([("R1".into(), "R1 Demonstrate the result".into())]),
        criteria: Some(vec![ObservedCriterion {
            id: "R1".into(),
            text: "R1 Already done".into(),
            ticked: true,
        }]),
        ..Default::default()
    };
    update::apply(
        &gh2,
        &Issue::parse(ISSUE).unwrap(),
        &mut entry,
        &args,
        &pending,
        &BTreeMap::new(),
        &[],
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(entry.decisions, ["Trusted"]);
    assert_eq!(gh2.comment_posts.get(), 1);
}

// #605 & #618
#[test]
fn public_guard_rejects_new_credential_and_path_shapes_and_allows_safe_prose() {
    let gh = ScriptedGh::default();
    let issue = Issue::parse(ISSUE).unwrap();
    let pending = Pending {
        id: "op".into(),
        captions: BTreeMap::from([("R1".into(), "R1 Demonstrate the result".into())]),
        criteria: Some(vec![ObservedCriterion {
            id: "R1".into(),
            text: "R1 Already done".into(),
            ticked: true,
        }]),
        ..Default::default()
    };
    for bad in [
        "Use /c/Users/demo/repo",
        "Check %USERPROFILE%\\data",
        "Set X_TOKEN = abc12345",
        r#"{"password": "secret123"}"#,
        "Authorization: Basic dXNlcjpwYXNz",
        "https://example.invalid/api?api_key=abc123",
    ] {
        let args: Args = serde_json::from_value(json!({"next": bad})).unwrap();
        let err = update::apply(
            &gh,
            &issue,
            &mut Record::default(),
            &args,
            &pending,
            &BTreeMap::new(),
            &[],
            &|| Ok(()),
        )
        .unwrap_err();
        assert!(matches!(err, Error::Refused(text) if text.contains("Next") && !text.contains(bad)));
    }
    let safe_args: Args = serde_json::from_value(json!({
        "next": "See https://api.github.com/users/example and document bearer authentication; the token expires."
    }))
    .unwrap();
    let facts = BTreeMap::from([("Branch".into(), "/c/Users/demo/branch".into())]);
    let mut entry = Record::default();
    update::apply(&gh, &issue, &mut entry, &safe_args, &pending, &facts, &[], &|| Ok(())).unwrap();
    assert!(!entry.body.contains("**Branch:**"));
}

// #606
#[test]
fn queued_thread_name_is_refused_after_worker_removed_before_public_flush() {
    let profile = Profile::new();
    std::fs::write(
        profile.0.join("threads.json"),
        json!({"threads":[{"id":"first","name":"Atlas"},{"id":"worker","name":"Zephyr"}]}).to_string(),
    )
    .unwrap();
    let gh = ScriptedGh::default();
    gh.public.set(false);
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"next":"Ask Zephyr"}), &gh).unwrap();
    std::fs::write(
        profile.0.join("threads.json"),
        json!({"threads":[{"id":"first","name":"Atlas"}]}).to_string(),
    )
    .unwrap();
    gh.public.set(true);
    gh.offline.set(false);
    let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert!(reply.contains("Earlier queued update refused"));
    assert_eq!(gh.edits.borrow().len(), 1);
}

// #607
#[test]
fn unrelated_checkout_audit_verdict_is_not_published_on_other_repo() {
    let profile = Profile::new();
    let other_repo = profile.0.join("other-repo");
    let head = init_git_repo(&other_repo, "https://github.com/example/other.git");
    let host = TestHost {
        verdict: Some(format!("AUTHORIZE at {head}")),
        ..Default::default()
    };
    let gh = ScriptedGh::default();
    crate::handle(
        &profile.0,
        "first",
        &json!({"issue":ISSUE,"repository":other_repo.to_string_lossy(),"next":"Check"}),
        &gh,
        &host,
    )
    .unwrap();
    assert!(!gh.edits.borrow().last().unwrap().contains("**Audit:**"));
}

// #608
#[test]
fn closed_issue_with_body_marker_completes_missing_comments_and_labels() {
    for unreadable in [false, true] {
        let profile = Profile::new();
        let gh = ScriptedGh::default();
        *gh.labels.borrow_mut() = vec!["stage".into(), "stage:active".into()];
        gh.lose_comment_reply.set(true);
        let update = json!({
            "issue":ISSUE,
            "decision":{"text":"Ship","reason":"Verified"},
            "met":{"R1":"passed"},
            "status":"done"
        });
        handle(&profile.0, "first", &update, &gh).unwrap();
        gh.offline.set(false);
        gh.closed.set(true);
        gh.fail_history.set(unreadable);
        let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
        assert_eq!(gh.comments.borrow().len(), 2);
        assert!(!gh.labels.borrow().iter().any(|l| l == "stage:active"));
        assert_eq!(reply.contains("edit history"), unreadable, "{reply}");
        assert_eq!(
            reply.contains(
                "Written: decision, evidence (R1), status (done). Written but not verified: body. Not written: nothing."
            ),
            unreadable,
            "{reply}"
        );
    }
}

// #610
#[test]
fn a_comment_refused_on_a_closed_unverified_done_names_every_step() {
    for (refused, outcome) in [
        (
            1,
            "Written but not verified: body. Not written: decision, evidence (R1), status (done).",
        ),
        (
            2,
            "Written: decision. Written but not verified: body. Not written: evidence (R1), status (done).",
        ),
    ] {
        let profile = Profile::new();
        let gh = ScriptedGh::default();
        gh.lose_body_reply.set(true);
        let update = json!({
            "issue":ISSUE,
            "decision":{"text":"Ship","reason":"Verified"},
            "met":{"R1":"passed"},
            "status":"done"
        });
        handle(&profile.0, "first", &update, &gh).unwrap();
        gh.offline.set(false);
        gh.closed.set(true);
        gh.fail_history.set(true);
        gh.fail_comment_at.set(refused);
        let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
        assert!(
            reply.contains("edit history") && reply.contains(&format!("comment rejected. {outcome}")),
            "{reply}"
        );
    }
}

// #609
#[test]
fn partial_write_refusal_keeps_cache_and_reports_written_and_remaining() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.edits.borrow_mut() = vec!["## Criteria\n- [ ] R1 One\n- [ ] R2 Two\n".into()];
    gh.fail_comment_at.set(2);
    let err = handle(
        &profile.0,
        "first",
        &json!({"issue":ISSUE,"next":"Progress","met":{"R1":"ev1","R2":"ev2"},"status":"active"}),
        &gh,
    )
    .unwrap_err();
    let Error::Refused(text) = err else {
        panic!("expected refusal");
    };
    assert!(text.contains("Written: body, evidence (R1)"), "{text}");
    assert!(text.contains("Not written: evidence (R2), status (active)"), "{text}");
    let cached = record::read(&record::dir(&profile.0), "first").unwrap();
    assert!(cached.body.contains("**Next:** Progress"));
    assert!(cached.pending.is_empty());

    let too_long = "x".repeat(8001);
    let err = handle(&profile.0, "first", &json!({"next":too_long}), &gh).unwrap_err();
    assert!(matches!(err, Error::Refused(msg) if msg.contains("8000")));
}

// #610
#[test]
fn offline_invalid_replacement_preserves_pending_and_status_coalesces() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"next":"first"}), &gh).unwrap();
    let err = handle(&profile.0, "first", &json!({"next":"bad","met":{"NOPE":"ev"}}), &gh).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("NOPE")));
    let rec = record::read(&record::dir(&profile.0), "first").unwrap();
    assert_eq!(rec.pending.len(), 1);
    assert_eq!(rec.pending[0].arguments["next"], "first");

    handle(&profile.0, "first", &json!({"met":{"R1":"ev"},"status":"done"}), &gh).unwrap();
    gh.offline.set(false);
    handle(&profile.0, "first", &json!({"next":"final","status":"active"}), &gh).unwrap();
    assert!(!gh.closed.get());
    assert!(gh.edits.borrow().iter().all(|b| !b.contains("**Next:** first")));
    assert!(gh.edits.borrow().last().unwrap().contains("**Next:** final"));
    assert!(gh.labels.borrow().iter().any(|l| l == "stage:active"));
}

// #611
#[test]
fn rebuild_and_takeover_recover_commit_baseline_for_newer_commit_check() {
    let profile = Profile::new();
    let repo = profile.0.join("roadmap-repo");
    let c1 = init_git_repo(&repo, "https://github.com/example/roadmap.git");
    let gh = ScriptedGh::default();
    handle(
        &profile.0,
        "first",
        &json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"next":"Step 1"}),
        &gh,
    )
    .unwrap();
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    for args in [&["add", "a.txt"][..], &["commit", "-m", "second"][..]] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .status()
            .unwrap()
            .success());
    }
    let reply = handle(
        &profile.0,
        "second",
        &json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"take_over":true}),
        &gh,
    )
    .unwrap();
    let rec = record::read(&record::dir(&profile.0), "second").unwrap();
    assert_eq!(rec.commit, c1);
    assert_eq!(rec.branch, "main");
    assert!(rec.updated_ms > 0);
    assert!(reply.contains("Commits newer than the last stage update exist."));
}
