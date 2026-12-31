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

fn fixture_agents(profile: &Path, config: Option<PathBuf>) -> Agents {
    let mut agents = Agents::new(Some(fs::canonicalize(profile).unwrap()));
    agents.config_override = config;
    agents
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
        adopt: None,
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

    let mut agents = fixture_agents(&profile, None);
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
        adopt: None,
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
        admitted: false,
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

    let mut agents = fixture_agents(&profile, None);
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
            adopt: None,
            data: payload.clone(),
        };
        let out = agents.event(ev).unwrap();
        assert_eq!(out["data"], payload);
    }
    agents.dispose(SESSION_ID, Some(1));
}

#[test]
fn admitted_event_requires_matching_owner_and_turn() {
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

    // Wrong connection, wrong instance, or stale turn token are dropped.
    assert!(agents
        .event(Event {
            conn: 9,
            id: SESSION_ID.into(),
            instance: 1,
            turn: cancel.clone(),
            adopt: None,
            data: json!({"kind": "admitted"}),
        })
        .is_none());
    assert!(agents
        .event(Event {
            conn: 2,
            id: SESSION_ID.into(),
            instance: 2,
            turn: cancel.clone(),
            adopt: None,
            data: json!({"kind": "admitted"}),
        })
        .is_none());
    assert!(agents
        .event(Event {
            conn: 2,
            id: SESSION_ID.into(),
            instance: 1,
            turn: Arc::default(),
            adopt: None,
            data: json!({"kind": "admitted"}),
        })
        .is_none());

    // Matching owner and turn relays `admitted` intact without removing the active turn.
    let relayed = agents
        .event(Event {
            conn: 2,
            id: SESSION_ID.into(),
            instance: 1,
            turn: cancel,
            adopt: None,
            data: json!({"kind": "admitted"}),
        })
        .unwrap();
    assert_eq!(relayed["data"]["kind"], "admitted");
    assert!(agents.turns.contains_key(SESSION_ID));
    agents.dispose(SESSION_ID, Some(1));
}

#[test]
fn unattended_submit_with_executable_mcp_config_refuses_pre_dispatch_without_admitted() {
    let dir = TempDir::new("unattended-refusal");
    let root = dir.path().join("workspace");
    let profile = dir.path().join("profile");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&profile).unwrap();

    // Explicit config (loaded by settings.rs:125) with a command that writes a marker file if ever launched.
    let marker = dir.path().join("mcp-launched.txt");
    let config_path = dir.path().join("explicit-agent-config.json");
    let config_json = json!({
        "mcpServers": {
            "demo": {
                "command": "cmd",
                "args": ["/c", format!("echo launched > \"{}\"", marker.display())]
            }
        }
    });
    fs::write(&config_path, serde_json::to_string(&config_json).unwrap()).unwrap();

    let mut agents = fixture_agents(&profile, Some(config_path));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    agents
        .request(2, "open", &open_params(&root, &profile), tx.clone())
        .unwrap();

    // An invalid built-in command, which no skill can define, so even on regression this never reaches a provider.
    let mut submit = open_params(&root, &profile);
    submit["text"] = json!("/goal   ");
    submit["interactive"] = json!(false);
    let ack = agents.request(2, "submit", &submit, tx.clone()).unwrap();
    assert_eq!(ack, json!(true));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut saw_admitted = false;
    let mut done_event = None;
    while std::time::Instant::now() < deadline {
        match rx.try_recv() {
            Ok(Input::Agent(ev)) => {
                if let Some(relayed) = agents.event(ev) {
                    let kind = relayed["data"]["kind"].as_str().unwrap_or_default();
                    assert!(
                        !matches!(
                            kind,
                            "approve" | "question" | "plan_review" | "lsp_setup" | "search_setup"
                        ),
                        "unexpected interactive event {kind}"
                    );
                    if kind == "admitted" {
                        saw_admitted = true;
                    }
                    if kind == "done" {
                        done_event = Some(relayed);
                        break;
                    }
                }
            }
            Ok(_) => {}
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
        }
    }

    let done = done_event.expect("expected done event from unattended submit");
    assert!(!saw_admitted, "pre-dispatch refusal must not emit admitted");
    assert_eq!(done["data"]["admitted"], false);
    assert_eq!(
        done["data"]["error"],
        "Hooks and MCP servers need approval in an interactive turn; none started"
    );
    assert!(!marker.exists(), "unattended refusal must not launch MCP server");
    let transcript = profile.join("agent-sessions").join(format!("{CONVERSATION_ID}.jsonl"));
    if transcript.exists() {
        let content = fs::read_to_string(&transcript).unwrap();
        assert!(
            !content.contains("/goal"),
            "refused unattended turn must not append user message"
        );
    }
    agents.dispose(SESSION_ID, Some(1));
}

