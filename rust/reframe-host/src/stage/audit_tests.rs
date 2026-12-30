use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

use super::tests::{FakeGh, Profile, BODY, ISSUE, URL};
use super::*;

const ISSUE8: &str = "example/roadmap#8";
const URL8: &str = "https://github.com/example/roadmap/issues/8";

pub(super) struct ScriptedGh {
    pub(super) edits: RefCell<Vec<String>>,
    pub(super) comments: RefCell<Vec<Value>>,
    labels: RefCell<Vec<String>>,
    milestone: Cell<u64>,
    pub(super) closed: Cell<bool>,
    public: Cell<bool>,
    pub(super) offline: Cell<bool>,
    author_login: RefCell<String>,
    author_assoc: RefCell<String>,
    permissions: RefCell<HashMap<String, String>>,
    collide_body: RefCell<Option<String>>,
    fail_comment_at: Cell<usize>,
    comment_posts: Cell<usize>,
    lose_comment_reply: Cell<bool>,
    move_after_reads: Cell<usize>,
    read_count: Cell<usize>,
    not_found: Cell<bool>,
    signed_out: Cell<bool>,
    fail_history: Cell<bool>,
    lose_body_reply: Cell<bool>,
    close_on_body: Cell<bool>,
    active_milestones: RefCell<Vec<u64>>,
    move_milestone_on_patch: Cell<Option<u64>>,
    ci_pages: RefCell<Vec<Value>>,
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
    let req = json!({
        "kind": "request",
        "id": "r1",
        "decision": "wake",
        "auditorId": "aud1",
        "checkout": other_repo.to_string_lossy(),
        "project": "other"
    });
    let ans = json!({
        "kind": "verdict",
        "request": "r1",
        "auditor": "aud1",
        "verdict": "AUTHORIZE",
        "head": head,
        "at": 100
    });
    std::fs::write(profile.0.join("audits.jsonl"), format!("{req}\n{ans}\n")).unwrap();
    assert!(crate::audit::stage_verdict(&profile.0, &other_repo).is_some());
    let gh = ScriptedGh::default();
    handle(
        &profile.0,
        "first",
        &json!({"issue":ISSUE,"repository":other_repo.to_string_lossy(),"next":"Check"}),
        &gh,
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

// #612
#[test]
fn take_over_requires_issue_and_non_owner_read_reports_selected_and_closed() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    handle(&profile.0, "second", &json!({"issue":ISSUE8}), &gh).unwrap();
    let read = handle(&profile.0, "second", &json!({"issue":ISSUE}), &gh).unwrap();
    assert!(read.contains("Your selected stage remains example/roadmap#8."));
    let err = handle(&profile.0, "second", &json!({"take_over":true,"next":"Oops"}), &gh).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("take_over requires issue")));
    gh.closed.set(true);
    let closed_read = handle(&profile.0, "second", &json!({"issue":ISSUE}), &gh).unwrap();
    assert!(closed_read.contains("Stage issue is closed."));
}

// #613
#[test]
fn takeover_retires_former_owner_so_switch_does_not_revert_ownership() {
    let profile = Profile::new();
    std::fs::write(
        profile.0.join("threads.json"),
        json!({"threads":[{"id":"first","name":"Atlas"},{"id":"second","name":"Map"},{"id":"third","name":"Compass"}]})
            .to_string(),
    )
    .unwrap();
    let gh = ScriptedGh::default();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    handle(&profile.0, "second", &json!({"issue":ISSUE,"take_over":true}), &gh).unwrap();
    let retired = record::read(&record::dir(&profile.0), "first").unwrap();
    assert_eq!(retired.owner_epoch, 0);
    assert!(!retired.open);
    handle(&profile.0, "second", &json!({"issue":ISSUE8}), &gh).unwrap();
    let claim = handle(&profile.0, "third", &json!({"issue":ISSUE}), &gh).unwrap();
    assert!(!claim.contains("Atlas owns"));
    // When nobody owns #8, a retired owner can claim a vacant stage again.
    handle(&profile.0, "third", &json!({"issue":ISSUE8,"take_over":true}), &gh).unwrap();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    assert_eq!(record::read(&record::dir(&profile.0), "first").unwrap().owner_epoch, 1);
}

