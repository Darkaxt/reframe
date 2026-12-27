use super::{
    diagnostics::Diagnostics,
    document::{self, Document},
    render,
    server::{Server, Spec},
    OPS,
};
use crate::process;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

fn peer_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("lsp.ps1")
}

fn powershell(root: &Path) -> PathBuf {
    process::resolve(root, "powershell.exe")
        .or_else(|_| process::resolve(root, "pwsh.exe"))
        .expect("PowerShell executable required for Windows stdio LSP fixture")
}

pub(super) fn make_spec(root: &Path, trace: &Path, mode: &str, restarts: u64) -> Spec {
    let exe = powershell(root);
    Spec {
        name: "plugin:fixture:unit".into(),
        source: "fixture@unit".into(),
        root: root.to_path_buf(),
        cwd: root.to_path_buf(),
        exe,
        args: vec![
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-File".into(),
            peer_script().to_string_lossy().into_owned(),
            "-Trace".into(),
            trace.to_string_lossy().into_owned(),
            "-Mode".into(),
            mode.into(),
        ],
        env: Vec::new(),
        languages: vec![(".rs".into(), "rust".into())],
        options: json!({}),
        timeout: Duration::from_secs(15),
        restarts,
        display: json!({"server":"plugin:fixture:unit"}),
    }
}

pub(super) fn read_trace(trace: &Path) -> Vec<Value> {
    let Ok(raw) = fs::read_to_string(trace) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

pub(super) fn wait_for_trace(trace: &Path, timeout: Duration, predicate: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        let events = read_trace(trace);
        if predicate(&events) {
            return events;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for trace condition; saw {} events; startup: {:?}",
            events.len(),
            fs::read_to_string(trace.with_extension("jsonl.startup"))
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[allow(unsafe_code)]
pub(super) fn wait_process_exit(pid: u32, timeout_ms: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
    };
    // SAFETY: only wait on a non-null synchronization handle we own, then close it once.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return windows_sys::Win32::Foundation::GetLastError()
                == windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
        }
        let waited = WaitForSingleObject(handle, timeout_ms);
        CloseHandle(handle);
        waited == WAIT_OBJECT_0
    }
}

#[test]
fn all_nine_operations_utf16_config_and_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let trace = root.join("trace.jsonl");
    fs::create_dir_all(root.join("src")).unwrap();
    let file = root.join("src/lib.rs");
    fs::write(&file, "😀\n  Orbit();\n").unwrap();

    let diagnostics = Arc::new(Mutex::new(Diagnostics::default()));
    let server = Server::new(make_spec(root, &trace, "normal", 1), diagnostics.clone());
    assert_eq!(server.status(), (true, "configured", None));

    let doc = Document::read(root, "src/lib.rs").unwrap();
    let cancel = AtomicBool::new(false);

    for op in OPS {
        let pos = if op == "hover" {
            json!({"line": 0, "character": 2})
        } else {
            json!({"line": 1, "character": 2})
        };
        let reply = server
            .query(&doc, op, pos, &cancel)
            .unwrap_or_else(|e| panic!("operation {op} failed: {e}"));
        let formatted = render::format(op, &reply, |uri| document::location(root, uri))
            .unwrap_or_else(|e| panic!("format {op} failed: {e}"));
        if op == "findReferences" {
            assert!(formatted.contains("Found 1 reference"));
            assert!(!formatted.contains("denied.rs"));
        } else if op == "hover" {
            assert!(formatted.contains("fresh Orbit"));
        }
    }

    assert_eq!(render::symbol(&doc.text, 2, 3).as_deref(), Some("Orbit"));
    assert_eq!(server.status(), (true, "running", None));

    let snap = diagnostics.lock().unwrap().snapshot(|_| true);
    assert!(snap.contains("Fixture issue"));
    assert!(snap.contains("W42"));

    fs::write(&file, "😀\n  Orbit(1);\n").unwrap();
    let updated = Document::read(root, "src/lib.rs").unwrap();
    server.saved(&updated, &cancel).unwrap();

    server.retire();
    assert_eq!(server.status(), (false, "stopped", None));

    let events = wait_for_trace(&trace, Duration::from_secs(5), |ev| {
        ev.iter().any(|e| e["event"]["method"] == "exit")
    });

    let init_idx = events
        .iter()
        .position(|e| e["event"]["method"] == "initialize")
        .expect("initialize event");
    assert_eq!(
        events[init_idx]["event"]["params"]["capabilities"]["general"]["positionEncodings"],
        json!(["utf-16"])
    );

    let config_idx = events
        .iter()
        .position(|e| e["event"]["id"] == "config")
        .expect("workspace/configuration response");
    assert_eq!(events[config_idx]["event"]["result"], json!([null, null]));

    let initialized_idx = events
        .iter()
        .position(|e| e["event"]["method"] == "initialized")
        .expect("initialized event");
    assert!(init_idx < config_idx && config_idx < initialized_idx);

    let methods: Vec<&str> = events.iter().filter_map(|e| e["event"]["method"].as_str()).collect();
    for expected in [
        "textDocument/didOpen",
        "textDocument/definition",
        "textDocument/references",
        "textDocument/hover",
        "textDocument/documentSymbol",
        "workspace/symbol",
        "textDocument/implementation",
        "textDocument/prepareCallHierarchy",
        "callHierarchy/incomingCalls",
        "callHierarchy/outgoingCalls",
        "textDocument/didChange",
        "textDocument/didSave",
        "textDocument/didClose",
        "shutdown",
        "exit",
    ] {
        assert!(methods.contains(&expected), "missing method {expected} in trace");
    }

    let hover = events
        .iter()
        .find(|e| e["event"]["method"] == "textDocument/hover")
        .unwrap();
    assert_eq!(hover["event"]["params"]["position"], json!({"line": 0, "character": 2}));

    let open = events
        .iter()
        .find(|e| e["event"]["method"] == "textDocument/didOpen")
        .unwrap();
    assert_eq!(open["event"]["params"]["textDocument"]["version"], json!(1));

    let change = events
        .iter()
        .find(|e| e["event"]["method"] == "textDocument/didChange")
        .unwrap();
    assert_eq!(change["event"]["params"]["textDocument"]["version"], json!(2));
}

