//! Preparation, sending and release against one real stdio server that records every request.
use crate::{lifecycle::TurnInput, lifecycle::PREPARED_WAITING, Attachments, Lifecycle, Provider, Session, Ui};
use serde_json::{json, Value};
use std::{
    fs, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

mod lifetime;

const SETUP: &str = "Enable MCP and hook commands for this session worker";
const LIST: &str = "ListMcpResourcesTool";
const READ: &str = "ReadMcpResourceTool";
const SETUP_END: &str = "Enable these commands for this worker and SessionEnd on session close";
/// Every read announces that the list changed. The server holds `log.lock` while it runs, so a second one cannot start
/// beside it. If `log.then` exists it waits for `log.go` after a listing, then does what `log.then` says. `log.list`
/// replaces the listed rows.
const SERVER: &str = r#"
try { $lock = [IO.File]::Open("$log.lock", 'OpenOrCreate', 'ReadWrite', 'None') }
catch { exit 3 }
if ([IO.File]::Exists("$log.observe")) { [IO.File]::WriteAllText("$log.pid", "$PID") }
$out = [Console]::Out
while ($null -ne ($line = [Console]::ReadLine())) {
    $rpc = $line | ConvertFrom-Json
    if ($rpc.method -eq 'notifications/initialized') { continue }
    [IO.File]::AppendAllText($log, "$($rpc.method) $($rpc.params.uri)".Trim() + "`n")
    $result = switch ($rpc.method) {
        'initialize' { '{"protocolVersion":"2025-03-26","capabilities":{"resources":{"listChanged":true}}}' }
        'resources/list' {
            if (Test-Path "$log.list") { [IO.File]::ReadAllText("$log.list") }
            else { '{"resources":[{"name":"Alpha notes","uri":"x:a"},{"name":"Beta notes","uri":"x:b"}]}' }
        }
        'resources/read' {
            $out.WriteLine('{"jsonrpc":"2.0","method":"notifications/resources/list_changed"}')
            '{"contents":[{"uri":"x:a","text":"alpha text"},{"uri":"x:a","mimeType":"image/png","blob":"AQID"}]}'
        }
        default { exit 3 }
    }
    $out.WriteLine('{"jsonrpc":"2.0","id":' + $rpc.id + ',"result":' + $result + '}')
    $out.Flush()
    if ($rpc.method -eq 'resources/list' -and (Test-Path "$log.then")) {
        while (-not (Test-Path "$log.go")) { Start-Sleep -Milliseconds 20 }
        if ([IO.File]::ReadAllText("$log.then") -eq 'end') { exit 0 }
        $out.WriteLine('{"jsonrpc":"2.0","method":"notifications/resources/list_changed"}')
        $out.Flush()
    }
}
"#;

/// Polls for something another process does.
fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Client {
    manual: bool,
    asked: Vec<String>,
    events: Vec<Value>,
    shown: Vec<String>,
    /// Runs while the approval of a listing waits, and decides it.
    during: Box<dyn FnMut() -> bool>,
    /// Decides everything that is not a setup, by name.
    answer: Box<dyn FnMut(&str) -> bool>,
    /// Held by a running server.
    lock: PathBuf,
    refuse_setup: bool,
    /// Fails to show that something is prepared.
    broken: bool,
}

impl Client {
    fn last_state(&self) -> &Value {
        let mut states = self.events.iter().rev();
        &states.find(|e| e["kind"] == "mcp_prepared").expect("no state shown")["state"]
    }
}

impl Ui for Client {
    fn interviews_allowed(&self) -> bool {
        self.manual
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        self.asked.push(name.to_owned());
        if name == SETUP || name == SETUP_END {
            // Switch preflight can approve hooks while the old MCP preparation is still owned.
            if input["configuration"]["mcpServers"].get("docs").is_some() {
                eventually("an old server still runs during a new MCP setup", || {
                    !self.lock.exists() || fs::OpenOptions::new().write(true).open(&self.lock).is_ok()
                });
            }
            return !self.refuse_setup;
        }
        (self.answer)(name) && (name != LIST || (self.during)())
    }
    fn status(&mut self, status: Value) -> Result<(), String> {
        let fails = self.broken && status["state"] == "ready";
        self.events.push(status);
        if fails {
            return Err("client gone".into());
        }
        Ok(())
    }
    fn delta(&mut self, text: &str) -> Result<(), String> {
        self.shown.push(text.to_owned());
        Ok(())
    }
}

struct Desk {
    dir: tempfile::TempDir,
    path: PathBuf,
    config: PathBuf,
    life: Lifecycle,
    ui: Client,
}

fn provider() -> Provider {
    Provider::new("chatgpt", "codexplan", None).unwrap()
}

impl Desk {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        drop(Session::open(dir.path(), &path, false, provider(), Arc::default()).unwrap());
        let script = format!("$log = '{}'\n{SERVER}", dir.path().join("log").display());
        let server = json!({"command":"pwsh","args":["-NoProfile","-NonInteractive","-Command",script]});
        let config = dir.path().join("config.json");
        fs::write(&config, json!({"mcpServers":{"docs":server}}).to_string()).unwrap();
        let lock = dir.path().join("log.lock");
        Self {
            path,
            config,
            dir,
            life: Lifecycle::new(true),
            ui: Client {
                lock,
                refuse_setup: false,
                broken: false,
                manual: true,
                asked: Vec::new(),
                events: Vec::new(),
                shown: Vec::new(),
                during: Box::new(|| true),
                answer: Box::new(|_| true),
            },
        }
    }

    fn send(&mut self, prompt: &str, cancel: &Arc<AtomicBool>) -> Result<Option<Session>, String> {
        let input = TurnInput {
            prompt,
            root: self.dir.path(),
            path: &self.path,
            provider: provider(),
            cancel: cancel.clone(),
            config: Some(&self.config),
        };
        self.life.open_input(input, &mut self.ui)
    }

    /// The one session of the console client, set up as at its start.
    fn console(&mut self) -> Session {
        let mut session = Session::open(self.dir.path(), &self.path, true, provider(), Arc::default()).unwrap();
        session.configure(Some(&self.config), &mut self.ui).unwrap();
        self.life.start(&mut session).unwrap();
        session
    }

    fn enter(&mut self, session: &mut Session, prompt: &str) -> Result<(), String> {
        let mut images = Attachments::default();
        self.life
            .console_input(session, Some(&self.config), prompt, &mut images, &mut self.ui)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.dir.path().join(name), text).unwrap();
    }

    fn requests(&self) -> Vec<String> {
        let log = fs::read_to_string(self.dir.path().join("log")).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }
}

