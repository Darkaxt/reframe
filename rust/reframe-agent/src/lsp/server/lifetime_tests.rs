use super::super::{
    diagnostics::Diagnostics,
    document::Document,
    tests::{make_spec, read_trace, wait_for_trace, wait_process_exit},
    wire::Wire,
};
use super::Server;
use crate::{job::OwnedChild, process};
use serde_json::{json, Value};
use std::{
    fs,
    process::{Command, Stdio},
    sync::{atomic::AtomicBool, mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const LONG: Duration = Duration::from_secs(15);

struct Fixture {
    dir: tempfile::TempDir,
    server: Arc<Server>,
    diagnostics: Arc<Mutex<Diagnostics>>,
    cancel: Arc<AtomicBool>,
}

impl Fixture {
    fn new(mode: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for file in ["main.rs", "other.rs"] {
            fs::write(dir.path().join(file), "fn Orbit() {}\n").unwrap();
        }
        let diagnostics = Arc::new(Mutex::new(Diagnostics::default()));
        let spec = make_spec(dir.path(), &dir.path().join("trace.jsonl"), mode, 1);
        Self {
            server: Arc::new(Server::new(spec, diagnostics.clone())),
            dir,
            diagnostics,
            cancel: Arc::default(),
        }
    }

    fn query(&self, file: &str, op: &str) -> Result<Value, String> {
        let doc = Document::read(self.dir.path(), file)?;
        self.server
            .query(&doc, op, json!({"line": 0, "character": 3}), &self.cancel)
    }

    fn spawn(&self, file: &'static str, op: &'static str) -> JoinHandle<Result<Value, String>> {
        let (server, cancel) = (self.server.clone(), self.cancel.clone());
        let doc = Document::read(self.dir.path(), file).unwrap();
        thread::spawn(move || server.query(&doc, op, json!({"line": 0, "character": 3}), &cancel))
    }

    fn save(&self, file: &str, text: &str) -> JoinHandle<Result<(), String>> {
        fs::write(self.dir.path().join(file), text).unwrap();
        let (server, cancel) = (self.server.clone(), self.cancel.clone());
        let doc = Document::read(self.dir.path(), file).unwrap();
        thread::spawn(move || server.saved(&doc, &cancel))
    }

    fn wait(&self, method: &str, count: usize) -> Vec<Value> {
        wait_for_trace(&self.dir.path().join("trace.jsonl"), LONG, |ev| {
            named(ev, method).len() >= count
        })
    }

    fn trace(&self) -> Vec<Value> {
        read_trace(&self.dir.path().join("trace.jsonl"))
    }

    fn snapshot(&self) -> String {
        self.diagnostics.lock().unwrap().snapshot(|_| true)
    }
}

fn named<'a>(events: &'a [Value], method: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["event"]["method"] == method).collect()
}

fn pids(events: &[Value]) -> (u32, u32) {
    let event = named(events, "fixture/descendant")[0];
    (
        event["pid"].as_u64().unwrap() as u32,
        event["event"]["childPid"].as_u64().unwrap() as u32,
    )
}

