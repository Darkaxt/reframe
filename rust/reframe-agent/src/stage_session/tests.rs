use super::*;
use crate::{Lifecycle, Provider};
use reframe_stage::{record, Pending, Record};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    fs,
    sync::Arc,
};

mod checkout;

struct Roster {
    rows: RefCell<Vec<Value>>,
    reads: Cell<usize>,
    change_at: Cell<Option<usize>>,
}

impl HostServices for Roster {
    fn read_threads(&self, _: &Path) -> Result<Vec<Value>, String> {
        let reads = self.reads.get() + 1;
        self.reads.set(reads);
        if self.change_at.get() == Some(reads) {
            self.rows.borrow_mut()[0]["conversationId"] = json!(Uuid::new_v4().to_string());
        }
        Ok(self.rows.borrow().clone())
    }
    fn stage_verdict(&self, _: &Path, _: &Path) -> Option<String> {
        panic!("passive inspection requested audit facts")
    }
    fn stage_task(&self, _: &Path, _: &str, _: &str, _: &str) -> Option<String> {
        panic!("passive inspection requested tasks")
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    profile: PathBuf,
    folder: String,
    path: PathBuf,
    roster: Roster,
}

fn provider() -> Provider {
    Provider::new("chatgpt", "codexplan", None).unwrap()
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("work");
        let profile = temp.path().join("profile");
        let store = profile.join("agent-sessions");
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(&store).unwrap();
        let conversation = Uuid::new_v4().to_string();
        let folder = root.to_str().unwrap().to_owned();
        let path = store.join(format!("{conversation}.jsonl"));
        let roster = Roster {
            rows: RefCell::new(vec![
                json!({"id":"thread","conversationId":conversation,"folder":folder}),
            ]),
            reads: Cell::new(0),
            change_at: Cell::new(None),
        };
        Self {
            _temp: temp,
            root,
            profile,
            folder,
            path,
            roster,
        }
    }

    fn fresh(&self) -> (Session, StageCreation) {
        let (session, proof) = Session::open_fresh_host(&self.root, &self.path, provider(), Arc::default()).unwrap();
        (
            session,
            proof.expect("file identity should be available on the fixture volume"),
        )
    }

    fn register(&self, proof: StageCreation) -> Result<StageSession, String> {
        StageSession::register_host(&self.profile, "thread", &self.folder, proof, &self.roster)
    }
}

#[test]
fn exclusive_creation_proof_and_reopen_use_the_actual_original_history() {
    let f = Fixture::new();
    let (session, proof) = f.fresh();
    assert!(Session::open_fresh_host(&f.root, &f.path, provider(), Arc::default()).is_err());
    assert!(same_identity(&proof.history, session.history.stage_identity().unwrap()));
    let stage = f.register(proof).unwrap();
    assert!(StageSession::reopen_recovery(&f.profile, "thread", &f.folder, &session, &f.roster).is_err());
    let generation = stage.lease.generation();
    drop(stage);
    drop(session);

    let mut lifecycle = Lifecycle::new(true);
    let mut resumed = lifecycle
        .resume_turn(&f.root, &f.path, provider(), Arc::default())
        .unwrap();
    assert!(resumed.history.take_stage_creation().is_err());
    let stage = StageSession::reopen_recovery(&f.profile, "thread", &f.folder, &resumed, &f.roster).unwrap();
    assert_eq!(stage.lease.generation(), generation + 1);
    assert!(stage.inspect(&resumed, &f.roster).unwrap().is_none());
    let foreign = f.path.with_file_name(format!("{}.jsonl", Uuid::new_v4()));
    let foreign = Session::open(&f.root, &foreign, false, provider(), Arc::default()).unwrap();
    assert!(stage.inspect(&foreign, &f.roster).is_err());
    assert!(stage.call(&foreign, &json!({}), &f.roster).is_err());
    drop(stage);
    let async_proof = resumed.stage_reopen_proof().unwrap();
    fn sendable<T: Send>() {}
    sendable::<StageReopen>();
    drop(resumed);
    let stage = StageSession::reopen_host_proven(&f.profile, "thread", &f.folder, async_proof, &f.roster).unwrap();
    let resumed = lifecycle
        .resume_turn(&f.root, &f.path, provider(), Arc::default())
        .unwrap();
    assert!(stage.inspect(&resumed, &f.roster).unwrap().is_none());
    let stale = resumed.stage_reopen_proof().unwrap();
    drop(stage);
    drop(resumed);

    // Copying the bytes and preserving the name is not original identity.
    let saved = f.path.with_extension("saved");
    fs::rename(&f.path, &saved).unwrap();
    fs::copy(&saved, &f.path).unwrap();
    let replacement = lifecycle
        .resume_turn(&f.root, &f.path, provider(), Arc::default())
        .unwrap();
    assert!(StageSession::reopen_host(&f.profile, "thread", &f.folder, &replacement, &f.roster).is_err());
    assert!(StageSession::reopen_host_proven(&f.profile, "thread", &f.folder, stale, &f.roster).is_err());
}