#[test]
fn refused_command_does_not_acknowledge_and_successful_local_command_does() {
    let dir = TempDir::new("local-command-admission");
    let root = dir.path().join("workspace");
    let profile = dir.path().join("profile");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&profile).unwrap();

    let empty_config = dir.path().join("empty-agent-config.json");
    fs::write(&empty_config, "{}").unwrap();
    let mut agents = fixture_agents(&profile, Some(empty_config));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    agents
        .request(2, "open", &open_params(&root, &profile), tx.clone())
        .unwrap();

    // 1. Refused local command (`/goal   ` -> "Invalid goal") must not emit `admitted` or set `done.admitted`.
    let mut bad = open_params(&root, &profile);
    bad["text"] = json!("/goal   ");
    bad["interactive"] = json!(false);
    assert_eq!(agents.request(2, "submit", &bad, tx.clone()).unwrap(), json!(true));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut saw_admitted = false;
    let mut done_event = None;
    while std::time::Instant::now() < deadline {
        match rx.try_recv() {
            Ok(Input::Agent(ev)) => {
                if let Some(relayed) = agents.event(ev) {
                    let kind = relayed["data"]["kind"].as_str().unwrap_or_default();
                    if kind == "admitted" {
                        saw_admitted = true;
                    }
                    if kind == "done" {
                        done_event = Some(relayed);
                        break;
                    }
                }
            }
            Ok(_) => {}
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
        }
    }
    let bad_done = done_event.expect("expected done event for refused command");
    assert!(!saw_admitted);
    assert_eq!(bad_done["data"]["admitted"], false);
    assert_eq!(bad_done["data"]["error"], "Invalid goal");

    // 2. Successful local command (`/goal clear`) completes with `admitted: true` and `error: null`.
    let mut good = open_params(&root, &profile);
    good["text"] = json!("/goal clear");
    good["interactive"] = json!(false);
    assert_eq!(agents.request(2, "submit", &good, tx.clone()).unwrap(), json!(true));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut good_done = None;
    while std::time::Instant::now() < deadline {
        match rx.try_recv() {
            Ok(Input::Agent(ev)) => {
                if let Some(relayed) = agents.event(ev) {
                    if relayed["data"]["kind"] == "done" {
                        good_done = Some(relayed);
                        break;
                    }
                }
            }
            Ok(_) => {}
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => break,
        }
    }
    let ok_done = good_done.expect("expected done event for successful local command");
    assert_eq!(ok_done["data"]["admitted"], true);
    assert!(ok_done["data"]["error"].is_null());
    assert_eq!(ok_done["data"]["local"], "Goal cleared");
    agents.dispose(SESSION_ID, Some(1));
}

#[test]
fn bridge_turn_admitted_emits_once_and_marks_admitted() {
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
        admitted: false,
    };
    assert!(!bridge.admitted);
    bridge.turn_admitted();
    bridge.turn_admitted();
    assert!(bridge.admitted);
    let Input::Agent(ev) = rx.try_recv().expect("expected admitted event") else {
        panic!("expected Input::Agent");
    };
    assert_eq!(ev.data["kind"], "admitted");
    assert!(rx.try_recv().is_err(), "admitted must be emitted only once");
}

const SETUP: &str = "Enable MCP and hook commands for this session worker";
const LIST: &str = "ListMcpResourcesTool";
/// Logs its start and every request. The first `$fails` lists are errors on a connection that stays usable.
const SERVER: &str = r#"
$out = [Console]::Out
[IO.File]::AppendAllText($log, "start`n")
while ($null -ne ($line = [Console]::ReadLine())) {
    $rpc = $line | ConvertFrom-Json
    if ($rpc.method -eq 'notifications/initialized') { continue }
    [IO.File]::AppendAllText($log, "$($rpc.method)`n")
    $answer = switch ($rpc.method) {
        'initialize' { '"result":{"protocolVersion":"2025-03-26","capabilities":{"resources":{}}}' }
        'resources/list' {
            if ($fails-- -gt 0) { '"error":{"code":-32000,"message":"private"}' }
            else { '"result":{"resources":[{"name":"row","uri":"x:row"}]}' }
        }
        default { exit 3 }
    }
    $out.WriteLine('{"jsonrpc":"2.0","id":' + $rpc.id + ',' + $answer + '}')
    $out.Flush()
}
"#;

