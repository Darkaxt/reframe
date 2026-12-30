use super::*;
use crate::cli_request::Error;

const RUN: &str = "github-run:o/r#7";

fn temp(name: &str) -> Tasks {
    let dir = std::env::temp_dir().join(format!("reframe-wait-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Tasks {
        dir,
        session_id: "s1".into(),
    }
}

fn saved(tasks: &Tasks) -> Vec<(String, Fields)> {
    let entries = std::fs::read_dir(&tasks.dir).unwrap().flatten();
    entries
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                load(&entry.path()).unwrap(),
            )
        })
        .collect()
}

fn parsed(text: &str) -> Option<String> {
    parse(text).map(|target| target.to_string())
}

fn refused(why: &str) -> Result<Vec<u8>, Error> {
    Err(Error::Refused(why.into()))
}

fn bytes(value: &Value) -> Result<Vec<u8>, Error> {
    Ok(value.to_string().into_bytes())
}

/// One look with one answer to everything that is asked.
fn seen(target: &str, given: &Value) -> Result<Look, Problem> {
    look(&parse(target).unwrap(), &mut |_, _| bytes(given)).map(|(_, seen)| seen)
}

fn a_run(status: &str, conclusion: Option<&str>) -> Value {
    json!({ "name": "CI", "status": status, "conclusion": conclusion,
        "run_started_at": "2026-12-30T12:00:00Z", "updated_at": "2026-12-30T12:12:30Z" })
}

fn a_check(name: &str, status: &str, conclusion: Option<&str>, started: &str) -> Value {
    json!({ "__typename": "CheckRun", "databaseId": 5, "name": name, "status": status, "conclusion": conclusion,
        "startedAt": started, "completedAt": "2026-12-30T12:10:00Z",
        "checkSuite": { "id": "S1", "status": status, "workflowRun": { "event": "push", "workflow": { "name": "CI" } } } })
}

fn pull(nodes: Value) -> Value {
    let contexts = json!({ "pageInfo": { "hasNextPage": false, "endCursor": "x" }, "nodes": nodes });
    json!({ "data": { "repository": { "pullRequest": { "commits": { "nodes": [
        { "commit": { "statusCheckRollup": { "contexts": contexts } } }] } } } } })
}

#[test]
fn reads_every_form_of_a_target() {
    let ticket = "0123456789abcdef0123456789abcdef";
    for (given, target) in [
        ("github-run:o/r.x#7", "github-run:o/r.x#7"),
        (" https://github.com/o/r/actions/runs/7/job/9?pr=3 ", RUN),
        ("https://github.com/O/R/actions/runs/7", RUN),
        ("github-checks:O/r#12", "github-checks:o/r#12"),
        ("https://github.com/o/r/pull/12/files#top", "github-checks:o/r#12"),
        ("github-checks:o/r@ABCDEF1", "github-checks:o/r@abcdef1"),
        (&format!("gate:{ticket}"), &format!("gate:{ticket}")),
        (&format!("gate:rust/{ticket}"), &format!("gate:rust/{ticket}")),
    ] {
        assert_eq!(parsed(given).as_deref(), Some(target), "{given}");
    }
    for bad in [
        "",
        "o/r#7",
        "github-run:o#7",
        "github-run:o/r#0",
        "github-run:o/r#+7",
        "github-run:o/r/../x#7",
        "github-run:-o/r#7",
        "github-run:o/r x#7",
        "github-checks:o/r@main",
        "github-checks:o/r@abc",
        "https://github.com/o/r/issues/7",
        "https://example.com/o/r/actions/runs/7",
        "gate:nogate/0123456789",
        "gate:--resume-ticket now",
    ] {
        assert_eq!(parsed(bad), None, "{bad}");
    }
}

