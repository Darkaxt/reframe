//! Focused host fixture tests for #386 turn ownership, preparation, queueing, cancellation, and interactive gating.
use super::*;
use std::fs;
use std::path::Path;

const SESSION_ID: &str = "11111111-1111-1111-1111-111111111111";
const CONVERSATION_ID: &str = "22222222-2222-2222-2222-222222222222";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let mut bytes = [0u8; 8];
        let _ = getrandom::fill(&mut bytes);
        let suffix: u64 = u64::from_le_bytes(bytes);
        let path = std::env::temp_dir().join(format!("reframe-host-{tag}-{suffix:016x}"));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_params(root: &Path, profile: &Path) -> Value {
    json!({
        "sessionId": SESSION_ID,
        "instance": 1,
        "conversation": CONVERSATION_ID,
        "cwd": root.to_string_lossy(),
        "profile": profile.to_string_lossy(),
        "provider": "chatgpt",
        "model": "codexplan",
        "resume": false,
    })
}

#[test]
fn completed_turn_drop_does_not_cancel_registration() {
    let mut agents = Agents::default();
    let (answers, rx) = mpsc::sync_channel(1);
    let cancel = Arc::<AtomicBool>::default();
    let interrupted = Arc::<AtomicBool>::default();
    let interrupted_flag = interrupted.clone();
    agents.turns.insert(
        SESSION_ID.into(),
        Turn {
            instance: 1,
            conn: 2,
            cancel: cancel.clone(),
            review_cancel: Arc::default(),
            pending: None,
            answers,
            interrupt: Box::new(move || interrupted_flag.store(true, Ordering::Release)),
            completed: false,
        },
    );
    let done = Event {
        conn: 2,
        id: SESSION_ID.into(),
        instance: 1,
        turn: cancel.clone(),
        data: json!({"kind": "done", "error": null, "local": "Prepared", "prepared": true}),
    };
    let relayed = agents.event(done).unwrap();
    assert_eq!(relayed["data"]["prepared"], true);
    assert!(relayed["data"]["error"].is_null());
    assert!(!cancel.load(Ordering::Acquire));
    assert!(!interrupted.load(Ordering::Acquire));
    assert!(rx.try_recv().is_err());
    assert!(!agents.turns.contains_key(SESSION_ID));
}

#[test]
fn explicit_cancel_racing_with_done_clears_prepared_flag_and_error() {
    let dir = TempDir::new("cancel-race");
    let root = dir.path().join("workspace");
    let profile = dir.path().join("profile");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&profile).unwrap();

    let mut agents = Agents::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    agents
        .request(2, "open", &open_params(&root, &profile), tx.clone())
        .unwrap();

    let (answers, _ans_rx) = mpsc::sync_channel(1);
    let cancel = Arc::<AtomicBool>::default();
    agents.turns.insert(
        SESSION_ID.into(),
        Turn {
            instance: 1,
            conn: 2,
            cancel: cancel.clone(),
            review_cancel: Arc::default(),
            pending: None,
            answers,
            interrupt: Box::new(|| {}),
            completed: false,
        },
    );
    // Explicit Stop arrives before `done` is processed by the router.
    agents
        .request(
            2,
            "cancel",
            &json!({"sessionId": SESSION_ID, "instance": 1}),
            tx.clone(),
        )
        .unwrap();
    assert!(cancel.load(Ordering::Acquire));

    // Even if the worker had already sent `done` with `prepared: true`, the router enforces `prepared: false`.
    let done = Event {
        conn: 2,
        id: SESSION_ID.into(),
        instance: 1,
        turn: cancel,
        data: json!({"kind": "done", "error": null, "local": "Prepared", "prepared": true}),
    };
    let relayed = agents.event(done).unwrap();
    assert_eq!(relayed["data"]["prepared"], false);
    assert!(relayed["data"]["error"].as_str().is_some());
    assert!(!agents.turns.contains_key(SESSION_ID));
}

