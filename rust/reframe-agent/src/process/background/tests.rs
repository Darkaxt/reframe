use super::*;
use crate::{Lifecycle, Provider, Session, Ui};

struct Review(bool, mpsc::Sender<String>, Option<Arc<AtomicBool>>);
impl Ui for Review {
    fn status(&mut self, data: Value) -> Result<()> {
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
    fn job_notice(&self) -> Box<dyn FnOnce(String) + Send> {
        let tx = self.1.clone();
        Box::new(move |text| {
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
        .split_once("Background job ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    uuid::Uuid::parse_str(id).unwrap().to_string()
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
    let cancel = Arc::new(AtomicBool::new(false));
    ui.2 = Some(cancel.clone());
    let wait = tools::normalize("TaskOutput", &json!({"task_id":id}), true).unwrap();
    assert_eq!(
        s.jobs.task("TaskOutput", &wait, &cancel, &mut ui).unwrap_err(),
        "Cancelled"
    );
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
    }
    let response = s.call("TaskStop", &stop, "stop", &mut ui, false).unwrap();
    assert!(response.as_str().unwrap().contains(&id));
    let response = s
        .call("TaskOutput", &json!({"task_id":id}), "read", &mut ui, false)
        .unwrap();
    assert!(response.as_str().unwrap().contains("<status>killed</status>"));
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
