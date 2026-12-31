use super::*;
use reframe_agent::Provider;
use serde_json::json;
use std::{fs, path::PathBuf, sync::Arc};

struct Console(bool);
impl Ui for Console {
    fn approve(&mut self, _: &str, _: &Value) -> bool {
        panic!("stage operation must not ask for approval")
    }
    fn delta(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn interactive(&self) -> bool {
        self.0
    }
    fn interviews_allowed(&self) -> bool {
        self.0
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    profile: PathBuf,
    workspace: PathBuf,
    history: PathBuf,
    session: Session,
    proof: Option<reframe_agent::StageCreation>,
}

impl Fixture {
    fn setup() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().join("profile");
        let store = profile.join("agent-sessions");
        let workspace = temp.path().join("work");
        fs::create_dir_all(&store).unwrap();
        fs::create_dir(&workspace).unwrap();
        let id = Uuid::new_v4().to_string();
        let history = store.join(format!("{id}.jsonl"));
        let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
        let (session, proof) = Session::open_fresh_host(&workspace, &history, provider, Arc::default()).unwrap();
        fs::write(
            profile.join("threads.json"),
            json!({"threads":[{"id":"original","conversationId":id,"folder":workspace}]}).to_string(),
        )
        .unwrap();
        Self {
            _temp: temp,
            profile,
            workspace,
            history,
            session,
            proof,
        }
    }

    fn register(&mut self) -> StageSession {
        StageSession::register_host(
            &self.profile,
            "original",
            self.workspace.to_str().unwrap(),
            self.proof.take().unwrap(),
            &ROSTER,
        )
        .unwrap()
    }
}

#[test]
fn unregistered_resume_does_not_create_stage_storage_or_writer_lock() {
    let mut f = Fixture::setup();
    let dir = reframe_stage::record::dir(&f.profile);
    for existing in [false, true] {
        if existing {
            fs::create_dir(&dir).unwrap();
        }
        let stage = RecoveryStage::initial(&f.session, &f.history, true);
        assert!(stage.lease.is_none() && stage.unavailable.is_none());
        assert_eq!(dir.exists(), existing);
        if existing {
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        }
        let shown = stage
            .command(
                &mut f.session,
                "/stage status",
                None,
                &AtomicBool::new(false),
                &mut Console(true),
            )
            .unwrap()
            .unwrap();
        assert!(shown.contains("No verified original stage binding") && !shown.contains("Recovery writer unavailable"));
        let refusal = stage
            .command(
                &mut f.session,
                r#"/stage update {"issue":"org/repo#1"}"#,
                None,
                &AtomicBool::new(false),
                &mut Console(true),
            )
            .unwrap()
            .unwrap_err();
        assert!(refusal.contains("No recovery stage writer"));
    }
}

#[test]
fn explicit_recovery_hands_off_once_and_switches_never_adopt() {
    let mut f = Fixture::setup();
    let original = f.register();
    let blocked = RecoveryStage::initial(&f.session, &f.history, true);
    assert!(blocked.lease.is_none() && blocked.unavailable.is_some());
    let fallback = blocked
        .command(
            &mut f.session,
            "/stage",
            None,
            &AtomicBool::new(false),
            &mut Console(true),
        )
        .unwrap()
        .unwrap();
    assert!(fallback.contains("Recovery writer unavailable") && fallback.contains("explicitly --resume"));
    drop(original);
    assert!(blocked.lease.is_none(), "a refused handoff must not retry in place");
    assert!(RecoveryStage::initial(&f.session, &f.history, false).lease.is_none());
    let mut stage = RecoveryStage::initial(&f.session, &f.history, true);
    assert!(stage.lease.is_some());
    assert!(RecoveryStage::initial(&f.session, &f.history, true).lease.is_none());
    for input in ["/stage", "/stage status"] {
        assert!(stage
            .command(&mut f.session, input, None, &AtomicBool::new(false), &mut Console(true))
            .unwrap()
            .unwrap()
            .contains("Local cache only"));
    }
    // The local router sees terminal origin before it reaches any setup, even with a lease.
    let refuse = stage
        .command(
            &mut f.session,
            r#"/stage update {"issue":"org/repo#1"}"#,
            None,
            &AtomicBool::new(false),
            &mut Console(false),
        )
        .unwrap()
        .unwrap_err();
    assert!(refuse.contains("interactive explicit --resume"));
    let cancelled = stage
        .command(
            &mut f.session,
            r#"/stage update {"issue":"org/repo#1"}"#,
            None,
            &AtomicBool::new(true),
            &mut Console(true),
        )
        .unwrap()
        .unwrap_err();
    assert!(cancelled.contains("Cancelled before stage setup"));
    assert!(stage.lease.is_some());
    stage.switched();
    assert!(stage.lease.is_none() && stage.unavailable.is_none());
    assert!(
        RecoveryStage::initial(&f.session, &f.history, true).lease.is_some(),
        "committed switch must release the old lease"
    );
}

#[test]
fn roster_match_refuses_duplicate_or_malformed_identity() {
    let id = Uuid::new_v4().to_string();
    let row = json!({"id":"first","conversationId":id,"folder":"C:/example"});
    assert!(unique_thread(std::slice::from_ref(&row), &id).is_ok());
    assert!(unique_thread(&[row.clone(), row.clone()], &id).is_err());
    let no_folder = json!({"id":"first","conversationId":id,"folder":"relative"});
    assert!(unique_thread(&[no_folder], &id).is_err());
    assert!(unique_thread(&[row, json!({"id":"first","conversationId":"different"})], &id).is_err());
    assert!(parse_roster(br#"{"threads":null}"#).is_err());
    assert!(parse_roster(br#"{"threads":[{}]}"#).is_err());
    assert!(parse_roster(br#"{"threads":{}}"#).unwrap().is_empty());
}