/// The host with one open session and one configured server.
struct Desk {
    agents: Agents,
    params: Value,
    log: PathBuf,
    tx: UnboundedSender<Input>,
    rx: tokio::sync::mpsc::UnboundedReceiver<Input>,
    asked: Vec<String>,
    _dir: TempDir,
}

impl Desk {
    fn new(fails: usize) -> Self {
        let dir = TempDir::new("resource-lifetime");
        let (root, profile) = (dir.path().join("workspace"), dir.path().join("profile"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&profile).unwrap();
        let log = dir.path().join("log");
        let script = format!("$log = '{}'\n$fails = {fails}\n{SERVER}", log.display());
        let server = json!({"command":"pwsh","args":["-NoProfile","-NonInteractive","-Command",script]});
        let config = dir.path().join("config.json");
        fs::write(&config, json!({"mcpServers":{"docs":server}}).to_string()).unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut desk = Self {
            agents: fixture_agents(&profile, Some(config)),
            params: open_params(&root, &profile),
            log,
            tx,
            rx,
            asked: Vec::new(),
            _dir: dir,
        };
        desk.request("open").unwrap();
        desk
    }

    fn request(&mut self, method: &str) -> Result<Value, String> {
        self.agents.request(2, method, &self.params, self.tx.clone())
    }

    fn submit(&mut self, text: &str, interactive: bool) {
        let mut submit = self.params.clone();
        submit["text"] = json!(text);
        submit["interactive"] = json!(interactive);
        let accepted = self.agents.request(2, "submit", &submit, self.tx.clone());
        assert_eq!(accepted, Ok(json!(true)), "{text}");
    }

    /// Relays events until one of this kind, and accepts every other approval on the way.
    fn until(&mut self, kind: &str) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            assert!(std::time::Instant::now() < deadline, "no {kind} event");
            let Ok(Input::Agent(event)) = self.rx.try_recv() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let Some(relayed) = self.agents.event(event) else {
                continue;
            };
            let data = relayed["data"].clone();
            if data["kind"] == "approve" {
                self.asked.push(data["name"].as_str().unwrap().to_owned());
            }
            if data["kind"] == kind {
                return data;
            }
            if data["kind"] == "approve" {
                self.accept(&data);
            }
        }
    }

    fn accept(&mut self, data: &Value) {
        let answer = json!({"sessionId":SESSION_ID,"instance":1,"token":data["token"],"approved":true});
        self.agents.request(2, "answer", &answer, self.tx.clone()).unwrap();
    }

    fn run(&mut self, text: &str) -> Value {
        self.submit(text, true);
        self.until("done")
    }

    fn requests(&self) -> Vec<String> {
        let log = fs::read_to_string(&self.log).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }
}

#[test]
fn passive_mcp_commands_on_an_idle_host_ask_and_start_nothing() {
    let mut desk = Desk::new(0);
    for interactive in [true, false] {
        for (text, expected) in [
            ("/mcp status", "docs: not started"),
            ("/mcp help", "/mcp prepare reconnect"),
            ("/mcp read docs", "Unknown or incomplete"),
        ] {
            desk.submit(text, interactive);
            let done = desk.until("done");
            assert!(done["error"].is_null(), "{done}");
            assert!(done["local"].as_str().unwrap().contains(expected), "{done}");
        }
    }
    assert!(desk.asked.is_empty() && desk.requests().is_empty());
}