// #809
#[test]
fn only_a_closed_issue_is_recorded_as_closed() {
    let profile = Profile::new();
    let state = || {
        let rec = record::read(&record::dir(&profile.0), "first").unwrap();
        (rec.owner_epoch > 0, rec.open, rec.closed)
    };
    let gh = ScriptedGh::default();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"issue":ISSUE,"next":"Later"}), &gh).unwrap();
    assert_eq!(state(), (true, false, false), "claimed without an answer from GitHub");
    gh.offline.set(false);
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    assert_eq!(state(), (true, true, false));
    let labels = std::mem::take(&mut *gh.labels.borrow_mut());
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap_err();
    assert_eq!(state(), (true, false, false), "no stage any more");
    *gh.labels.borrow_mut() = labels;
    gh.closed.set(true);
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    assert_eq!(state(), (true, false, true));
    // No answer changes nothing; an answer that it is no stage any more does.
    gh.offline.set(true);
    let _ = handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh);
    assert_eq!(state(), (true, false, true));
    gh.offline.set(false);
    gh.closed.set(false);
    gh.labels.borrow_mut().clear();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap_err();
    assert_eq!(state(), (true, false, false));
}

// #614
#[test]
fn moved_issue_before_body_write_and_deleted_issue_on_flush_are_invalidated() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    gh.move_after_reads.set(2);
    let err = handle(&profile.0, "first", &json!({"issue":ISSUE,"next":"Move"}), &gh).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("moved")));
    assert_eq!(gh.edits.borrow().len(), 1);

    let profile2 = Profile::new();
    let gh2 = ScriptedGh::default();
    handle(&profile2.0, "first", &json!({"issue":ISSUE}), &gh2).unwrap();
    gh2.offline.set(true);
    handle(&profile2.0, "first", &json!({"next":"Later"}), &gh2).unwrap();
    gh2.offline.set(false);
    gh2.not_found.set(true);
    let dir = record::dir(&profile2.0);
    let writer = Writer::open(&dir).unwrap();
    let _ = drain_except(&dir, &writer, &gh2, &profile2.0, &[], None).unwrap();
    let rec = record::read(&dir, "first").unwrap();
    assert!(!rec.open);
    let recall = Recall::new(profile2.0.clone());
    assert!(recall
        .answer("first", "SessionStart", &json!({"source":"compact"}))
        .is_none());
}

#[test]
fn an_expired_login_keeps_the_note_after_a_compaction() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    gh.signed_out.set(true);
    assert!(handle(&profile.0, "first", &json!({}), &gh).is_err());
    assert!(Recall::new(profile.0.clone())
        .answer("first", "SessionStart", &json!({"source":"compact"}))
        .is_some());
}

#[test]
fn a_waiting_update_that_no_longer_applies_does_not_hold_up_a_new_one() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"met":{"R1":"ev"}}), &gh).unwrap();
    gh.offline.set(false);
    gh.edits.borrow_mut().push(BODY.replace("R1", "R5"));
    let reply = handle(&profile.0, "first", &json!({"next":"Go on"}), &gh).unwrap();
    assert!(reply.contains("R1"), "{reply}");
    assert!(gh.edits.borrow().last().unwrap().contains("**Next:** Go on"));
}

#[test]
fn an_edit_after_an_unconfirmed_write_is_never_dropped() {
    let gh = ScriptedGh::default();
    let ours = format!("{BODY}<!-- reframe-stage:op:update:0 -->\n");
    let later = format!("{ours}Later text\n");
    *gh.edits.borrow_mut() = vec![BODY.into(), BODY.replace("Original", "Outside"), ours, later.clone()];
    let issue = Issue::parse(ISSUE).unwrap();
    let result = issue.write_body(&gh, "op", &Default::default(), |old, _| Ok(old.to_owned()));
    assert!(matches!(result, Err(Error::Refused(text)) if text.contains("edit history")));
    assert_eq!(gh.edits.borrow().last(), Some(&later));
}