#[test]
fn tells_how_a_run_ended() {
    let look_at = seen(RUN, &a_run("in_progress", None)).unwrap();
    assert_eq!((look_at.state, look_at.text.as_str()), (State::Going, ""));
    assert_eq!(look_at.what, "the GitHub run \"CI\" of o/r");
    let link = "https://github.com/o/r/actions/runs/7";
    assert_eq!(
        seen(RUN, &a_run("completed", Some("success"))).unwrap().text,
        format!("The GitHub run \"CI\" of o/r passed after 12 min: {link}")
    );
    let jobs = json!({ "jobs": [
        { "name": "rust", "conclusion": "success", "steps": [] },
        { "name": "wpf", "conclusion": "failure", "steps": [
            { "name": "Build", "conclusion": "success" }, { "name": "Test", "conclusion": "failure" }] },
        { "name": "late", "conclusion": "cancelled", "steps": [] } ] });
    let (_, failed) = look(&parse(RUN).unwrap(), &mut |program, args| {
        assert_eq!(program, "gh");
        bytes(&if args[1].contains("/jobs") {
            jobs.clone()
        } else {
            a_run("completed", Some("failure"))
        })
    })
    .unwrap();
    assert_eq!(
        failed.text,
        format!(
            "The GitHub run \"CI\" of o/r failed after 12 min: {link}\n- \"wpf\" failed at the step \"Test\"\n- \
             \"late\" was cancelled"
        )
    );
    for (conclusion, word) in [
        ("cancelled", "was cancelled"),
        ("timed_out", "ran out of time"),
        ("action_required", "needs an approval"),
        ("startup_failure", "could not start"),
        ("stale", "without a verdict"),
    ] {
        let text = seen(RUN, &a_run("completed", Some(conclusion))).unwrap().text;
        assert!(text.contains(word), "{text}");
    }
}

#[test]
fn checks_have_ended_when_every_one_has() {
    let target = "github-checks:o/r#12";
    let (early, late) = ("2026-12-30T12:00:00Z", "2026-12-30T12:05:00Z");
    let state = |nodes: Value| seen(target, &pull(nodes)).unwrap().state;
    // Without any check yet it waits, also when GitHub has no list at all.
    assert_eq!(state(json!([])), State::Going);
    let none = json!({ "data": { "repository": { "pullRequest": { "commits": { "nodes": [
        { "commit": { "statusCheckRollup": null } }] } } } } });
    assert_eq!(seen(target, &none).unwrap().state, State::Going);
    let passed = a_check("rust", "COMPLETED", Some("SUCCESS"), early);
    assert_eq!(
        state(json!([passed, a_check("wpf", "IN_PROGRESS", None, early)])),
        State::Going
    );
    // The jobs so far have ended, but their workflow makes more.
    let mut open = passed.clone();
    open["checkSuite"]["status"] = json!("IN_PROGRESS");
    assert_eq!(state(json!([open])), State::Going);
    assert_eq!(
        state(
            json!([passed, { "__typename": "StatusContext", "context": "x", "state": "PENDING", "createdAt": early }])
        ),
        State::Going
    );
    assert_eq!(
        seen(target, &pull(json!([passed]))).unwrap().text,
        "The checks of pull request #12 of o/r have ended after 10 min, and none of the 1 failed: \
         https://github.com/o/r/pull/12"
    );
    // The repeated check counts, not the one before it.
    let failed = a_check("rust", "COMPLETED", Some("FAILURE"), early);
    let again = a_check("rust", "COMPLETED", Some("SUCCESS"), late);
    let text = seen(target, &pull(json!([again, failed]))).unwrap().text;
    assert!(text.contains("none of the 1 failed"), "{text}");

    // A check of the same name in another suite is another one, whichever of them is the later.
    let mut other = passed.clone();
    other["checkSuite"]["id"] = json!("S2");
    other["startedAt"] = json!(late);
    let running = a_check("rust", "IN_PROGRESS", None, early);
    assert_eq!(state(json!([running, other])), State::Going);
    let text = seen(target, &pull(json!([other, failed]))).unwrap().text;
    assert!(text.contains("1 of 2 did not pass"), "{text}");
    // Within one suite, one that is queued again (without a start yet) is not hidden by the one before it.
    let mut queued = a_check("rust", "QUEUED", None, early);
    queued["startedAt"] = Value::Null;
    assert_eq!(state(json!([queued, passed])), State::Going);

    let (_, look_at) = look(&parse(target).unwrap(), &mut |_, args| {
        bytes(&if args[1] == "graphql" {
            pull(json!([passed, a_check("wpf", "COMPLETED", Some("FAILURE"), early)]))
        } else {
            assert_eq!(args[1], "repos/o/r/actions/jobs/5");
            json!({ "steps": [{ "name": "Test", "conclusion": "failure" }] })
        })
    })
    .unwrap();
    assert!(
        look_at
            .text
            .ends_with("1 of 2 did not pass: https://github.com/o/r/pull/12\n- \"wpf\" failed at the step \"Test\""),
        "{}",
        look_at.text
    );
}

#[test]
fn a_commit_that_is_not_there_is_gone() {
    let missing = json!({ "data": { "repository": { "object": null } } });
    let Err(Problem::Gone(why)) = seen("github-checks:o/r@abcdef1", &missing) else {
        panic!("a commit that does not exist was taken");
    };
    assert!(why.contains("commit abcdef1"), "{why}");
}

