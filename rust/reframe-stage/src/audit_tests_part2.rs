use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::json;

use super::audit_tests::{init_git_repo, ScriptedGh, ISSUE8};
use super::tests::{
    tests_support::{handle, TestHost},
    FakeGh, Profile, BODY, ISSUE, URL,
};
use super::{drain_except, facts, flush, recall, record, Error, Issue, Pending, Recall, Record, Writer};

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
    let _ = drain_except(&dir, &writer, &gh2, &profile2.0, &[], None, &TestHost::default()).unwrap();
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
    let gh = ScriptedGh::default();
    for (sha, shown) in [("b".repeat(40), false), (head, true)] {
        let host = TestHost {
            verdict: Some(format!("AUTHORIZE at {sha}")),
            ..Default::default()
        };
        let update = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"next":"Check"});
        crate::handle(&profile.0, "first", &update, &gh, &host).unwrap();
        let edits = gh.edits.borrow();
        let body = edits.last().unwrap();
        assert_eq!(body.contains("**Audit:**"), shown, "verdict SHA {sha}; body: {body}");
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
    // A blocked staging path fails publication after the marker, not target preflight.
    let scratch = dir.join("first.pending");
    std::fs::create_dir(&scratch).unwrap();
    assert!(writer.save("first", &waiting).is_err());
    assert!(!dir.join("first.json").exists());
    assert!(record::has_pending_marker(&dir));
    std::fs::remove_dir(scratch).unwrap();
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
    let checkout = profile.0.join("ci-repo");
    let commit = init_git_repo(&checkout, "https://github.com/example/roadmap.git");
    let entry = Record {
        checkout,
        ..Record::default()
    };
    let issue = Issue::parse(ISSUE).unwrap();
    let legacy = Pending {
        id: "legacy".into(),
        branch: "main".into(),
        commit: commit.clone(),
        ..Default::default()
    };
    let host = TestHost::default();
    let old = facts::collect(&gh2, &issue, &entry, &profile.0, "first", &legacy, &host);
    assert_eq!(old.get("CI").map(String::as_str), Some(""));
    let mut pending = Pending {
        id: "p".into(),
        ..Default::default()
    };
    facts::capture(&entry, &profile.0, issue.repo, &mut pending, &host);
    assert_eq!(
        facts::captured_head(&pending).map(|head| head.oid.as_str()),
        Some(commit.as_str()),
        "the fixture checkout was not captured: {:?}",
        pending.checkout_snapshot
    );
    assert!(pending.commit.is_empty() && pending.branch.is_empty());
    let facts = facts::collect(&gh2, &issue, &entry, &profile.0, "first", &pending, &host);
    assert_eq!(facts.get("CI").map(String::as_str), Some("failure"));
    assert_eq!(facts.get("Scheduled task").map(String::as_str), Some(""));

    let with_task = TestHost {
        task: Some("02-exact".into()),
        ..Default::default()
    };
    let facts_with_task = facts::collect(&gh2, &issue, &entry, &profile.0, "first", &pending, &with_task);
    assert_eq!(
        facts_with_task.get("Scheduled task").map(String::as_str),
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
    let host = TestHost::default();
    flush(&profile.0, &host);
    assert!(!record::has_pending_marker(&dir));

    gh.offline.set(true);
    handle(&profile.0, "first", &json!({"next":"Queued"}), &gh).unwrap();
    assert!(record::has_pending_marker(&dir));
    gh.offline.set(false);
    let writer = Writer::open(&dir).unwrap();
    let _ = drain_except(&dir, &writer, &gh, &profile.0, &[], None, &host).unwrap();
    assert!(!record::has_pending_marker(&dir));
}