// #606
#[test]
fn a_thread_name_in_the_branch_is_left_out_after_the_thread_is_gone() {
    let profile = Profile::new();
    let repo = profile.0.join("roadmap-repo");
    init_git_repo(&repo, "https://github.com/example/roadmap.git");
    assert!(Command::new("git")
        .args(["checkout", "-q", "-b", "fix-map"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let gh = ScriptedGh::default();
    let select = json!({"issue":ISSUE,"repository":repo.to_string_lossy()});
    handle(&profile.0, "first", &select, &gh).unwrap();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"next":"Later"}), &gh).unwrap();
    gh.offline.set(false);
    let threads = json!({"threads":[{"id":"first","name":"Atlas"}]});
    std::fs::write(profile.0.join("threads.json"), threads.to_string()).unwrap();
    handle(&profile.0, "first", &json!({}), &gh).unwrap();
    let body = gh.edits.borrow().last().unwrap().clone();
    assert!(
        body.contains("**Next:** Later") && body.contains("**Commit:**"),
        "{body}"
    );
    assert!(!body.contains("fix-map"), "{body}");
}

// #607
#[test]
fn a_verdict_counts_only_for_a_commit_of_this_repository() {
    let profile = Profile::new();
    let repo = profile.0.join("roadmap-repo");
    let head = init_git_repo(&repo, "https://github.com/example/roadmap.git");
    let request = json!({"kind":"request","id":"r1","decision":"wake","auditorId":"aud1","checkout":repo.to_string_lossy(),"project":"p"});
    let gh = ScriptedGh::default();
    for (sha, shown) in [("b".repeat(40), false), (head, true)] {
        let verdict =
            json!({"kind":"verdict","request":"r1","auditor":"aud1","verdict":"AUTHORIZE","head":sha,"at":100});
        std::fs::write(profile.0.join("audits.jsonl"), format!("{request}\n{verdict}\n")).unwrap();
        let update = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"next":"Check"});
        handle(&profile.0, "first", &update, &gh).unwrap();
        assert_eq!(gh.edits.borrow().last().unwrap().contains("**Audit:**"), shown);
    }
}

// #609
#[test]
fn a_body_that_could_not_be_verified_is_named_and_cached() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    gh.fail_history.set(true);
    let update = json!({"issue":ISSUE,"next":"Go on","met":{"R1":"ev"}});
    let Err(Error::Refused(text)) = handle(&profile.0, "first", &update, &gh) else {
        panic!("expected a refusal");
    };
    assert!(
        text.contains("Written but not verified: body. Not written: evidence (R1)"),
        "{text}"
    );
    let entry = record::read(&record::dir(&profile.0), "first").unwrap();
    assert!(entry.body.contains("**Next:** Go on"));
}

#[test]
fn a_decision_whose_reply_was_lost_is_not_reported_as_missing() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    gh.lose_comment_reply.set(true);
    let update = json!({"issue":ISSUE,"decision":{"text":"Ship","reason":"Verified"},"met":{"R1":"ev"}});
    handle(&profile.0, "first", &update, &gh).unwrap();
    gh.offline.set(false);
    gh.fail_history.set(true);
    let reply = handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert!(
        reply.contains("Written: decision. Written but not verified: body. Not written: evidence (R1)."),
        "{reply}"
    );
    assert_eq!(gh.comments.borrow().len(), 1);
}

// #610
#[test]
fn a_refused_update_that_had_landed_gives_back_the_edit_it_overwrote() {
    for after in ["nothing", "another edit", "closed", "closed, history unreadable"] {
        let profile = Profile::new();
        let gh = ScriptedGh::default();
        handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
        *gh.collide_body.borrow_mut() = Some(BODY.replace("Original", "Outside"));
        gh.lose_body_reply.set(true);
        handle(&profile.0, "first", &json!({"next":"first","status":"active"}), &gh).unwrap();
        gh.offline.set(false);
        gh.active_milestones.borrow_mut().push(5);
        let landed = gh.edits.borrow().last().unwrap().clone();
        assert!(landed.contains("**Next:** first") && landed.contains("Original"));
        let later = format!("{landed}Later text\n");
        match after {
            "another edit" => gh.edits.borrow_mut().push(later.clone()),
            "nothing" => {}
            _ => {
                gh.closed.set(true);
                gh.fail_history.set(after != "closed");
            }
        }
        let reply = if after == "nothing" {
            handle(&profile.0, "first", &json!({"next":"second"}), &gh).unwrap()
        } else {
            handle(&profile.0, "first", &json!({}), &gh).unwrap()
        };
        let body = gh.edits.borrow().last().unwrap().clone();
        match after {
            "nothing" => assert!(
                body.contains("Outside text") && body.contains("**Next:** second") && !body.contains("first"),
                "{body}"
            ),
            "another edit" => assert_eq!(body, later),
            _ => assert_eq!(body, landed),
        }
        assert_eq!(reply.contains("/issues/9"), !after.starts_with("closed"), "{reply}");
        assert_eq!(reply.contains("edit history"), after != "nothing", "{reply}");
        assert!(!gh.labels.borrow().iter().any(|label| label == "stage:active"));
    }
}

