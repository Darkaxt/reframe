use super::*;
use crate::workspace_history::{find_session_by_id, list_sessions};
use serde_json::json;

struct Fixture {
    root: tempfile::TempDir,
    store: PathBuf,
    id: Uuid,
    history: PathBuf,
    roster: PathBuf,
    cancel: AtomicBool,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join("agent-sessions");
        fs::create_dir(&store).unwrap();
        let roster = root.path().join("threads.json");
        fs::write(&roster, r#"{"threads":[]}"#).unwrap();
        let id = Uuid::new_v4();
        let history = store.join(format!("{id}.jsonl"));
        fs::write(
            &history,
            format!("{}\n", json!({"sessionId":id.to_string(),"agentProvider":"openai","cwd":root.path(),"uuid":Uuid::new_v4().to_string(),"customTitle":"Archive target"})),
        ).unwrap();
        File::create(history.with_extension("lock")).unwrap();
        Self {
            root,
            store,
            id,
            history,
            roster,
            cancel: AtomicBool::new(false),
        }
    }

    fn filter(&self) -> HistoryFilter {
        HistoryFilter {
            scope: HistoryScope::CurrentWorkspace,
            ..Default::default()
        }
    }

    fn list(&self, hidden: bool) -> Vec<SessionSummary> {
        let list = if hidden { list_archived_sessions } else { list_sessions };
        list(&self.store, self.root.path(), &self.filter(), &self.cancel).unwrap()
    }

    fn request(&self, archive: bool) -> ArchiveRequest {
        ArchiveRequest {
            id: self.id,
            scope: self.filter().scope,
            selection_token: self.list(!archive)[0].selection_token.clone(),
            active_conversation: None,
            archived: archive,
            confirmed: true,
        }
    }

    fn apply(&self, request: &ArchiveRequest) -> Result<(), String> {
        set_session_archived(&self.store, self.root.path(), request, &self.cancel)
    }
}

#[test]
fn archive_and_restore_change_selector_only() {
    let f = Fixture::new();
    let transcript = fs::read(&f.history).unwrap();
    let attachment = f.store.join(format!("{}.attachment", f.id));
    fs::write(&attachment, b"untouched").unwrap();
    f.apply(&f.request(true)).unwrap();
    assert!(f.list(false).is_empty());
    assert!(
        find_session_by_id(&f.store, f.root.path(), f.id, f.filter().scope, &f.cancel)
            .unwrap()
            .is_none()
    );
    assert_eq!(f.list(true)[0].id, f.id);
    assert!(
        store::select_sessions(&f.store, f.root.path(), &f.filter(), Some("Archive target"), &f.cancel)
            .unwrap()
            .is_empty()
    );
    f.apply(&f.request(false)).unwrap();
    assert!(f.list(true).is_empty());
    assert_eq!(f.list(false)[0].id, f.id);
    assert_eq!(fs::read(&f.history).unwrap(), transcript);
    assert_eq!(fs::read(attachment).unwrap(), b"untouched");
    assert!(f.history.with_extension("lock").is_file());
}