/// Settings that are still valid but no longer the approved ones.
fn change(config: &Path) {
    let mut value: Value = serde_json::from_slice(&fs::read(config).unwrap()).unwrap();
    value["permissions"] = json!({"deny":["Bash"]});
    fs::write(config, value.to_string()).unwrap();
}

#[test]
fn a_dropped_request_leaves_one_preparation_that_only_the_next_manual_message_uses() {
    fn sendable<T: Send>() {}
    sendable::<Lifecycle>();

    let mut desk = Desk::new();
    let request = Arc::<AtomicBool>::default();
    assert!(desk.send("/mcp prepare", &request).unwrap().is_none());
    request.store(true, Ordering::Release); // The host does this when it drops any finished request.
    assert!(desk.life.holds_resources() && desk.life.needs_finish());
    assert_eq!(desk.ui.asked, [SETUP, LIST]);
    let listed = ["initialize", "resources/list"];
    assert_eq!(desk.requests(), listed);

    let found = desk.life.resource_suggestions("alph");
    assert_eq!(found["state"], "ready");
    assert_eq!(found["items"][0]["insert"], "@docs:x:a ");
    let events = desk.ui.events.len();
    desk.ui.manual = false;
    for queued in ["read @docs:x:a", "/mcp status", "/mcp discard"] {
        assert!(desk.send(queued, &Arc::default()).is_err(), "{queued}");
    }
    let refused = desk.send("read @docs:x:a", &Arc::default()).err();
    assert_eq!(refused.as_deref(), Some(PREPARED_WAITING));
    assert_eq!((desk.ui.asked.len(), desk.ui.events.len()), (2, events));
    assert_eq!(desk.requests(), listed);

    desk.ui.manual = true;
    let prompt = "compare @docs:x:a, @docs:x:a and @docs:x:b with @other:x:a";
    let mut session = desk.send(prompt, &Arc::default()).unwrap().unwrap();
    assert!(!desk.life.holds_resources());
    assert_eq!(desk.requests(), listed, "sending reuses the connection and the list");
    let context = session.resource_mentions(prompt, &mut desk.ui).unwrap();
    assert_eq!(context.matches("alpha text").count(), 1);
    assert!(context.contains("[Binary content: image/png]") && !context.contains("AQID"));
    assert!(!context.contains("Full contents"), "the image was left out");
    // The read of the first one announced a new list, so the second is neither asked about nor read.
    assert!(context.contains("\"docs:x:b\" was NOT attached"));
    assert!(!context.contains("other"));
    assert_eq!(desk.ui.asked, [SETUP, LIST, READ]);
    assert_eq!(desk.requests(), ["initialize", "resources/list", "resources/read x:a"]);

    drop(session);
    assert!(!desk.life.needs_finish());
    let next = desk.send("next", &Arc::default()).unwrap();
    assert!(next.is_some());
    assert_eq!(desk.ui.asked, [SETUP, LIST, READ, SETUP], "no consent is inherited");
}

