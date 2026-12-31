use super::*;
use crate::{Lifecycle, Provider, Session, Ui};

struct Review(bool, mpsc::Sender<String>, Option<Arc<AtomicBool>>);
impl Ui for Review {
    fn status(&mut self, data: Value) -> Result<()> {
        if matches!(data["kind"].as_str(), Some("task_wait" | "task_wait_end")) {
            let _ = self.1.send(data["kind"].as_str().unwrap().to_owned());
        }
        if data["kind"] == "task_wait" {
            if let Some(cancel) = self.2.take() {
                cancel.store(true, Ordering::Release);
                return Err("progress unavailable".into());
            }
        }
        Ok(())
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        if matches!(name, "TaskOutput" | "TaskStop") {
            assert!(input["task_id"].is_string());
        } else {
            assert_eq!(input["run_in_background"], true);
        }
        self.0
    }
    fn delta(&mut self, _: &str) -> Result<()> {
        unreachable!()
    }
    fn job_notice(&self) -> crate::JobNotice {
        let tx = self.1.clone();
        Arc::new(move |text, _| {
            let _ = tx.send(text);
        })
    }
}
fn provider() -> Provider {
    Provider::new("chatgpt", "codexplan", None).unwrap()
}
fn launch(s: &mut Session, ui: &mut Review, name: &str, input: &Value) -> String {
    let receipt = s.call(name, input, "fixture", ui, false).unwrap();
    let text = receipt.as_str().unwrap();
    let id = text
        .split_once(if name == "Monitor" {
            "Monitor task started with ID: "
        } else {
            "Background job "
        })
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    uuid::Uuid::parse_str(id).unwrap().to_string()
}
#[test]
fn monitor_wait_exposes_final_batch_before_eviction_and_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = Session::open(
        root,
        &root.join(format!("{}.jsonl", uuid::Uuid::new_v4())),
        false,
        provider(),
        Arc::default(),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel();
    let mut ui = Review(true, tx, None);
    let id = launch(
        &mut s,
        &mut ui,
        "Monitor",
        &json!({"command":"printf last-fragment","description":"fixture"}),
    );
    let wait = |s: &mut Session, ui: &mut Review, id: &str| {
        let output = s.call("TaskOutput", &json!({"task_id":id}), "wait", ui, false).unwrap();
        assert!(output.as_str().unwrap().contains("<status>completed</status>"));
    };
    wait(&mut s, &mut ui, &id);
    let body = || json!({"messages":[{"role":"user","content":"prompt"}]});
    let rejected = s.jobs.with_streams(body(), Err::<(), _>).unwrap_err();
    let text = rejected.to_string();
    assert!(text.find("last-fragment").unwrap() < text.find("stream ended").unwrap());
    for _ in 0..16 {
        let other = launch(
            &mut s,
            &mut ui,
            "Exec",
            &json!({"executable":"git","args":["--version"],"run_in_background":true}),
        );
        wait(&mut s, &mut ui, &other);
    }
    assert!(s.jobs.control(&id).is_err());
    assert_eq!(s.jobs.with_streams(body(), Ok::<_, ()>).unwrap(), rejected);
    assert_eq!(s.jobs.with_streams(body(), Ok::<_, ()>).unwrap(), body());
}