#[test]
fn cancelled_busy_and_bound_sessions_stay_visible() {
    let f = Fixture::new();
    let mut request = f.request(true);
    request.confirmed = false;
    assert!(f.apply(&request).unwrap_err().contains("confirmation"));
    request.confirmed = true;
    f.cancel.store(true, Ordering::Release);
    assert_eq!(f.apply(&request).unwrap_err(), "Cancelled");
    f.cancel.store(false, Ordering::Release);
    request.active_conversation = Some(f.id);
    assert!(f.apply(&request).unwrap_err().contains("active"));
    request.active_conversation = None;
    let held = open_session_lock(&f.history.with_extension("lock")).unwrap();
    assert!(f.apply(&request).unwrap_err().contains("in use"));
    drop(held);
    let stages = f.root.path().join("stages");
    let authority = stages.join("authority");
    fs::create_dir_all(&authority).unwrap();
    let registration = reframe_stage::authority::SessionRegistration {
        registration_id: Uuid::new_v4().to_string(),
        thread_id: "old-thread".into(),
        conversation_id: f.id.to_string(),
        folder: f.root.path().to_string_lossy().into_owned(),
        profile: WindowsIdentityObserver.observe(f.root.path()).unwrap(),
        history: WindowsIdentityObserver.observe(&f.history).unwrap(),
        generation: 1,
        holder: reframe_stage::authority::LeaseHolder::Recovery,
    };
    let bound = serde_json::to_vec(&registration).unwrap();
    let record = authority.join("old-thread.json");
    fs::write(&record, &bound).unwrap();
    assert!(f.apply(&request).unwrap_err().contains("stage registration"));
    assert_eq!(fs::read(record).unwrap(), bound);
    assert_eq!(fs::read_to_string(&f.roster).unwrap(), r#"{"threads":[]}"#);
    assert_eq!(f.list(false)[0].id, f.id);
    assert!(f.list(true).is_empty());
}

#[test]
fn replaced_transcript_does_not_inherit_visibility_or_confirmation() {
    let f = Fixture::new();
    let first = f.request(true);
    let original = fs::read(&f.history).unwrap();
    let other = f.store.join("other");
    fs::rename(&f.history, &other).unwrap();
    fs::write(&f.history, &original).unwrap();
    assert!(f.apply(&first).unwrap_err().contains("changed"));
    f.apply(&f.request(true)).unwrap();
    let restore = f.request(false);
    fs::remove_file(&f.history).unwrap();
    fs::rename(other, &f.history).unwrap();
    assert!(f.apply(&restore).unwrap_err().contains("changed"));
    assert!(f.list(true).is_empty());
    assert_eq!(f.list(false)[0].id, f.id);
}

#[test]
fn retained_checkout_and_foreign_marker_are_preserved() {
    let f = Fixture::new();
    let mut row: serde_json::Value = serde_json::from_slice(&fs::read(&f.history).unwrap()).unwrap();
    row["agentWorktree"] = json!({
        "version": 1,
        "conversation_id": f.id.to_string(),
        "transcript": WindowsIdentityObserver.observe(&f.history).unwrap(),
        "operation": null,
        "active": null,
        "retained": [{"worktree_path":f.root.path()}]
    });
    let saved = format!("{row}\n");
    fs::write(&f.history, &saved).unwrap();
    let request = f.request(true);
    assert!(f.apply(&request).unwrap_err().contains("owns a checkout"));
    assert_eq!(fs::read_to_string(&f.history).unwrap(), saved);
    let parsed = store::read_transcript_readonly(&f.history, f.id, false).unwrap();
    let marker = parsed.selection.unwrap().marker_path(&f.history);
    fs::write(&marker, "unrelated file").unwrap();
    assert!(f.apply(&request).unwrap_err().contains("Foreign archive marker"));
    assert_eq!(fs::read_to_string(marker).unwrap(), "unrelated file");
}

#[test]
fn unopened_native_fork_gets_a_lock_only_after_validated_confirmation() {
    let f = Fixture::new();
    let lock = f.history.with_extension("lock");
    let source = f.root.path().join(format!("{}.jsonl", Uuid::new_v4()));
    let mut history = crate::history::History::open(&source, f.root.path(), "chatgpt", false).unwrap();
    history
        .append("chatgpt", json!({"role":"user","content":"first"}), "")
        .unwrap();
    history
        .append("chatgpt", json!({"role":"assistant","content":"answer"}), "")
        .unwrap();
    let source_rows = fs::read_to_string(&source).unwrap();
    let tip: serde_json::Value = serde_json::from_str(source_rows.lines().last().unwrap()).unwrap();
    drop(history);
    fs::remove_file(&f.history).unwrap();
    fs::remove_file(&lock).unwrap();
    crate::fork_session(
        &source,
        &f.history,
        f.root.path(),
        "chatgpt",
        tip["uuid"].as_str().unwrap(),
        false,
    )
    .unwrap();
    let original = fs::read(&f.history).unwrap();
    let mut invalid = f.request(true);
    let request = f.request(true);
    invalid.selection_token = "stale".into();
    assert!(f.apply(&invalid).unwrap_err().contains("changed"));
    assert!(!lock.exists());
    let parsed = store::read_transcript_readonly(&f.history, f.id, false).unwrap();
    let marker = parsed.selection.unwrap().marker_path(&f.history);
    fs::write(&marker, "foreign").unwrap();
    assert!(f.apply(&request).unwrap_err().contains("Foreign archive marker"));
    assert!(!lock.exists());
    assert_eq!(fs::read_to_string(&marker).unwrap(), "foreign");
    fs::remove_file(marker).unwrap();
    f.apply(&request).unwrap();
    assert!(lock.exists());
    f.apply(&f.request(false)).unwrap();
    assert_eq!(fs::read(&f.history).unwrap(), original);
}

#[test]
fn standalone_requires_the_same_verified_default_directory() {
    let root = tempfile::tempdir().unwrap();
    let default = root.path().join(".reframe-agent").join("sessions");
    fs::create_dir_all(&default).unwrap();
    let canonical = fs::canonicalize(&default).unwrap();
    assert!(ownership::standalone_store(&canonical, &default).is_ok());
    assert!(ownership::standalone_store(canonical.parent().unwrap(), &default)
        .unwrap_err()
        .contains("custom"));
}