#[test]
fn a_prepared_writer_matches_the_launch_root_and_drops_its_rows_after_a_move() {
    for approve_move in [false, true] {
        let mut desk = Desk::new();
        let launch = desk.dir.path().to_owned();
        let sub = launch.join("sub");
        fs::create_dir(&sub).unwrap();
        let mut session = Session::open(&launch, &desk.path, true, provider(), Arc::default()).unwrap();
        session.configured = true; // Persist a directory change without starting any fixture servers yet.
        session.change_directory("sub", &mut desk.ui).unwrap();
        drop(session);

        assert!(desk.send("/mcp prepare", &Arc::default()).unwrap().is_none());
        assert_eq!(desk.life.prepared_session().unwrap().root, sub);
        desk.ui.manual = false;
        assert_eq!(
            desk.send("queued", &Arc::default()).err().as_deref(),
            Some(PREPARED_WAITING)
        );
        assert!(desk.life.prepared_session().is_some());
        desk.ui.manual = true;
        let mut session = desk.send("/cd ..", &Arc::default()).unwrap().unwrap();
        assert!(session.resources.is_prepared());
        assert_eq!(desk.requests(), ["initialize", "resources/list"]);
        desk.ui.answer = Box::new(move |title| approve_move || !title.starts_with("Start these MCP commands"));
        session.turn("/cd ..", &mut desk.ui).unwrap();
        assert_eq!(session.root, launch);
        assert!(!session.resources.is_prepared());
        session.extensions.finish_discovery(true, &session.cancel).unwrap();
        if approve_move {
            // The replacement cannot initialize until the old connection releases the fixture's exclusive log lock.
            assert_eq!(desk.requests(), ["initialize", "resources/list", "initialize"]);
            assert!(!session.resource_inventory().is_empty());
        } else {
            assert_eq!(desk.requests(), ["initialize", "resources/list"]);
            assert!(session.resource_inventory().is_empty());
        }
        desk.life.close_turn(session);
    }
}

// Keep a handle to the exact fixture process before dropping its session; do not look up a recycled PID afterward.
#[allow(unsafe_code)]
fn observe_fixture(root: &Path) -> OwnedHandle {
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

    let pid = fs::read_to_string(root.join("log.pid"))
        .expect("the MCP fixture did not record its PID")
        .parse::<u32>()
        .expect("invalid MCP fixture PID");
    // SAFETY: this opens a non-inheritable synchronization handle only, while the fixture is still owned.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(
        !handle.is_null(),
        "could not observe the old MCP process: {}",
        io::Error::last_os_error()
    );
    // SAFETY: the successful OpenProcess returned an owned handle that this test closes on drop.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