#[test]
fn an_update_already_begun_is_reconciled_before_a_newer_one() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    *gh.collide_body.borrow_mut() = Some(BODY.replace("Original", "Outside"));
    gh.lose_body_reply.set(true);
    handle(&profile.0, "first", &json!({"next":"first"}), &gh).unwrap();
    gh.offline.set(false);
    handle(&profile.0, "first", &json!({"next":"second"}), &gh).unwrap();
    let body = gh.edits.borrow().last().unwrap().clone();
    assert!(
        body.contains("Outside text") && body.contains("**Next:** second"),
        "{body}"
    );
}

#[test]
fn an_update_without_room_for_the_facts_is_refused_before_it_replaces_one() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    gh.edits.borrow_mut().push(format!("{BODY}{}", "x".repeat(54_000)));
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"next":"short"}), &gh).unwrap();
    let result = handle(&profile.0, "first", &json!({"next":"y".repeat(5_000)}), &gh);
    assert!(matches!(result, Err(Error::Refused(text)) if text.contains("limit")));
    let entry = record::read(&record::dir(&profile.0), "first").unwrap();
    assert_eq!(entry.pending[0].arguments["next"], "short");
}

// #611
#[test]
fn a_stage_handed_over_and_back_takes_the_last_published_commit() {
    let profile = Profile::new();
    let repo = profile.0.join("roadmap-repo");
    init_git_repo(&repo, "https://github.com/example/roadmap.git");
    let gh = ScriptedGh::default();
    let take = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"take_over":true,"next":"Go on"});
    handle(&profile.0, "first", &take, &gh).unwrap();
    let mut commit = Command::new("git");
    commit
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid"])
        .args(["commit", "-q", "--allow-empty", "-m", "second"])
        .current_dir(&repo);
    assert!(commit.status().unwrap().success());
    handle(&profile.0, "second", &take, &gh).unwrap();
    let back = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"take_over":true});
    let note = handle(&profile.0, "first", &back, &gh).unwrap();
    assert!(!note.contains("Commits newer"), "{note}");
}

#[test]
fn a_stage_handed_back_at_the_same_commit_follows_the_branch_of_the_issue() {
    let profile = Profile::new();
    let repo = profile.0.join("roadmap-repo");
    init_git_repo(&repo, "https://github.com/example/roadmap.git");
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid"])
            .args(args)
            .current_dir(&repo);
        assert!(command.status().unwrap().success(), "git {args:?} failed");
    };
    let gh = ScriptedGh::default();
    let take = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"take_over":true,"next":"Go on"});
    handle(&profile.0, "first", &take, &gh).unwrap();
    git(&["checkout", "-q", "-b", "work"]);
    handle(&profile.0, "second", &take, &gh).unwrap();
    git(&["commit", "-q", "--allow-empty", "-m", "second"]);
    git(&["checkout", "-q", "main"]);
    let back = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"take_over":true});
    let note = handle(&profile.0, "first", &back, &gh).unwrap();
    assert!(note.contains("Commits newer"), "{note}");

    let body = gh.edits.borrow().last().unwrap().replace("**Branch:** work\n", "");
    gh.edits.borrow_mut().push(body);
    let note = handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert!(!note.contains("Commits newer"), "{note}");
    let entry = record::read(&record::dir(&profile.0), "first").unwrap();
    assert!(entry.branch.is_empty() && !entry.commit.is_empty());
}