fn until(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + LONG;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn retire_kills_a_peer_that_ignores_close_while_a_request_holds_the_wire() {
    let fixture = Fixture::new("stubborn");
    let request = fixture.spawn("main.rs", "hover");
    let (peer, child) = pids(&fixture.wait("fixture/descendant", 1));

    let start = Instant::now();
    fixture.server.retire();
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert_eq!(fixture.server.status(), (false, "stopped", None));
    // Already gone when retire returns, not at the request's own deadline.
    assert!(wait_process_exit(peer, 1000));
    assert!(wait_process_exit(child, 1000));
    assert!(request.join().unwrap().unwrap_err().contains("document closed"));
    assert_eq!(named(&fixture.trace(), "textDocument/didClose").len(), 1);
}

#[test]
fn idle_root_exit_is_reported_and_settles_a_descendant_holding_the_pipes() {
    let fixture = Fixture::new("orphan");
    let (tx, notices) = mpsc::channel();
    let tx = Mutex::new(tx);
    fixture.server.set_notice(Arc::new(move |text| {
        let _ = tx.lock().unwrap().send(text);
    }));
    assert_eq!(fixture.query("main.rs", "hover").unwrap()["contents"], "last words");
    assert!(fixture.snapshot().contains("Fixture issue"));
    let (peer, child) = pids(&fixture.trace());

    // No status call, query or prompt in between.
    let notice = notices.recv_timeout(LONG).unwrap();
    assert_eq!(notice, "plugin:fixture:unit: Language server exited unexpectedly");
    assert!(wait_process_exit(peer, 1000));
    assert!(wait_process_exit(child, 1000));
    assert!(!fixture.snapshot().contains("Fixture issue"));
    let (available, label, error) = fixture.server.status();
    assert!(available && label == "error" && error.is_some());
    fixture.server.retire();
    assert!(notices.try_recv().is_err());
}

#[test]
fn a_pending_process_creation_obeys_its_deadline_and_cancellation() {
    let root = tempfile::tempdir().unwrap();
    for cancelled in [false, true] {
        let (entered, inside) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let (made, late) = mpsc::channel();
        let exe = process::resolve(root.path(), "ping.exe").unwrap();
        let create = move || {
            entered.send(()).unwrap();
            held.recv().unwrap();
            let mut cmd = Command::new(exe);
            cmd.args(["-n", "60", "127.0.0.1"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let child = OwnedChild::spawn(&mut cmd)?;
            made.send(child.0.id()).unwrap();
            Ok(child)
        };
        let budget = if cancelled { LONG } else { Duration::from_millis(500) };
        let start = Instant::now();
        let error = Wire::launch(create, |_| {}, || {}, start + budget, &|| {
            cancelled && start.elapsed() > Duration::from_millis(500)
        })
        .err()
        .unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(
            error.contains(if cancelled { "cancelled" } else { "startup timed out" }),
            "{error}"
        );
        inside.recv().unwrap();
        release.send(()).unwrap();
        assert!(wait_process_exit(late.recv_timeout(LONG).unwrap(), 5000));
    }
}

#[test]
fn status_and_retirement_do_not_wait_for_initialization() {
    // This peer never answers `initialize`.
    let fixture = Fixture::new("mute");
    let request = fixture.spawn("main.rs", "hover");
    fixture.wait("initialize", 1);
    assert_eq!(fixture.server.status(), (true, "starting", None));
    let peer = fixture.trace()[0]["pid"].as_u64().unwrap() as u32;
    fixture.server.retire();
    assert_eq!(fixture.server.status(), (false, "stopped", None));
    assert!(request.join().unwrap().is_err());
    assert!(wait_process_exit(peer, 5000));
}

#[test]
fn a_queued_close_fences_its_file_behind_a_held_change_and_spares_the_other() {
    let fixture = Fixture::new("stall");
    let main = fixture.spawn("main.rs", "hover");
    fixture.wait("textDocument/hover", 1);
    let other = fixture.spawn("other.rs", "hover");
    fixture.wait("textDocument/hover", 2);

    // Larger than the pipe, and the peer is not reading.
    let change = fixture.save("main.rs", &format!("fn Orbit() {{}}\n// {}\n", "x".repeat(300_000)));
    until("the change to start", || fixture.server.queued("main.rs") == 1);
    let (server, cancel) = (fixture.server.clone(), fixture.cancel.clone());
    let close = thread::spawn(move || server.close("main.rs", &cancel));
    until("the close to queue", || fixture.server.queued("main.rs") == 2);

    // The intent alone ends the request; neither write has finished.
    assert!(main.join().unwrap().unwrap_err().contains("document closed"));
    assert_eq!(fixture.server.queued("main.rs"), 2);
    assert!(!change.is_finished() && !close.is_finished() && !other.is_finished());

    fs::write(fixture.dir.path().join("trace.jsonl.release"), "").unwrap();
    change.join().unwrap().unwrap();
    close.join().unwrap().unwrap();
    assert_eq!(other.join().unwrap().unwrap()["contents"], "other file");
    assert_eq!(
        fixture.query("main.rs", "hover").unwrap()["contents"]["value"],
        "fresh Orbit"
    );

    let events = fixture.trace();
    let writes: Vec<_> = events
        .iter()
        .filter(|e| {
            let uri = e["event"]["params"]["textDocument"]["uri"].as_str();
            uri.is_some_and(|u| u.ends_with("/main.rs"))
        })
        .filter_map(|e| {
            let method = e["event"]["method"].as_str()?.strip_prefix("textDocument/did")?;
            Some((method, e["event"]["params"]["textDocument"]["version"].as_u64()))
        })
        .collect();
    assert_eq!(
        writes,
        [
            ("Open", Some(1)),
            ("Change", Some(2)),
            ("Save", None),
            ("Close", None),
            ("Open", Some(1)),
        ]
    );
    assert_eq!(named(&events, "initialize").len(), 1);
    fixture.server.retire();
}

#[test]
fn a_held_hierarchy_reprepares_after_a_change_and_never_after_a_close() {
    for close in [false, true] {
        let fixture = Fixture::new("holdcalls");
        let request = fixture.spawn("main.rs", "incomingCalls");
        fixture.wait("callHierarchy/incomingCalls", 1);
        if close {
            fixture.server.close("main.rs", &fixture.cancel).unwrap();
            assert!(request.join().unwrap().unwrap_err().contains("document closed"));
        } else {
            fixture
                .save("main.rs", "fn Orbit(v: i32) {}\n")
                .join()
                .unwrap()
                .unwrap();
            assert_eq!(request.join().unwrap().unwrap()[0]["from"]["name"], "Orbit");
        }
        fixture.server.retire();
        let events = fixture.trace();
        let expected = if close { 1 } else { 2 };
        assert_eq!(named(&events, "textDocument/prepareCallHierarchy").len(), expected);
        assert_eq!(named(&events, "callHierarchy/incomingCalls").len(), expected);
        assert_eq!(named(&events, "textDocument/didOpen").len(), 1);
    }
}

#[test]
fn a_missing_item_is_null_and_no_calls_is_an_empty_list() {
    for (mode, expected) in [("noitem", Value::Null), ("nocalls", json!([]))] {
        let fixture = Fixture::new(mode);
        for op in ["incomingCalls", "outgoingCalls"] {
            assert_eq!(fixture.query("main.rs", op).unwrap(), expected, "{mode} {op}");
        }
        fixture.server.retire();
    }
}

#[test]
fn a_committed_edit_drops_and_fences_diagnostics_until_it_is_synchronized() {
    let fixture = Fixture::new("late");
    fixture.query("main.rs", "hover").unwrap();
    assert!(fixture.snapshot().contains("Old issue"));

    fs::write(fixture.dir.path().join("main.rs"), "fn Orbit(v: i32) {}\n").unwrap();
    fixture.server.invalidate(".\\MAIN.rs");
    assert!(!fixture.snapshot().contains("Old issue"));
    // Published for main.rs before this reply, without a version, from the revision before the edit.
    fixture.query("other.rs", "hover").unwrap();
    assert!(!fixture.snapshot().contains("Old issue"));
    assert!(named(&fixture.trace(), "textDocument/didChange").is_empty());

    let doc = Document::read(fixture.dir.path(), "main.rs").unwrap();
    fixture.server.saved(&doc, &fixture.cancel).unwrap();
    until("new diagnostics", || fixture.snapshot().contains("New issue"));
    fixture.server.retire();
    assert!(!fixture.snapshot().contains("New issue"));
}