#[test]
fn retries_content_modified_on_same_generation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let trace = root.join("trace.jsonl");
    fs::write(root.join("main.rs"), "fn Orbit() {}\n").unwrap();

    let diagnostics = Arc::new(Mutex::new(Diagnostics::default()));
    let server = Server::new(make_spec(root, &trace, "modified", 1), diagnostics);
    let doc = Document::read(root, "main.rs").unwrap();
    let cancel = AtomicBool::new(false);

    let reply = server
        .query(&doc, "hover", json!({"line": 0, "character": 3}), &cancel)
        .unwrap();
    assert_eq!(reply["contents"]["value"], json!("fresh Orbit"));

    server.retire();
    let events = read_trace(&trace);
    let hovers: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"]["method"] == "textDocument/hover")
        .collect();
    assert_eq!(hovers.len(), 2);
    let pids: HashSet<u64> = events.iter().filter_map(|e| e["pid"].as_u64()).collect();
    assert_eq!(pids.len(), 1);
}

#[test]
fn cancellation_during_blocked_io_and_descendant_exit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let trace = root.join("trace.jsonl");
    fs::write(root.join("main.rs"), "fn Orbit() {}\n").unwrap();

    let diagnostics = Arc::new(Mutex::new(Diagnostics::default()));
    let server = Arc::new(Server::new(make_spec(root, &trace, "blocked", 1), diagnostics));
    let doc = Document::read(root, "main.rs").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));

    let worker_server = server.clone();
    let worker_cancel = cancel.clone();
    let handle =
        thread::spawn(move || worker_server.query(&doc, "hover", json!({"line": 0, "character": 3}), &worker_cancel));

    let events = wait_for_trace(&trace, Duration::from_secs(15), |ev| {
        ev.iter().any(|e| e["event"]["method"] == "fixture/descendant")
    });
    let desc = events
        .iter()
        .find(|e| e["event"]["method"] == "fixture/descendant")
        .unwrap();
    let peer_pid = desc["pid"].as_u64().unwrap() as u32;
    let child_pid = desc["event"]["childPid"].as_u64().unwrap() as u32;

    cancel.store(true, Ordering::Release);
    let err = handle.join().unwrap().unwrap_err();
    assert!(
        err.to_lowercase().contains("cancel"),
        "expected cancellation error, got: {err}"
    );

    assert!(
        wait_process_exit(peer_pid, 5000),
        "peer process {peer_pid} did not exit after cancellation"
    );
    assert!(
        wait_process_exit(child_pid, 5000),
        "descendant process {child_pid} did not exit after cancellation"
    );

    // Cancellation must not exhaust the restart budget.
    assert!(server.status().0);
    server.retire();
}