// #614
#[test]
fn an_issue_closed_before_its_status_is_written_stays_closed() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    gh.close_on_body.set(true);
    let update = json!({"issue":ISSUE,"next":"Go on","status":"active"});
    let result = handle(&profile.0, "first", &update, &gh);
    assert!(matches!(result, Err(Error::Refused(text)) if text.contains("closed") && text.contains("Written: body")));
    assert!(!gh.labels.borrow().iter().any(|label| label == "stage:active"));
    assert!(!record::read(&record::dir(&profile.0), "first").unwrap().open);
}

// #624
#[test]
fn the_marker_is_there_before_the_record_and_until_every_record_is_read() {
    let profile = Profile::new();
    let dir = record::dir(&profile.0);
    let writer = Writer::open(&dir).unwrap();
    let waiting = Record {
        pending: vec![Pending::default()],
        ..Default::default()
    };
    std::fs::create_dir(dir.join("first.json")).unwrap();
    assert!(writer.save("first", &waiting).is_err());
    assert!(record::has_pending_marker(&dir));
    std::fs::remove_dir(dir.join("first.json")).unwrap();
    std::fs::write(dir.join("second.json"), "{").unwrap();
    assert!(writer.clear_pending_marker().is_err());
    assert!(record::has_pending_marker(&dir));
    std::fs::remove_file(dir.join("second.json")).unwrap();
    writer.clear_pending_marker().unwrap();
    assert!(!record::has_pending_marker(&dir));
}

// #625
#[test]
fn a_refusal_also_reports_the_earlier_one_of_the_same_round() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"met":{"R1":"ev"}}), &gh).unwrap();
    gh.offline.set(false);
    gh.edits.borrow_mut().push(BODY.replace("R1", "R5"));
    gh.active_milestones.borrow_mut().push(5);
    let Err(Error::Refused(text)) = handle(&profile.0, "first", &json!({"status":"active"}), &gh) else {
        panic!("expected a refusal");
    };
    assert!(text.contains("/issues/9") && text.contains("R1"), "{text}");
}

// #615
#[test]
fn clearing_waiting_for_on_blocked_stage_and_milestone_move_conflict_are_refused() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.labels.borrow_mut() = vec!["stage".into(), "stage:blocked".into()];
    *gh.edits.borrow_mut() = vec!["## Current state\n\n**Waiting for:** CI\n\n## Criteria\n- [ ] R1 One\n".into()];
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    let err = handle(&profile.0, "first", &json!({"waiting_for":""}), &gh).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("waiting_for")));

    let gh2 = ScriptedGh::default();
    gh2.active_milestones.borrow_mut().push(6);
    gh2.move_milestone_on_patch.set(Some(6));
    let err = handle(&profile.0, "second", &json!({"issue":ISSUE8,"status":"active"}), &gh2).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("/issues/9")));
}

// #616
#[test]
fn recall_handles_only_relevant_events_and_bounds_git_wait() {
    let profile = Profile::new();
    let recall = Recall::new(profile.0.clone());
    assert!(!recall.handles("Stop", &json!({})));
    assert!(!recall.handles("PreToolUse", &json!({})));
    assert!(!recall.handles("UserPromptSubmit", &json!({})));
    assert!(recall.handles("SessionStart", &json!({"source":"compact"})));
    assert!(recall.handles("UserPromptSubmit", &json!({"reframe_agy":true})));
    let entry = Record {
        branch: "main".into(),
        commit: "a".repeat(40),
        checkout: profile.0.join("missing"),
        ..Default::default()
    };
    assert!(!facts::has_newer_commit_within(&entry, Duration::from_millis(50)));
}

#[test]
fn the_branchs_commit_is_read_from_the_repositorys_files() {
    let profile = Profile::new();
    let tip = |checkout: &Path, branch: &str| {
        facts::branch_tip(&Record {
            branch: branch.into(),
            commit: "a".repeat(40),
            checkout: checkout.to_owned(),
            ..Default::default()
        })
    };
    let main = profile.0.join("main");
    let heads = main.join(".git/refs/heads");
    std::fs::create_dir_all(&heads).unwrap();
    let loose = "b".repeat(40);
    std::fs::write(heads.join("main"), format!("{loose}\n")).unwrap();
    assert_eq!(tip(&main, "main"), Some(loose.clone()));
    assert_eq!(tip(&main, "../heads/main"), None);

    // A folder of a linked worktree, whose branch is packed.
    let packed = "c".repeat(40);
    let text = format!("# pack-refs with: peeled\n{loose} refs/heads/fix\n{packed} refs/heads/work/fix\n");
    std::fs::write(main.join(".git/packed-refs"), text).unwrap();
    let own = main.join(".git/worktrees/linked");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("commondir"), "../..\n").unwrap();
    let nested = profile.0.join("linked/rust/src");
    std::fs::create_dir_all(&nested).unwrap();
    let link = "gitdir: ../main/.git/worktrees/linked\n";
    std::fs::write(profile.0.join("linked/.git"), link).unwrap();
    assert_eq!(tip(&nested, "work/fix"), Some(packed));
    assert_eq!(tip(&nested, "gone"), None);
}