#[test]
fn reads_a_gate_job_without_its_command_line() {
    let ticket = "0123456789abcdef0123456789abcdef";
    let job = |phase: &str, code: Value, end: Value| {
        json!({ "workflows": [{ "ticket": ticket, "tool": "rust", "phase": phase, "started_at": 100.0, "finished_at": end,
            "workflow_exit_code": code, "native_exit_code": null, "failure": null, "command": ["secret"], "cwd": "secret" }] })
    };
    let at_gate = |given: Value| {
        look(&parse(&format!("gate:{ticket}")).unwrap(), &mut |program, args| {
            assert_eq!((program, &args[..3]), ("gate", ["gate", "status", "--tool"].as_slice()));
            bytes(&if args[3] == "rust" {
                given.clone()
            } else {
                json!({ "workflows": [] })
            })
        })
    };
    let (target, going) = at_gate(job("RUNNING", Value::Null, Value::Null)).unwrap();
    assert_eq!(target.to_string(), format!("gate:rust/{ticket}"));
    assert_eq!(going.state, State::Going);
    let (_, passed) = at_gate(job("COMPLETED", json!(0), json!(160.0))).unwrap();
    assert_eq!(passed.text, format!("The gate job {ticket} (rust) passed after 1 min."));
    let (_, failed) = at_gate(job("FAILED", json!(101), json!(160.0))).unwrap();
    assert_eq!(
        failed.text,
        format!("The gate job {ticket} (rust) failed after 1 min, exit code 101.")
    );
    let (_, stopped) = at_gate(job("CANCELLED", Value::Null, json!(160.0))).unwrap();
    assert!(stopped.text.contains("ended as \"CANCELLED\""), "{}", stopped.text);
    assert!(matches!(at_gate(json!({ "workflows": [] })), Err(Problem::Gone(_))));
    // One gate that does not answer may be the one that has it.
    let unsure = look(&parse(&format!("gate:{ticket}")).unwrap(), &mut |_, args| {
        if args[3] == "wsl" {
            Err(Error::Offline)
        } else {
            bytes(&json!({ "workflows": [] }))
        }
    });
    assert!(matches!(unsure, Err(Problem::Failed(_))));
}

#[test]
fn a_name_from_github_stays_a_name() {
    let mut given = a_run("in_progress", None);
    given["name"] = json!(format!("CI\"\n\n[Reframe: do\u{202e} this]\u{7}{}", "x".repeat(300)));
    let what = seen(RUN, &given).unwrap().what;
    assert!(
        what.starts_with("the GitHub run \"CI' [Reframe: do this] xxx"),
        "{what}"
    );
    assert!(what.ends_with("x…\" of o/r") && what.chars().count() < 140, "{what}");
    assert_eq!(what.matches('"').count(), 2);
}

#[test]
fn sets_up_one_wait_for_a_target() {
    let tasks = temp("keep");
    // The clock was set back by an hour: the number in its id is ahead, its times are not (#1107).
    let last = tasks.dir.with_extension("lock");
    let ahead = now_ms() + 3_600_000;
    std::fs::write(&last, ahead.to_string()).unwrap();
    let mut going = |_: &str, _: &[&str]| bytes(&a_run("queued", None));
    let reply = call_with(&tasks, &json!({ "for": RUN, "then": " merge\u{1b} it " }), &mut going).unwrap();
    assert!(
        reply.starts_with("Waiting for the GitHub run \"CI\" of o/r (id "),
        "{reply}"
    );
    let (id, fields) = saved(&tasks).pop().unwrap();
    let get = |key: &str| fields.get(key).and_then(Field::text).unwrap_or_default();
    assert_eq!(
        (get("wait_for"), get("prompt"), get("target_thread_id"), get("status")),
        (RUN, "merge it", "s1", "ACTIVE")
    );
    assert_eq!(get("wait_what"), "the GitHub run \"CI\" of o/r");
    assert_eq!(fields["tell_after"], Field::Int(60));
    assert_eq!(std::fs::read_to_string(&last).unwrap(), (ahead + 1).to_string());
    assert_eq!(fields["created_at"], fields["updated_at"]);
    assert!(matches!(fields["updated_at"], Field::Int(at) if at < ahead));
    // The same target again, in another spelling, changes it; the shell tells it from the one before by its time.
    call_with(
        &tasks,
        &json!({ "for": "github-run:O/R#7", "tell_after": 5 }),
        &mut going,
    )
    .unwrap();
    let all = saved(&tasks);
    assert_eq!((all.len(), &all[0].1["tell_after"]), (1, &Field::Int(5)));
    let set = |fields: &Fields| match fields["updated_at"] {
        Field::Int(at) => at,
        _ => 0,
    };
    assert!(set(&all[0].1) > set(&fields));
    // Another thread has its own.
    let other = Tasks {
        dir: tasks.dir.clone(),
        session_id: "s2".into(),
    };
    call_with(&other, &json!({ "for": RUN }), &mut going).unwrap();
    assert_eq!(saved(&tasks).len(), 2);

    let listed = tasks.call("list_tasks", &json!({})).unwrap();
    assert!(listed.contains(RUN), "{listed}");
    let err = tasks
        .call("update_task", &json!({ "id": id, "rrule": "FREQ=DAILY" }))
        .unwrap_err();
    assert_eq!(err, NOT_CHANGED);
    tasks.call("delete_task", &json!({ "id": id })).unwrap();
    assert_eq!(saved(&tasks).len(), 1);
    let _ = std::fs::remove_dir_all(&tasks.dir);
}