#[test]
fn restart_budget_exhaustion_stops_spawning() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let trace = root.join("trace.jsonl");
    fs::write(root.join("main.rs"), "fn Orbit() {}\n").unwrap();

    let diagnostics = Arc::new(Mutex::new(Diagnostics::default()));
    let server = Server::new(make_spec(root, &trace, "crash", 1), diagnostics);
    let doc = Document::read(root, "main.rs").unwrap();
    let cancel = AtomicBool::new(false);

    assert!(server
        .query(&doc, "hover", json!({"line": 0, "character": 3}), &cancel)
        .is_err());
    assert!(server.status().0);
    assert_eq!(server.status().1, "error");

    assert!(server
        .query(&doc, "hover", json!({"line": 0, "character": 3}), &cancel)
        .is_err());
    assert!(!server.status().0);
    assert_eq!(server.status().1, "error");

    let exhausted = server
        .query(&doc, "hover", json!({"line": 0, "character": 3}), &cancel)
        .unwrap_err();
    assert!(exhausted.contains("exhausted"));

    let events = read_trace(&trace);
    let inits = events.iter().filter(|e| e["event"]["method"] == "initialize").count();
    assert_eq!(inits, 2);
}

#[test]
fn held_reply_across_update_discards_stale_and_retries_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let trace = root.join("trace.jsonl");
    let file = root.join("main.rs");
    fs::write(&file, "fn Orbit() {}\n").unwrap();

    let diagnostics = Arc::new(Mutex::new(Diagnostics::default()));
    let server = Arc::new(Server::new(make_spec(root, &trace, "hold", 1), diagnostics));
    let doc = Document::read(root, "main.rs").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));

    let worker_server = server.clone();
    let worker_cancel = cancel.clone();
    let handle =
        thread::spawn(move || worker_server.query(&doc, "hover", json!({"line": 0, "character": 3}), &worker_cancel));

    wait_for_trace(&trace, Duration::from_secs(15), |ev| {
        ev.iter().any(|e| e["event"]["method"] == "textDocument/hover")
    });

    fs::write(&file, "fn Orbit(v: i32) {}\n").unwrap();
    let updated = Document::read(root, "main.rs").unwrap();
    server.saved(&updated, &cancel).unwrap();

    let reply = handle.join().unwrap().unwrap();
    assert_eq!(reply["contents"]["value"], json!("fresh Orbit"));

    server.retire();
    let events = read_trace(&trace);
    let hover_count = events
        .iter()
        .filter(|e| e["event"]["method"] == "textDocument/hover")
        .count();
    assert_eq!(hover_count, 2);
    assert!(events.iter().any(|e| e["event"]["method"] == "textDocument/didChange"));
}

#[test]
fn held_reply_across_close_never_returns_stale_or_retries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let trace = root.join("trace.jsonl");
    fs::write(root.join("main.rs"), "fn Orbit() {}\n").unwrap();

    let diagnostics = Arc::new(Mutex::new(Diagnostics::default()));
    let server = Arc::new(Server::new(make_spec(root, &trace, "hold", 1), diagnostics));
    let doc = Document::read(root, "main.rs").unwrap();
    let cancel = Arc::new(AtomicBool::new(false));

    let worker_server = server.clone();
    let worker_cancel = cancel.clone();
    let handle =
        thread::spawn(move || worker_server.query(&doc, "hover", json!({"line": 0, "character": 3}), &worker_cancel));

    wait_for_trace(&trace, Duration::from_secs(15), |ev| {
        ev.iter().any(|e| e["event"]["method"] == "textDocument/hover")
    });

    server.retire();
    let err = handle.join().unwrap().unwrap_err();
    assert!(
        err.contains("cancelled or document closed"),
        "expected close error, got: {err}"
    );

    let events = read_trace(&trace);
    let hover_count = events
        .iter()
        .filter(|e| e["event"]["method"] == "textDocument/hover")
        .count();
    assert_eq!(hover_count, 1);
    assert!(events.iter().any(|e| e["event"]["method"] == "textDocument/didClose"));
}
