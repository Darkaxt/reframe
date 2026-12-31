//! Startup of several real child processes of which some fail.
use super::*;
use crate::process::resources::ServerFailureKind;
use crate::process::tests::tool_text;

const RESOURCES: &str = include_str!("../../../tests/resources.ps1");
const TOOLS: &str = include_str!("../../../tests/discovery.ps1");
/// Ends when it is asked to initialize.
const EXITS: &str = "[Console]::ReadLine() | Out-Null; exit 5";
/// Reads the request and never answers. Ends with its input.
const STALLS: &str = "while ($null -ne [Console]::ReadLine()) { }";

fn server(script: &str) -> Value {
    json!({ "command": "pwsh", "args": ["-NoProfile", "-NonInteractive", "-Command", script] })
}

fn config(servers: &[(&str, &str)]) -> Value {
    let mut config = json!({ "mcpServers": {} });
    for (name, script) in servers {
        config["mcpServers"][*name] = server(script);
    }
    config
}

fn row(ext: &Extensions, server: &str) -> Value {
    let status = ext.resource_status();
    let mut rows = status["servers"].as_array().unwrap().iter();
    rows.find(|row| row["server"] == server).unwrap().clone()
}

#[test]
fn a_server_that_ends_during_initialize_costs_no_healthy_one_in_either_order() {
    let cancel = AtomicBool::new(false);
    for order in [["bad", "good", "tools"], ["tools", "good", "bad"]] {
        let dir = tempfile::tempdir().unwrap();
        let servers = order.map(|name| match name {
            "bad" => (name, EXITS),
            "good" => (name, RESOURCES),
            _ => (name, TOOLS),
        });
        let mut ext = Extensions::begin(dir.path(), &config(&servers), &cancel).unwrap();
        ext.finish_discovery(true, &cancel).unwrap();
        // The next turn runs without an error, too.
        ext.refresh(&cancel).unwrap();

        let status = ext.resource_status();
        assert_eq!(status["startup"], "incomplete", "{order:?}");
        let rows = status["servers"].as_array().unwrap().iter();
        let names: Vec<_> = rows.map(|row| row["server"].as_str().unwrap()).collect();
        assert_eq!(names, order);
        let bad = row(&ext, "bad");
        assert_eq!((&bad["connected"], &bad["summary"]), (&json!(false), &json!("error")));
        assert!(bad["capabilities"]["resources"].is_null() && bad["startupError"].is_string());
        assert_eq!(row(&ext, "good")["connected"], true);

        let all = names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        let list = ext.list_resources(None, &all, &cancel).unwrap();
        assert_eq!(list.resources.len(), 2);
        assert_eq!(list.failures.len(), 1);
        assert_eq!(list.failures[0].server, "bad");
        assert_eq!(list.failures[0].kind, ServerFailureKind::Disconnected);
        let list = ext.list_resources(Some("good"), &all, &cancel).unwrap();
        assert!(list.failures.is_empty());
        ext.read_resource("good", "fixture:two", &all, &cancel).unwrap();
        let refused = ext.list_resources(Some("bad"), &all, &cancel).unwrap_err();
        assert!(refused.message().contains("not connected"), "{}", refused.message());
        // A listing does not hide why the server is missing.
        assert_eq!(row(&ext, "bad"), bad);
        // The slot of the tool is right in both orders.
        assert!(tool_text(&mut ext, "mcp__tools__before").unwrap().contains("changed"));

        assert!(ext.startup_note().unwrap().contains("bad ("));
        assert!(!ext.lost_connection(&cancel));
    }
}

#[test]
fn a_stalled_server_spends_only_its_own_time() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let servers = config(&[("stalled", STALLS), ("good", RESOURCES)]);
    let (mut ext, launches) = Extensions::configured(root_path(dir.path()).unwrap(), &servers).unwrap();
    let started = start(&ext.root, &launches, Duration::from_secs(15), &cancel).unwrap();
    ext.install(started).unwrap();
    assert_eq!(ext.connected(&cancel), ["good"]);
    let stalled = row(&ext, "stalled");
    assert_eq!(
        stalled["resources"],
        json!({ "state": "error", "lastError": "timeout" })
    );
}

#[test]
fn without_any_running_server_the_failures_are_reported_once_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let mut servers = config(&[("first", EXITS)]);
    servers["mcpServers"]["second"] = json!({ "command": "reframe-missing-fixture" });
    servers["hooks"] = json!({"SessionEnd":[{"hooks":[{"type":"command","command":"true"}]}]});
    let mut ext = Extensions::open(dir.path(), &servers, &cancel).unwrap();
    assert_eq!(ext.resource_status()["startup"], "failed");
    assert_eq!(row(&ext, "second")["tools"]["lastError"], "not_started");
    let error = ext.refresh(&cancel).unwrap_err();
    assert!(
        error.contains("MCP first: ") && error.contains("MCP second: "),
        "{error}"
    );
    ext.refresh(&cancel).unwrap();
    assert!(ext.end_hooks().is_some());
    // A preparation has nothing to use, so it sets up anew.
    assert!(ext.lost_connection(&cancel));
}

#[test]
fn an_invalid_configuration_starts_no_server_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let ran = dir.path().join("ran");
    let script = format!("[IO.File]::WriteAllText('{}', 'x'); {STALLS}", ran.display());
    for invalid in [
        json!({ "command": "pwsh", "env": {} }),
        json!({ "command": "pwsh", "args": [1] }),
        json!({ "command": "tools/server.exe" }),
        json!({ "type": "http", "command": "pwsh" }),
        json!({}),
    ] {
        let mut servers = config(&[("good", &script)]);
        servers["mcpServers"]["wrong"] = invalid.clone();
        for start in [Extensions::open, Extensions::begin] {
            let error = start(dir.path(), &servers, &cancel).err().unwrap();
            assert!(error.starts_with("MCP wrong: "), "{invalid}: {error}");
        }
    }
    assert!(!ran.exists());
}

#[test]
fn cancelling_the_wait_stops_the_startup_and_keeps_the_names() {
    let dir = tempfile::tempdir().unwrap();
    let (cancel, live) = (AtomicBool::new(false), AtomicBool::new(false));
    let asked = dir.path().join("asked");
    let script = format!(
        "[Console]::ReadLine() | Out-Null; [IO.File]::WriteAllText('{}', 'x'); {STALLS}",
        asked.display()
    );
    let mut ext = Extensions::begin(dir.path(), &config(&[("stalled", &script)]), &live).unwrap();
    let started = Instant::now();
    let error = thread::scope(|scope| {
        scope.spawn(|| {
            while !asked.exists() && started.elapsed() < Duration::from_secs(20) {
                thread::sleep(TICK);
            }
            cancel.store(true, Ordering::Release);
        });
        ext.finish_discovery(true, &cancel).unwrap_err()
    });
    assert!(error.contains("cancelled"), "{error}");
    assert!(started.elapsed() < RPC_TIMEOUT);
    assert!(ext.pending.is_none() && ext.connected(&live).is_empty());
    assert_eq!(ext.resource_status()["startup"], "failed");
    assert_eq!(row(&ext, "stalled")["summary"], "error");
}