#[test]
fn register_after_publication_rejects_a_replaced_fresh_history() {
    let f = Fixture::new();
    let (session, proof) = f.fresh();
    drop(session);
    let moved = f.path.with_extension("moved");
    fs::rename(&f.path, &moved).unwrap();
    fs::copy(&moved, &f.path).unwrap();
    assert!(f.register(proof).is_err());
    assert!(!record::dir(&f.profile).exists());
}

#[test]
fn passive_view_checks_both_rosters_and_leaves_pending_receipts_untouched() {
    let f = Fixture::new();
    let (session, proof) = f.fresh();
    let stage = f.register(proof).unwrap();
    let dir = record::dir(&f.profile);
    let mut pending = Pending::default();
    pending.id = "receipt".into();
    let mut entry = Record::default();
    entry.issue = "owner/repo#42".into();
    entry.pending.push(pending);
    entry.last_error = "pending error, not consumed".into();
    let writer = Writer::open(&dir).unwrap();
    writer.save("thread", &entry).unwrap();
    // Hold the writer lock throughout to prove inspection does not try to acquire it.
    let before = serde_json::to_value(&entry).unwrap();
    let snapshot = stage.inspect(&session, &f.roster).unwrap().unwrap();
    assert_eq!(serde_json::to_value(snapshot.record()).unwrap(), before);
    f.roster.change_at.set(Some(f.roster.reads.get() + 2));
    assert!(
        stage.inspect(&session, &f.roster).is_err(),
        "roster changed during passive read"
    );
    assert!(
        stage.inspect(&session, &f.roster).is_err(),
        "wrong conversation was exposed"
    );
    let after = reframe_stage::inspect(&f.profile, "thread").unwrap().unwrap();
    assert_eq!(serde_json::to_value(after.record()).unwrap(), before);
    assert!(dir.join("pending.flag").is_file());
    drop(writer);
}

#[test]
fn ordinary_unbound_session_needs_no_stage_store() {
    struct Local;
    impl crate::Ui for Local {
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            panic!("a directory read must not ask for stage approval")
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    let f = Fixture::new();
    let mut session = Session::open(&f.root, &f.path, false, provider(), Arc::default()).unwrap();
    assert!(StageSession::reopen_host(&f.profile, "thread", &f.folder, &session, &f.roster).is_err());
    assert!(StageSession::reopen_recovery(&f.profile, "thread", &f.folder, &session, &f.roster).is_err());
    fs::create_dir(f.root.join("sub")).unwrap();
    session.change_directory("sub", &mut Local).unwrap();
    assert_eq!(session.root, f.root.join("sub"));
    assert_eq!(session.checked_editor_root().unwrap(), f.root);
    assert!(!record::dir(&f.profile).exists());
}

#[test]
fn a_foreground_stage_setup_leaves_mcp_deferred_and_status_needs_no_setup() {
    struct Local(bool);
    impl crate::Ui for Local {
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            panic!("stage setup must not ask about MCP")
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn interviews_allowed(&self) -> bool {
            self.0
        }
    }
    let f = Fixture::new();
    let (mut session, proof) = f.fresh();
    let stage = f.register(proof).unwrap();
    let config = f.profile.join("config.json");
    fs::write(
        &config,
        r#"{"mcpServers":{"fixture":{"command":"never-run-during-stage-setup"}}}"#,
    )
    .unwrap();
    assert!(session
        .stage_status(Some(&stage), &f.roster)
        .unwrap()
        .contains("Local cache only"));
    assert!(!session.configured);
    let status = session
        .stage_command("/stage status", Some(&stage), &f.roster, &mut Local(false))
        .unwrap();
    assert!(status.unwrap().contains("No stage is selected"));
    assert!(session
        .stage_command("/staging", Some(&stage), &f.roster, &mut Local(false))
        .unwrap()
        .is_none());
    assert!(session.configure_stage(Some(&config), &mut Local(false)).is_err());
    assert!(!session.configured);
    session.configure_stage(Some(&config), &mut Local(true)).unwrap();
    assert!(session.configured && session.resources.setup_due);
    assert!(session.resource_inventory().is_empty());
    let failure = session.stage_command(
        r#"/stage update {"issue":"org/repo#5"}"#,
        Some(&stage),
        &f.roster,
        &mut Local(false),
    );
    assert!(failure.err().unwrap().contains("interactive session"));
}