#[test]
fn stalled_console_does_not_hold_monitor_deadline_or_stop() {
    struct Paused(mpsc::Sender<()>, mpsc::Receiver<()>);
    impl Write for Paused {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.send(());
            let _ = self.1.recv_timeout(Duration::from_secs(30));
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (tx, started) = mpsc::channel();
    let (release, rx) = mpsc::channel();
    let notify = crate::console_notices(Paused(tx, rx)).unwrap();
    notify("stall".into(), false);
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    for i in 0..20 {
        notify(i.to_string(), false);
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = root_path(tmp.path()).unwrap();
    let jobs = Jobs::default();
    let cancel = AtomicBool::new(false);
    let lease = Arc::new(File::create(tmp.path().join("lease")).unwrap());
    let launch = |limit| {
        let cmd = shell_command(&root, "Bash", "printf 'fixture\\n'; sleep 60").unwrap();
        let id = jobs
            .launch(
                cmd,
                "Monitor",
                (&json!({"description":"test"}), limit),
                &cancel,
                (lease.clone(), None),
                notify.clone(),
            )
            .unwrap();
        jobs.accept_stream(&id);
        id
    };
    let deadline = launch(Some(Duration::from_millis(1800)));
    let stop = launch(None);
    let (tx, _rx) = mpsc::channel();
    let mut ui = Review(true, tx, None);
    let report = jobs
        .task(
            "TaskOutput",
            &json!({"task_id":deadline,"block":true,"timeout":10000}),
            &cancel,
            &mut ui,
        )
        .unwrap();
    assert!(report.contains("process deadline exceeded"));
    assert!(jobs.control(&format!("stop {stop}")).unwrap().contains("cancelled"));
    jobs.close();
    drop(release);
}

#[test]
fn monitor_requires_bash_authority_and_delivers_each_batch_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = Session::open(
        root,
        &root.join(format!("{}.jsonl", uuid::Uuid::new_v4())),
        false,
        provider(),
        Arc::default(),
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    let mut ui = Review(true, tx, None);
    let input = json!({"command":"printf 'live\\r\\nTOKEN=fixture\\npartial'; printf private >&2; sleep 60","description":"Watch fixture"});
    assert!(stream::prepare(&input, false).is_err());
    assert!(stream::prepare(&json!({"command":"true","description":"ok","timeout":1}), true).is_err());
    s.policy = crate::permissions::Policy::parse(&json!({"permissions":{"deny":["Bash"]}})).unwrap();
    assert!(!s.visible(&stream::schema()));
    assert!(s.call("Monitor", &input, "policy", &mut ui, false).is_err());
    s.policy = Default::default();
    for matcher in ["^Bash$", "^Monitor$"] {
        s.extensions=Extensions::open(root,&json!({"hooks":{"PreToolUse":[{"matcher":matcher,"hooks":[{"type":"command","command":"cat > observed; exit 1"}]}]}}),&s.cancel).unwrap();
        assert!(s
            .call("Monitor", &input, "hook", &mut ui, false)
            .unwrap_err()
            .contains("PreToolUse"));
        let hook: Value = serde_json::from_slice(&std::fs::read(root.join("observed")).unwrap()).unwrap();
        assert_eq!(hook["tool_name"], matcher.trim_matches(['^', '$']));
        assert_eq!(hook["tool_input"]["run_in_background"], true);
    }
    s.extensions = Default::default();
    ui.0 = false;
    assert!(s.call("Monitor", &input, "deny", &mut ui, false).is_err());
    assert!(!s.jobs.occupied());
    ui.0 = true;
    let id = launch(&mut s, &mut ui, "Monitor", &input);
    let receive = || rx.recv_timeout(Duration::from_secs(15)).unwrap();
    let first = receive();
    assert!(first.contains(&id) && first.contains("live") && first.contains("[REDACTED by Reframe]"));
    assert!(!first.contains("partial") && !first.contains("fixture") && !first.contains("private"));
    assert!(s.jobs.control("").unwrap().contains("limit 1800000 ms) Watch fixture"));
    let take = || json!({"messages":[{"role":"user","content":"hello"}]});
    let jobs = s.jobs.clone();
    let query = || jobs.with_streams(take(), Ok::<_, ()>).unwrap();
    assert!(query().to_string().contains("live"));
    assert_eq!(query(), take());
    s.call("TaskStop", &json!({"task_id":id}), "stop", &mut ui, false)
        .unwrap();
    assert!(receive().contains("partial"));
    assert!(receive().contains("stopped"));
    s.jobs.close();
    assert_eq!(query(), take());
    assert!(rx.try_recv().is_err());
}

#[test]
fn background_approval_hooks_and_bounded_completion() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut s = Session::open(root, &path, false, provider(), Arc::default()).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut ui = Review(false, tx, None);
    let input = json!({"command":"printf ok > marker","run_in_background":true});
    assert!(s
        .call("Bash", &input, "deny", &mut ui, false)
        .unwrap_err()
        .contains("User rejected"));
    ui.0 = true;
    s.extensions=Extensions::open(root,&json!({"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"cat > observed; exit 1"}]}]}}),&s.cancel).unwrap();
    assert!(s
        .call("Bash", &input, "hook", &mut ui, false)
        .unwrap_err()
        .contains("PreToolUse"));
    let hook: Value = serde_json::from_slice(&std::fs::read(root.join("observed")).unwrap()).unwrap();
    assert_eq!(hook["tool_input"], input);
    assert!(!root.join("marker").exists() && !s.jobs.occupied());
    s.extensions = Default::default();
    for (name, input, expected) in [
        (
            "Bash",
            json!({"command":"printf shell-ok","run_in_background":true}),
            "\nshell-ok",
        ),
        (
            "PowerShell",
            json!({"command":"[Console]::Write('ps-ok')","run_in_background":true}),
            "\nps-ok",
        ),
        (
            "Exec",
            json!({"executable":"git","args":["rev-parse","--sq-quote","two words","a&b"],"run_in_background":true}),
            "'two words' 'a&b'",
        ),
        (
            "Bash",
            json!({"command":"printf 'error-line' >&2; printf '%140000s' x; printf end-tail; exit 7","run_in_background":true}),
            "end-tail\n[stderr]\nerror-line",
        ),
        (
            "Bash",
            json!({"command":"printf starting; sleep 60","run_in_background":true,"timeout":2500}),
            "timed out",
        ),
    ] {
        let id = launch(&mut s, &mut ui, name, &input);
        let notice = rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(notice.contains(&id));
        let result = s.jobs.control(&id).unwrap();
        if expected == "timed out" {
            assert!(
                result.contains("limit 2500 ms") && result.contains("\nstarting"),
                "{result}"
            );
        } else {
            assert!(result.contains("no time limit"));
        }
        if expected.starts_with("end-tail") {
            assert!(result.contains("failed") && result.contains("[earlier bytes omitted]") && result.len() < 65536);
        }
        assert!(result.contains(expected), "{result}");
        let report = s
            .call(
                "TaskOutput",
                &json!({"task_id":id,"block":false}),
                "read",
                &mut ui,
                false,
            )
            .unwrap();
        let report = report.as_str().unwrap();
        assert!(report.contains("<retrieval_status>success</retrieval_status>"));
        if expected == "timed out" {
            assert!(report.contains("<error>process deadline exceeded</error>") && !report.contains("<exit_code>"));
        }
        if expected.starts_with("end-tail") {
            assert!(
                report.contains("<exit_code>7</exit_code>")
                    && report.contains("error-line")
                    && report.contains("end-tail")
                    && report.len() < 33000
            );
        }
        assert!(s
            .call("TaskStop", &json!({"task_id":id}), "stop", &mut ui, false)
            .is_err());
    }
}

#[test]
fn commands_survive_turn_not_owner_and_hold_exclusive_lease() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut life = Lifecycle::new(false);
    let mut s = Session::open(root, &path, false, provider(), Arc::default()).unwrap();
    s.configured = true;
    life.start(&mut s).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut ui = Review(true, tx, None);
    let input = json!({"command":"sleep 60","run_in_background":true});
    let id = launch(&mut s, &mut ui, "Bash", &input);
    drop(s);
    assert!(Session::open(root, &path, true, provider(), Arc::default()).is_err());
    let mut next = life.resume_turn(root, &path, provider(), Arc::default()).unwrap();
    assert!(life.resume_turn(root, &path, provider(), Arc::default()).is_err());
    next.configured = true;
    life.start(&mut next).unwrap();
    assert!(next.jobs.control(&id).unwrap().contains("running"));
    assert!(Jobs::default().control(&format!("stop {id}")).is_err());
    assert!(life
        .job_control(&format!("/jobs stop {id}"))
        .unwrap()
        .unwrap()
        .contains("cancelled"));
    assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().contains(&id));
    let last = launch(&mut next, &mut ui, "Bash", &input);
    drop(next);
    life.finish("other").unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        format!("Background {last} Bash: cancelled")
    );
    assert!(Session::open(root, &path, true, provider(), Arc::default()).is_ok());
}

#[test]
fn natural_exit_wins_over_pending_stop_or_expired_deadline() {
    let temp = tempfile::tempdir().unwrap();
    let root = root_path(temp.path()).unwrap();
    for (code, stop) in [(0, true), (7, true), (0, false), (7, false)] {
        let until = (!stop).then(Instant::now);
        let mut cmd = shell_command(&root, "Bash", &format!("exit {code}")).unwrap();
        let mut child = OwnedChild::spawn(&mut cmd).unwrap();
        assert_eq!(child.0.wait().unwrap().code(), Some(code));
        let state = State::default();
        state.cancel.store(stop, Ordering::Release);
        let result = monitor(child, &state, until);
        assert_eq!(state.exit_code.get(), Some(&code));
        assert_eq!(status(&result), if code == 0 { "completed" } else { "failed" });
    }
}

#[test]
fn utf8_edges_survive_live_and_redacted_tail_cuts() {
    let state = State::default();
    for stream in [&state.out, &state.err] {
        let mut tail = stream.lock().unwrap();
        let emoji = "😀".as_bytes();
        tail.append(&emoji[..3]);
        assert!(tail.text(true).is_empty());
        assert!(tail.text(false).contains('�'));
        tail.append(&emoji[3..]);
        assert_eq!(tail.text(true), "😀");
        tail.append(b" TOKEN=");
        for chunk in vec![b'x'; 30710].chunks(8192) {
            tail.append(chunk);
        }
        let raw = tail.text(false);
        assert!(!raw.contains('�') && raw.starts_with("[earlier bytes omitted]"));
        let result = redact::tail(&raw, 15950);
        assert!(result.ends_with("[REDACTED by Reframe]") && !result.contains('�'));
        let model = redact::tail(&format!("😀{}", "y".repeat(15949)), 15950);
        assert!(!model.contains('�') && model.ends_with(&"y".repeat(15949)));
    }
}

#[test]
fn legacy_matchers_veto_canonical_and_alias_requests_once() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut s = Session::open(
        root,
        &root.join(format!("{}.jsonl", uuid::Uuid::new_v4())),
        false,
        provider(),
        Arc::default(),
    )
    .unwrap();
    let (tx, _rx) = mpsc::channel();
    let mut ui = Review(true, tx, None);
    let tools = tools::schemas();
    for (name, matcher, canonical) in [
        ("TaskStop", "KillShell", "TaskStop"),
        ("KillShell", "^KillShell$", "TaskStop"),
        ("TaskOutput", "AgentOutputTool", "TaskOutput"),
        ("BashOutputTool", "BashOutputTool|TaskOutput", "TaskOutput"),
    ] {
        let command = r#"cat >> observed; printf '%s' '{"hookSpecificOutput":{"permissionDecision":"deny"}}'"#;
        s.extensions = Extensions::open(
            root,
            &json!({"hooks":{"PreToolUse":[{"matcher":matcher,"hooks":[{"type":"command","command":command}]}]}}),
            &s.cancel,
        )
        .unwrap();
        let input = if name == "KillShell" {
            json!({"shell_id":"fixture"})
        } else {
            json!({"task_id":"fixture"})
        };
        let answer = json!({"content":[{"type":"tool_use","name":name,"id":"fixture","input":input}]});
        let reply = s.results(&answer, &tools, &mut ui, false).unwrap();
        assert!(reply["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("denied by PreToolUse"));
        let payload: Value = serde_json::from_slice(&std::fs::read(root.join("observed")).unwrap()).unwrap();
        assert_eq!(payload["tool_name"], canonical);
        assert_eq!(payload["tool_input"]["task_id"], "fixture");
        std::fs::remove_file(root.join("observed")).unwrap();
    }
}

#[test]
fn unrelated_hooks_do_not_serialize_oversized_escaped_input() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    for (name, data) in [("Grep", "\"".repeat(40000)), ("TaskOutput", "\u{1}".repeat(12000))] {
        let payload = json!({"tool_name":name,"tool_response":data});
        for matcher in ["Write", name] {
            let mut ext = Extensions::open(
                dir.path(),
                &json!({"hooks":{"PostToolUse":[{"matcher":matcher,"hooks":[{"type":"command","command":"true"}]}]}}),
                &cancel,
            )
            .unwrap();
            let result = ext.hook("PostToolUse", &payload, &cancel);
            if matcher == name {
                assert!(result.err().unwrap().contains("process input exceeded limit"));
            } else {
                assert!(result.is_ok());
            }
        }
    }
}

#[test]
fn model_controls_are_owner_bound_and_wait_does_not_cancel() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let open = || {
        Session::open(
            root,
            &root.join(format!("{}.jsonl", uuid::Uuid::new_v4())),
            false,
            provider(),
            Arc::default(),
        )
        .unwrap()
    };
    let mut s = open();
    let (tx, _rx) = mpsc::channel();
    let mut ui = Review(true, tx, None);
    let id = launch(
        &mut s,
        &mut ui,
        "Bash",
        &json!({"command":"sleep 60 # λ","run_in_background":true}),
    );
    assert!(s.jobs.control("").unwrap().ends_with("sleep 60 # λ"));
    let (progress_tx, progress) = mpsc::channel();
    ui.1 = progress_tx;
    let events = || progress.try_iter().collect::<Vec<_>>();
    let cancel = Arc::new(AtomicBool::new(false));
    ui.2 = Some(cancel.clone());
    let wait = tools::normalize("TaskOutput", &json!({"task_id":id}), true).unwrap();
    assert_eq!(
        s.jobs.task("TaskOutput", &wait, &cancel, &mut ui).unwrap_err(),
        "Cancelled"
    );
    assert_eq!(events(), ["task_wait", "task_wait_end"]);
    let mut immediate = wait.clone();
    immediate["timeout"] = json!(0);
    let active = AtomicBool::new(false);
    assert!(s
        .jobs
        .task("TaskOutput", &immediate, &active, &mut ui)
        .unwrap()
        .contains("timeout"));
    assert_eq!(events(), ["task_wait", "task_wait_end"]);
    assert!(Jobs::default()
        .task("TaskOutput", &immediate, &active, &mut ui)
        .is_err());
    assert!(events().is_empty());
    assert!(tools::normalize("TaskStop", &json!({"task_id":id,"extra":null}), true).is_err());
    let read = json!({"task_id":id,"block":false});
    let stop = json!({"shell_id":id});
    assert!(open().call("TaskOutput", &read, "foreign", &mut ui, false).is_err());
    assert!(open().call("TaskStop", &stop, "foreign", &mut ui, false).is_err());
    ui.0 = false;
    assert!(s.call("TaskStop", &stop, "denied", &mut ui, false).is_err());
    ui.0 = true;
    for (input, expected) in [(read, "not_ready"), (json!({"task_id":id,"timeout":1}), "timeout")] {
        let response = s.call("TaskOutput", &input, "snapshot", &mut ui, false).unwrap();
        assert!(response.as_str().unwrap().contains(expected));
        if expected == "timeout" {
            assert_eq!(events(), ["task_wait", "task_wait_end"]);
        } else {
            assert!(events().is_empty());
        }
    }
    let response = s.call("TaskStop", &stop, "stop", &mut ui, false).unwrap();
    assert!(response.as_str().unwrap().contains(&id));
    let response = s
        .call("TaskOutput", &json!({"task_id":id}), "read", &mut ui, false)
        .unwrap();
    assert!(response.as_str().unwrap().contains("<status>killed</status>"));
    assert_eq!(events(), ["task_wait", "task_wait_end"]);
    let id = launch(
        &mut s,
        &mut ui,
        "Bash",
        &json!({"command":"printf 'DB_PASSWORD=synthetic-fixture'","run_in_background":true}),
    );
    let response = s
        .call("TaskOutput", &json!({"task_id":id}), "read", &mut ui, false)
        .unwrap();
    let text = response.as_str().unwrap();
    assert!(
        text.contains("[REDACTED by Reframe]")
            && !text.contains("synthetic-fixture")
            && text.contains("<exit_code>0</exit_code>")
    );
}