#[allow(unsafe_code)]
fn fixture_exit_status(process: &OwnedHandle) -> io::Result<bool> {
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::WaitForSingleObject,
    };

    // SAFETY: this borrows a live process handle; a zero timeout observes without blocking.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

#[test]
fn a_switch_keeps_only_the_old_mcp_until_adoption_then_waits_for_foreground_setup() {
    for first in ["/mcp prepare", "/mcp read docs x:a"] {
        let mut desk = Desk::new();
        let root = desk.dir.path().to_owned();
        let target_id = uuid::Uuid::new_v4();
        let target_path = root.join(format!("{target_id}.jsonl"));
        drop(Session::open(&root, &target_path, false, provider(), Arc::default()).unwrap());
        let target_config = root.join("target.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&desk.config).unwrap()).unwrap();
        config["hooks"] =
            json!({"SessionStart":[{"hooks":[{"type":"command","command":"echo start >> switch-starts"}]}]});
        fs::write(&target_config, config.to_string()).unwrap();
        desk.write("log.observe", "");
        assert!(desk.send("/mcp prepare", &Arc::default()).unwrap().is_none());
        let old_process = observe_fixture(&root);
        let listed = ["initialize", "resources/list"];
        let switch = |desk: &mut Desk, cancel: Arc<AtomicBool>| {
            crate::workspace_history::prepare_resume_switch(
                desk.life.prepared_session(),
                &root,
                target_id,
                &root,
                provider(),
                Some(&target_config),
                cancel,
                &mut desk.ui,
            )
        };
        desk.ui.refuse_setup = true;
        assert_eq!(
            switch(&mut desk, Arc::default()).err().as_deref(),
            Some("Extension configuration not approved")
        );
        assert!(desk.life.holds_resources());
        assert_eq!(desk.requests(), listed);
        desk.ui.refuse_setup = false;

        let cancel = Arc::<AtomicBool>::default();
        let target = switch(&mut desk, cancel.clone()).unwrap();
        cancel.store(true, Ordering::Release);
        drop(target); // Adoption was cancelled, so the caller rolls back by dropping the target.
        assert!(desk.life.holds_resources());
        assert_eq!(desk.requests(), listed);

        let mut target = switch(&mut desk, Arc::default()).unwrap();
        assert!(target.session().configured && target.session().resources.setup_due);
        assert_eq!(
            desk.requests(),
            listed,
            "preflight does not start the target MCP server"
        );
        let lock_error = fs::OpenOptions::new().write(true).open(&desk.ui.lock).unwrap_err();
        assert_eq!(
            lock_error.raw_os_error(),
            Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32),
            "the old server must own the lock before adoption ({first}): {lock_error}"
        );
        assert!(
            !fixture_exit_status(&old_process).unwrap(),
            "old server exited before adoption ({first})"
        );
        let mut next = Lifecycle::new(true);
        next.start(target.session_mut()).unwrap();
        let mut target = target.commit();
        assert!(desk.life.discard_resources());
        let exit_at_discard = fixture_exit_status(&old_process);
        let lock_at_discard = fs::OpenOptions::new().write(true).open(&desk.ui.lock).map(drop);
        assert!(target.configured && target.resources.setup_due);
        let mut images = Attachments::default();
        for passive in ["/status", "/mcp status", "/mcp help", "/mcp discard"] {
            next.console_input(&mut target, Some(&target_config), passive, &mut images, &mut desk.ui)
                .unwrap();
        }
        assert_eq!(desk.requests(), listed);
        let exit_after_passive = fixture_exit_status(&old_process);
        let lock_after_passive = fs::OpenOptions::new().write(true).open(&desk.ui.lock).map(drop);
        assert!(
            matches!(exit_at_discard, Ok(true))
                && lock_at_discard.is_ok()
                && matches!(exit_after_passive, Ok(true))
                && lock_after_passive.is_ok(),
            "MCP release after adoption ({first}): discard (old process exited: {exit_at_discard:?}, lock open: {lock_at_discard:?}); after passive commands (old process exited: {exit_after_passive:?}, lock open: {lock_after_passive:?})"
        );
        let prompts = desk.ui.asked.len();
        next.console_input(&mut target, Some(&target_config), first, &mut images, &mut desk.ui)
            .unwrap();
        assert_eq!(desk.ui.asked[prompts], SETUP);
        let second = if first == "/mcp prepare" {
            "resources/list"
        } else {
            "resources/read x:a"
        };
        assert_eq!(desk.requests(), ["initialize", "resources/list", "initialize", second]);
        assert_eq!(
            fs::read_to_string(root.join("switch-starts")).unwrap().lines().count(),
            1
        );
        next.cancel_console(&mut target, &mut desk.ui);
    }
}