// #617
#[test]
fn absent_facts_are_cleared_ci_reads_all_pages_and_task_matches_complete_ref() {
    let profile = Profile::new();
    let gh = ScriptedGh::default();
    *gh.edits.borrow_mut() = vec![
        "## Current state\n\n**Branch:** old-b\n**Commit:** 111111111111\n**CI:** success\n**Audit:** AUTHORIZE at 1111\n**Scheduled task:** old-task\n\n## Criteria\n- [ ] R1 One\n".into(),
    ];
    handle(&profile.0, "first", &json!({"issue":ISSUE,"next":"Clean"}), &gh).unwrap();
    let body = gh.edits.borrow().last().unwrap().clone();
    for stale in [
        "**Branch:**",
        "**Commit:**",
        "**CI:**",
        "**Audit:**",
        "**Scheduled task:**",
    ] {
        assert!(!body.contains(stale), "stale fact remained: {stale}");
    }

    let gh2 = ScriptedGh::default();
    *gh2.ci_pages.borrow_mut() = vec![
        json!({"check_runs":[{"status":"completed","conclusion":"success"}]}),
        json!({"check_runs":[{"status":"completed","conclusion":"failure"}]}),
    ];
    let pending = Pending {
        id: "p".into(),
        branch: "main".into(),
        commit: "a".repeat(40),
        ..Default::default()
    };
    let facts = facts::collect(
        &gh2,
        &Issue::parse(ISSUE).unwrap(),
        &Record::default(),
        &profile.0,
        "first",
        &pending,
    );
    assert_eq!(facts.get("CI").map(String::as_str), Some("failure"));

    let tasks_dir = profile.0.join("tasks");
    let write_task = |name: &str, prompt: &str| {
        let dir = tasks_dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("automation.toml"),
            format!("target_thread_id = \"first\"\nstatus = \"ACTIVE\"\nprompt = \"{prompt}\"\n"),
        )
        .unwrap();
    };
    write_task("01-other", "Watch other-example/roadmap#7");
    assert_eq!(crate::tasks::stage_task(&tasks_dir, "first", ISSUE, URL), None);
    write_task("02-exact", "Watch example/roadmap#7.");
    assert_eq!(
        crate::tasks::stage_task(&tasks_dir, "first", ISSUE, URL).as_deref(),
        Some("02-exact")
    );
}

// #619
#[test]
fn long_criterion_caption_ends_with_ellipsis_while_short_stays_intact() {
    let long = "a".repeat(100);
    let record = Record {
        url: URL.into(),
        title: "Stage".into(),
        body: format!("## Criteria\n- [ ] R1 {long}\n- [ ] R2 Short caption\n"),
        ..Default::default()
    };
    let note = recall::render(&record, false);
    assert!(note.contains("…"));
    assert!(note.contains("- R2 Short caption"));
    assert!(!note.contains("- R2 Short caption…"));
    assert!(note.chars().count() <= 2000);
}

// #620
#[test]
fn flush_without_pending_marker_reads_no_records_and_drain_clears_marker() {
    let profile = Profile::new();
    let dir = record::dir(&profile.0);
    let gh = FakeGh::default();
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    assert!(!record::has_pending_marker(&dir));
    flush(&profile.0);
    assert!(!record::has_pending_marker(&dir));

    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"next":"Queued"}), &gh).unwrap();
    assert!(record::has_pending_marker(&dir));
    gh.offline.set(false);
    let writer = Writer::open(&dir).unwrap();
    let _ = drain_except(&dir, &writer, &gh, &profile.0, &[], None).unwrap();
    assert!(!record::has_pending_marker(&dir));
}