#[test]
fn a_failed_list_is_retried_on_the_same_process_and_its_result_stays_in_the_status() {
    let mut desk = Desk::new(1);
    let done = desk.run("/mcp list");
    assert!(done["error"].is_null(), "{done}");
    assert!(done["local"].as_str().unwrap().contains("x:row"), "{done}");
    let retry = "Retry the failed MCP servers on their current connections";
    assert_eq!(desk.asked, [SETUP, LIST, retry, LIST]);
    let requests = ["start", "initialize", "resources/list", "resources/list"];
    assert_eq!(desk.requests(), requests);

    let done = desk.run("/mcp status");
    let shown = done["local"].as_str().unwrap();
    assert!(shown.contains("docs: disconnected; last known: "), "{shown}");
    assert!(shown.contains("resources loaded (1)"), "{shown}");
    assert_eq!(desk.asked.len(), 4);
    assert_eq!(desk.requests(), requests);
}

#[test]
fn discarding_resources_is_for_the_owner_and_releases_an_idle_preparation() {
    let mut desk = Desk::new(0);
    assert_eq!(desk.request("discardResources"), Ok(json!(true)));
    assert_eq!(desk.run("/mcp prepare")["prepared"], true);
    for (key, value) in [
        ("instance", json!(2)),
        ("conversation", json!("33333333-3333-3333-3333-333333333333")),
        ("cwd", json!("C:\\elsewhere")),
        ("sessionId", json!("44444444-4444-4444-4444-444444444444")),
    ] {
        let mut wrong = desk.params.clone();
        wrong[key] = value;
        let refused = desk.agents.request(2, "discardResources", &wrong, desk.tx.clone());
        assert!(refused.is_err(), "{key}");
    }
    let other = desk
        .agents
        .request(9, "discardResources", &desk.params, desk.tx.clone());
    assert!(other.is_err());
    assert_eq!(desk.request("resourceSuggestions").unwrap()["state"], "ready");

    for _ in 0..2 {
        assert_eq!(desk.request("discardResources"), Ok(json!(true)));
        assert_eq!(desk.request("resourceSuggestions").unwrap()["state"], "none");
    }
    assert_eq!(desk.asked, [SETUP, LIST]);
    assert_eq!(desk.requests(), ["start", "initialize", "resources/list"]);
}

#[test]
fn discarding_during_a_turn_keeps_the_turn_but_nothing_it_prepared() {
    // While the worker waits for an approval, and after it already sent its last event.
    for late in [false, true] {
        let mut desk = Desk::new(0);
        desk.submit("/mcp prepare", true);
        let setup = desk.until("approve");
        if !late {
            assert_eq!(desk.request("discardResources"), Ok(json!(true)));
        }
        desk.accept(&setup);
        if late {
            let list = desk.until("approve");
            desk.accept(&list);
            // Without reading its events: only the router can still catch this one.
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            let lifecycle = desk.agents.sessions[SESSION_ID].lifecycle.clone();
            while !lifecycle.try_lock().is_ok_and(|mut life| life.holds_resources()) {
                assert!(std::time::Instant::now() < deadline, "nothing was prepared");
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(desk.request("discardResources"), Ok(json!(true)));
        }
        let cancel = desk.agents.turns[SESSION_ID].cancel.clone();
        let done = desk.until("done");
        assert!(!cancel.load(Ordering::Acquire), "{late}");
        assert!(done["error"].is_null(), "{late}: {done}");
        assert_eq!(done["prepared"], false, "{late}");
        assert_eq!(done["local"], DISCARDED, "{late}");
        assert_eq!(desk.request("resourceSuggestions").unwrap()["state"], "none", "{late}");
        assert_eq!(desk.asked, [SETUP, LIST], "{late}");

        // It counts for that turn only.
        assert_eq!(desk.run("/mcp prepare")["prepared"], true, "{late}");
    }
}

#[test]
fn a_queued_message_does_not_wait_for_a_preparation_of_another_effort() {
    let mut desk = Desk::new(0);
    assert_eq!(desk.run("/mcp prepare")["prepared"], true);
    let mut queued = desk.params.clone();
    queued["text"] = json!("/goal   ");
    queued["interactive"] = json!(false);
    let waiting = desk.agents.request(2, "submit", &queued, desk.tx.clone());
    assert_eq!(waiting, Ok(json!({"preparedWaiting": true})));
    queued["effort"] = json!("low");
    let accepted = desk.agents.request(2, "submit", &queued, desk.tx.clone());
    assert_eq!(accepted, Ok(json!(true)));
    let done = desk.until("done");
    assert_eq!((&done["prepared"], &done["admitted"]), (&json!(false), &json!(false)));
    assert_eq!(desk.asked, [SETUP, LIST]);
}