#[test]
fn non_interactive_bridge_blocks_all_approvals_and_prompts_without_events() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answers, ans_rx) = mpsc::sync_channel(1);
    let mut bridge = Bridge {
        generation: Arc::default(),
        inputs: tx,
        conn: 2,
        instance: 1,
        tasks: Tasks {
            session_id: SESSION_ID.into(),
            dir: PathBuf::from("tasks"),
        },
        cancel: Arc::default(),
        review_cancel: Arc::default(),
        rx: ans_rx,
        token: 0,
        local: None,
        interactive: false,
    };
    assert!(!bridge.interactive());
    assert!(!bridge.interviews_allowed());
    assert!(!bridge.approve("ListMcpResourcesTool", &json!({})));
    assert!(bridge.lsp_setup(json!({"kind": "setup"})).is_err());
    assert!(bridge.search_setup(json!({"kind": "setup"})).is_err());
    assert!(bridge.interview(json!({"kind": "question"})).is_err());
    assert!(bridge.plan_review(json!({"kind": "plan"})).is_err());
    assert!(rx.try_recv().is_err());
}

#[test]
fn resource_suggestions_requires_same_owner_idle_and_bounded_query() {
    let dir = TempDir::new("suggestions");
    let root = dir.path().join("workspace");
    let profile = dir.path().join("profile");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&profile).unwrap();

    let mut agents = Agents::default();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    agents
        .request(2, "open", &open_params(&root, &profile), tx.clone())
        .unwrap();

    let mut req = open_params(&root, &profile);
    req["query"] = json!("doc");
    let idle = agents.request(2, "resourceSuggestions", &req, tx.clone()).unwrap();
    assert_eq!(idle["kind"], "mcp_prepared");
    assert_eq!(idle["state"], "none");
    assert_eq!(idle["items"], json!([]));

    // Wrong connection is rejected.
    assert!(agents.request(9, "resourceSuggestions", &req, tx.clone()).is_err());

    // Overly long query is rejected.
    let mut long_req = req.clone();
    long_req["query"] = json!("a".repeat(1025));
    assert!(agents.request(2, "resourceSuggestions", &long_req, tx.clone()).is_err());

    // Active turn rejects resourceSuggestions.
    let (answers, _ans_rx) = mpsc::sync_channel(1);
    agents.turns.insert(
        SESSION_ID.into(),
        Turn {
            instance: 1,
            conn: 2,
            cancel: Arc::default(),
            review_cancel: Arc::default(),
            pending: None,
            answers,
            interrupt: Box::new(|| {}),
            completed: false,
        },
    );
    assert!(agents.request(2, "resourceSuggestions", &req, tx.clone()).is_err());
    agents.dispose(SESSION_ID, Some(1));
}

#[test]
fn relays_mcp_resource_status_events_intact() {
    let mut agents = Agents::default();
    let (answers, _ans_rx) = mpsc::sync_channel(1);
    let cancel = Arc::<AtomicBool>::default();
    agents.turns.insert(
        SESSION_ID.into(),
        Turn {
            instance: 1,
            conn: 2,
            cancel: cancel.clone(),
            review_cancel: Arc::default(),
            pending: None,
            answers,
            interrupt: Box::new(|| {}),
            completed: false,
        },
    );
    for payload in [
        json!({"kind": "mcp_prepared", "state": "ready", "resources": 2, "servers": 1}),
        json!({"kind": "mcp_resource", "state": "read", "server": "docs", "uri": "file:///a.md", "text": "ok"}),
        json!({"kind": "resource_result", "server": "docs", "uri": "file:///a.md"}),
    ] {
        let ev = Event {
            conn: 2,
            id: SESSION_ID.into(),
            instance: 1,
            turn: cancel.clone(),
            data: payload.clone(),
        };
        let out = agents.event(ev).unwrap();
        assert_eq!(out["data"], payload);
    }
    agents.dispose(SESSION_ID, Some(1));
}
