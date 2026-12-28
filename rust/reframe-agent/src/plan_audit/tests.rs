use super::*;
use std::{cell::RefCell, fs};
thread_local! {pub(super) static FIXTURE:RefCell<Option<PathBuf>>=const { RefCell::new(None) };}

struct Seat;
impl ReviewSeat for Seat {
    fn destination(&self) -> (&str, &str) {
        ("openai", "gpt-6.3-astra")
    }
}
struct Client {
    root: PathBuf,
    broker: bool,
    preview: String,
    captured: Vec<Value>,
    change: Option<&'static str>,
    stop: Arc<AtomicBool>,
    report: String,
    reads: usize,
}
impl Ui for Client {
    fn delta(&mut self, _: &str) -> Result<(), String> {
        panic!("Independent output leaked into author stream")
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        match name {
            "Read" => {
                self.reads += 1;
                !(self.reads > 2 && self.change == Some("deny recheck"))
            }
            "Write" => input["file_path"] == "session://plan.md",
            _ => panic!("Unexpected authority: {name}"),
        }
    }
    fn review_cancelled(&self) -> bool {
        self.change == Some("late cancel") && self.captured.len() == 3
    }
    fn review_finished(&mut self) -> bool {
        !(self.review_cancelled() || self.change == Some("cancel at completion") && self.captured.len() == 2)
    }
    fn review_broker(&self) -> bool {
        self.broker
    }
    fn review_seat(&self) -> Result<Option<Box<dyn ReviewSeat>>, String> {
        if self.change == Some("busy") || (self.change == Some("busy recheck") && self.captured.len() == 2) {
            return Err("Deployment pending".into());
        }
        Ok(if self.broker { Some(Box::new(Seat)) } else { None })
    }
    fn plan_review(&mut self, view: Value) -> Result<Value, String> {
        if view["action"] == "audit-preview" {
            self.preview = view["packet"].as_str().unwrap().into();
            if self.change == Some("cancel") {
                return Ok(Value::Null);
            }
            return Ok(json!({"outcome":"send"}));
        }
        assert_eq!(view["action"], "review");
        self.report = view["auditReport"].as_str().unwrap().to_owned();
        Ok(Value::Null)
    }
    fn review_fixture(&mut self, packet: &str, author: bool) -> Result<Value, String> {
        assert_eq!(packet, self.preview);
        assert!(!packet.contains("unrelated history"));
        let data: Value = serde_json::from_str(packet).unwrap();
        assert_eq!(data["task"], "Plan a fixture");
        assert_eq!(data["binding"]["attempt"], self.captured.len() + 1);
        self.captured.push(data);
        if author {
            match self.change {
                Some("stop") => self.stop.store(true, Ordering::Release),
                Some(file @ ("spec.md" | "file.rs")) => fs::write(self.root.join(file), "changed").unwrap(),
                Some("dispute") => return Ok(json!({"disputed":true,"changes":"not applicable"})),
                Some("repeat") => return Ok(json!({"disputed":false,"plan":"Initial","changes":"No changes"})),
                _ => (),
            }
            return Ok(
                json!({"plan":format!("Revised {}",self.captured.len()),"changes":"Added coverage","disputed":false}),
            );
        }
        if self.captured.len() == 1 || self.change == Some("limit") {
            return Ok(
                json!({"status":"changes requested","findings":[{"anchor":"spec.md:1","severity":"important","problem":format!("Missing check {}",self.captured.len()),"fix":"Add check"}]}),
            );
        }
        Ok(json!({"status":"reviewed","findings":[]}))
    }
}
fn exercise(broker: bool, change: Option<&'static str>) -> (String, usize, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    FIXTURE.with(|p| p.replace(Some(root.join("settings"))));
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let cancel = Arc::<AtomicBool>::default();
    let mut session = Session::open(
        root,
        &path,
        false,
        Provider::new("chatgpt", "codexplan", None).unwrap(),
        cancel.clone(),
    )
    .unwrap();
    session.history.plan.transition(true);
    session.history.plan.save("Initial").unwrap();
    session.history.plan.bind_task(Some("Plan a fixture"));
    session.review_task = Some("Use option two".into());
    session
        .history
        .append("chatgpt", json!({"role":"user","content":"unrelated history"}), "")
        .unwrap();
    fs::write(root.join("spec.md"), "Criteria").unwrap();
    fs::write(
        root.join("file.rs"),
        if change == Some("excluded") {
            "[excluded]"
        } else {
            "Source"
        },
    )
    .unwrap();
    for file in ["audits.jsonl", "tasks.json", "policy.json"] {
        fs::write(root.join(file), "unchanged").unwrap();
    }
    session.audit_command("audit-mode project audit-and-revise").unwrap();
    session.audit_command("audit-inputs spec.md | file.rs").unwrap();
    if !broker && change != Some("no consent") {
        session.audit_command("audit-direct codex-subscription").unwrap();
    }
    let mut client = Client {
        root: root.into(),
        broker,
        preview: String::new(),
        captured: vec![],
        change,
        stop: cancel,
        report: String::new(),
        reads: 0,
    };
    assert!(session
        .call("ExitPlanMode", &json!({}), "exit", &mut client, false)
        .is_err());
    assert!(session.history.plan.active);
    for file in ["audits.jsonl", "tasks.json", "policy.json"] {
        assert_eq!(fs::read_to_string(root.join(file)).unwrap(), "unchanged");
    }
    let saved = session.history.plan.text.clone();
    if saved == "Revised 2" {
        let record = session.history.plan.review_record.as_ref().unwrap();
        assert_eq!(record["reviewer"]["model"], "gpt-6.3-astra");
        assert_eq!(record["planDigest"], digest(&saved));
        if matches!(change, Some("late cancel" | "busy recheck")) {
            assert_eq!(record["reviewer"], client.captured[0]["binding"]);
            assert_eq!(record["binding"]["attempt"], 3);
            assert_ne!(record["binding"]["digest"], record["reviewer"]["digest"]);
        }
        let pending = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|row| row["agentPlan"]["review"]["candidateDigest"].is_string())
            .unwrap();
        let marker = &pending["agentPlan"]["review"];
        assert_eq!(marker["revision"], 1);
        assert_eq!(marker["attempt"], 2);
        assert_eq!(marker["planDigest"], digest(&saved));
        if let Some(recheck) = client.captured.get(2) {
            assert_eq!(marker["candidateDigest"], recheck["binding"]["digest"]);
        }
    }
    drop(session);
    let resumed = Session::open(
        root,
        &path,
        true,
        Provider::new("chatgpt", "codexplan", None).unwrap(),
        Arc::default(),
    )
    .unwrap();
    assert!(resumed.history.plan.active);
    assert_eq!(resumed.history.plan.text, saved);
    FIXTURE.with(|p| p.replace(None));
    (saved, client.captured.len(), client.report)
}
#[test]
fn broker_and_direct_recheck_saved_candidates_without_approving() {
    for broker in [true, false] {
        let (draft, count, report) = exercise(broker, None);
        assert_eq!(draft, "Revised 2");
        assert_eq!(count, 3);
        assert!(report.contains("reviewed"));
        assert_eq!(exercise(broker, Some("limit")).1, 7);
        for change in ["stop", "file.rs", "spec.md", "repeat", "dispute"] {
            let (draft, count, _) = exercise(broker, Some(change));
            assert_eq!(draft, "Initial", "{change}");
            assert_eq!(count, 2, "{change}");
        }
    }
}
#[test]
fn recheck_denial_or_late_cancellation_preserves_findings_and_manual_choice() {
    for (change, count, status) in [
        ("deny recheck", 2, "Incomplete"),
        ("busy recheck", 2, "Incomplete"),
        ("late cancel", 3, "Cancelled"),
    ] {
        let (saved, sends, report) = exercise(true, Some(change));
        assert_eq!(sends, count);
        assert_eq!(saved, "Revised 2");
        assert!(
            report.contains(status) && report.contains("Missing check 1") && report.contains("Added coverage"),
            "{report}"
        );
    }
}
#[test]
fn cancellation_winning_at_completion_discards_the_author_candidate() {
    let (saved, sends, report) = exercise(true, Some("cancel at completion"));
    assert_eq!((saved.as_str(), sends), ("Initial", 2));
    assert!(report.contains("Cancelled"));
}
#[test]
fn no_send_without_permission_evidence_or_seat() {
    for change in ["cancel", "excluded", "busy", "no consent"] {
        let (draft, count, report) = exercise(change != "no consent", Some(change));
        assert_eq!(draft, "Initial");
        assert_eq!(count, 0, "{change}");
        assert!(report.contains(if change == "cancel" { "Cancelled" } else { "Incomplete" }));
    }
}