#[test]
fn nothing_is_held_after_a_refusal_a_cancellation_or_a_change_during_the_approval() {
    for case in ["refused", "cancelled", "changed", "instructions"] {
        let mut desk = Desk::new();
        let request = Arc::<AtomicBool>::default();
        let (flag, config) = (request.clone(), desk.config.clone());
        desk.ui.during = Box::new(move || {
            match case {
                "cancelled" => flag.store(true, Ordering::Release),
                "changed" => change(&config),
                "instructions" => fs::write(config.with_file_name("AGENTS.md"), "changed").unwrap(),
                _ => return false,
            }
            true
        });
        assert!(desk.send("/mcp prepare", &request).is_err(), "{case}");
        assert!(!desk.life.holds_resources(), "{case}");
        assert_eq!(desk.life.resource_suggestions("")["state"], "none", "{case}");
        assert_eq!(desk.ui.last_state(), "none", "{case}");
        // The transcript has no writer left.
        let again = desk
            .life
            .resume_turn(desk.dir.path(), &desk.path, provider(), Arc::default());
        assert!(again.is_ok(), "{case}");
    }
}

#[test]
fn changed_settings_release_a_preparation_instead_of_blocking_or_serving_a_queued_message() {
    let mut desk = Desk::new();
    desk.send("/mcp prepare", &Arc::default()).unwrap();
    change(&desk.config);
    desk.ui.manual = false;
    let refused = desk.send("queued", &Arc::default()).err().unwrap();
    assert_ne!(refused, PREPARED_WAITING);
    assert!(!desk.life.holds_resources());
    assert_eq!(desk.ui.asked, [SETUP, LIST]);
}

#[test]
fn the_console_session_prepares_in_place_for_one_message_and_reconnects_only_on_request() {
    let mut desk = Desk::new();
    let mut session = desk.console();
    let once = ["initialize", "resources/list"];
    for (prompt, state, asked) in [
        ("/mcp prepare", "ready", 2),
        ("/mcp status", "ready", 2),
        ("/jobs", "ready", 2),
        ("/status", "none", 2),
        ("/status", "none", 2),
        ("/mcp prepare", "ready", 4),
        ("/mcp prepare reconnect", "ready", 6),
        ("/mcp discard", "none", 6),
    ] {
        desk.enter(&mut session, prompt).unwrap();
        assert_eq!(session.resource_suggestions("")["state"], state, "{prompt}");
        assert_eq!(desk.ui.last_state(), state, "{prompt}");
        assert_eq!(desk.ui.asked.len(), asked, "{prompt}");
        let connected = session.extensions.connected(&session.cancel);
        assert_eq!(connected.len(), usize::from(state == "ready"), "{prompt}");
    }
    assert_eq!(desk.ui.asked, [SETUP, LIST].repeat(3));
    assert_eq!(desk.requests(), once.repeat(3));

    desk.enter(&mut session, "/mcp prepare").unwrap();
    // Escape in the line editor.
    assert!(desk.life.cancel_console(&mut session, &mut desk.ui));
    assert_eq!(desk.ui.last_state(), "none");
    assert!(session.extensions.connected(&session.cancel).is_empty());
    assert!(!desk.life.cancel_console(&mut session, &mut desk.ui));
}