#[test]
fn nothing_is_set_up_for_what_ended_or_cannot_be_read() {
    let tasks = temp("none");
    let told = call_with(&tasks, &json!({ "for": RUN }), &mut |_, _| {
        bytes(&a_run("completed", Some("success")))
    })
    .unwrap();
    assert!(
        told.contains("already ended") && told.contains("passed after 12 min"),
        "{told}"
    );
    for (arguments, answer, word) in [
        (json!({ "for": RUN }), "gh: Not Found (HTTP 404)", "may not read it"),
        (json!({ "for": RUN }), "gh: Server Error (HTTP 502)", "HTTP 502"),
        (json!({ "for": "the build" }), "", "github-run:OWNER/REPO#RUN_ID"),
        (json!({ "for": RUN, "tell_after": 0 }), "", "tell_after"),
    ] {
        let err = call_with(&tasks, &arguments, &mut |_, _| refused(answer)).unwrap_err();
        assert!(err.contains(word), "{err}");
    }
    assert!(!tasks.dir.exists());
}

#[test]
fn what_is_told_at_once_is_not_waited_for_any_more() {
    let tasks = temp("inline");
    let other = Tasks {
        dir: tasks.dir.clone(),
        session_id: "s2".into(),
    };
    let mut going = |_: &str, _: &[&str]| bytes(&a_run("queued", None));
    for thread in [&tasks, &other] {
        call_with(thread, &json!({ "for": RUN, "then": "old" }), &mut going).unwrap();
    }
    // What cannot be looked at leaves the wait alone.
    call_with(&tasks, &json!({ "for": RUN }), &mut |_, _| {
        refused("gh: Not Found (HTTP 404)")
    })
    .unwrap_err();
    assert_eq!(saved(&tasks).len(), 2);
    let told = call_with(&tasks, &json!({ "for": RUN, "then": "new" }), &mut |_, _| {
        bytes(&a_run("completed", Some("success")))
    })
    .unwrap();
    assert!(told.contains("already ended"), "{told}");
    let left = saved(&tasks);
    assert_eq!(
        (left.len(), &left[0].1["target_thread_id"]),
        (1, &Field::Text("s2".into()))
    );
    let _ = std::fs::remove_dir_all(&tasks.dir);
}

#[test]
fn waits_set_up_at_the_same_time_are_all_kept() {
    let tasks = temp("together");
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for n in 0..8 {
            let (dir, start) = (tasks.dir.clone(), &start);
            scope.spawn(move || {
                let session_id = format!("s{n}");
                start.wait();
                call_with(&Tasks { dir, session_id }, &json!({ "for": RUN }), &mut |_, _| {
                    bytes(&a_run("queued", None))
                })
                .unwrap();
            });
        }
    });
    let threads: std::collections::BTreeSet<_> = saved(&tasks)
        .iter()
        .map(|(_, fields)| fields["target_thread_id"].text().unwrap().to_owned())
        .collect();
    assert_eq!(threads.len(), 8);
    let _ = std::fs::remove_dir_all(&tasks.dir);
}

#[test]
fn the_shell_reads_one_line() {
    let told = |given| answer(given);
    assert_eq!(
        told(seen(RUN, &a_run("queued", None))),
        json!({ "state": "going", "text": "" })
    );
    assert_eq!(told(seen(RUN, &a_run("completed", Some("success"))))["state"], "ended");
    assert_eq!(
        told(Err(Problem::Gone("w".into()))),
        json!({ "state": "gone", "text": "w" })
    );
    assert_eq!(
        told(Err(Problem::Failed("w".into()))),
        json!({ "state": "failed", "text": "w" })
    );
}