#[test]
fn changed_settings_end_a_console_preparation_and_a_refused_setup_does_not_bring_the_old_consent_back() {
    let mut desk = Desk::new();
    let mut value: Value = serde_json::from_slice(&fs::read(&desk.config).unwrap()).unwrap();
    value["hooks"] = json!({"SessionEnd":[{"matcher":"other","hooks":[{"type":"command","command":"cat >> ends"}]}]});
    desk.write("config.json", &value.to_string());
    let mut session = desk.console();
    desk.enter(&mut session, "/mcp prepare").unwrap();
    change(&desk.config);
    desk.ui.refuse_setup = true;
    for prompt in ["/mcp list", "hello @docs:x:a", "/mcp prepare"] {
        assert!(desk.enter(&mut session, prompt).is_err(), "{prompt}");
        assert_eq!(desk.ui.asked.last().unwrap(), SETUP_END, "{prompt}");
        assert_eq!(desk.ui.last_state(), "none", "{prompt}");
        assert!(session.extensions.connected(&session.cancel).is_empty(), "{prompt}");
    }
    assert!(session.extensions.end_hooks().is_some() && desk.life.needs_finish());
    let asked = desk.ui.asked.len();
    for prompt in ["/mcp status", "/mcp help", "/jobs", "/mcp discard"] {
        desk.enter(&mut session, prompt).unwrap();
    }
    assert_eq!(desk.ui.asked.len(), asked, "none of these needs a setup");
    assert_eq!(desk.requests(), ["initialize", "resources/list"]);

    desk.ui.refuse_setup = false;
    desk.enter(&mut session, "/mcp list").unwrap();
    assert_eq!(desk.ui.asked[asked..], [SETUP_END, LIST]);
    assert_eq!(desk.requests(), ["initialize", "resources/list"].repeat(2));
}

#[test]
fn a_lost_server_ends_a_preparation_but_a_changed_list_does_not() {
    for (then, held) in [("end", false), ("change", true)] {
        let mut desk = Desk::new();
        desk.write("log.then", then);
        desk.send("/mcp prepare", &Arc::default()).unwrap();
        assert!(desk.life.holds_resources(), "{then}");
        desk.write("log.go", "");
        if held {
            eventually("the change arrives", || {
                desk.life.resource_suggestions("")["state"] == "changed"
            });
        } else {
            eventually("the loss is noticed", || !desk.life.holds_resources());
        }
        assert_eq!(desk.life.holds_resources(), held, "{then}");
        desk.ui.manual = false;
        let refused = desk.send("queued", &Arc::default()).err().unwrap();
        assert_eq!(refused == PREPARED_WAITING, held, "{then}: {refused}");
        assert_eq!(desk.ui.last_state(), if held { "ready" } else { "none" }, "{then}");
        assert_eq!(desk.ui.asked, [SETUP, LIST], "{then}");
    }

    let mut desk = Desk::new();
    desk.write("log.then", "end");
    let mut session = desk.console();
    desk.enter(&mut session, "/mcp prepare").unwrap();
    desk.write("log.go", "");
    eventually("the console notices the loss while typing", || {
        session.resource_suggestions("")["state"] == "none"
    });
    desk.ui.refuse_setup = true;
    assert!(desk.enter(&mut session, "/mcp list").is_err());
    assert_eq!(desk.ui.asked, [SETUP, LIST, SETUP]);
}

#[test]
fn a_preparation_the_client_could_not_show_is_released() {
    let mut desk = Desk::new();
    desk.ui.broken = true;
    assert!(desk.send("/mcp prepare", &Arc::default()).is_err());
    assert_eq!(desk.ui.last_state(), "none");
    assert!(!desk.life.holds_resources());

    let mut session = desk.console();
    assert!(desk.enter(&mut session, "/mcp prepare").is_err());
    assert_eq!(desk.ui.last_state(), "none");
    assert!(session.extensions.connected(&session.cancel).is_empty());
}
