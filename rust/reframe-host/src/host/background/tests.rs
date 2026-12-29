//! From the client's Stop hook and transcript to the thread's status, with the follower of running.rs between them.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use reframe_sessions::{Lookup, Notify, Tracker};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use super::super::{Config, Input, Lifecycle};
use super::*;
use crate::files::Files;
use crate::mirror::Mirror;
use crate::running::Running;

mod tool_calls;

struct Thread {
    host: Host,
    told: UnboundedReceiver<Input>,
    running: Running,
    folder: PathBuf,
}

impl Drop for Thread {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Thread {
    /// A thread whose client works on a prompt. No window is attached, so what is announced is held.
    fn at_work() -> Self {
        let folder = std::env::temp_dir().join(format!("reframe-background-{}", crate::files::random_hex(8)));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("s.jsonl"), "").unwrap();
        let (inputs, told) = unbounded_channel();
        let tell = inputs.clone();
        let running = Running::new(
            Arc::new(AtomicBool::new(true)),
            move |list| {
                let _ = tell.send(Input::Running(list));
            },
            |_, _| {},
        );
        let config = Config {
            version: String::new(),
            pipe: String::new(),
            token: String::new(),
            hooks_port: 0,
            hooks_token: String::new(),
            started_at: 0,
        };
        let mut host = Host::new(config, Files::new(&folder.join("ptyhost"), 1), inputs).with_running(running.clone());
        // No process has this id, so none has shells.
        let pid = u32::MAX;
        let lookup = Lookup::Direct { home: folder.clone() };
        host.sessions.push(Session {
            id: "t".into(),
            instance: 1,
            serial: 1,
            pid,
            lifecycle: Lifecycle::Exited { code: 0 },
            mirror: Mirror::new(80, 24),
            views: Vec::new(),
            meta: None,
            hook_claude_id: None,
            tracker: Some(Tracker::new(lookup, pid, 0.0, None)),
            heard: 0,
            reading: false,
        });
        let mut thread = Self {
            host,
            told,
            running,
            folder,
        };
        thread.hook("UserPromptSubmit", json!({}));
        thread
    }

    fn hook(&mut self, event: &str, mut payload: Value) {
        payload["transcript_path"] = json!(self.folder.join("s.jsonl"));
        let heard = self.running.saw("t", event, &payload);
        self.host.handle(Input::Hook(HookMessage {
            session_id: "t".into(),
            event: event.into(),
            payload,
            heard,
            at_ms: crate::tasks::now_ms(),
        }));
    }

    fn ends_turn_with(&mut self, id: &str, kind: &str) {
        let task = json!({ "id": id, "type": kind, "status": "running", "description": "x" });
        self.hook("Stop", json!({ "background_tasks": [task] }));
    }

    fn task_ends(&self, id: &str) {
        let notice = format!("<task-notification><task-id>{id}</task-id><status>killed</status></task-notification>");
        let row = json!({ "type": "queue-operation", "operation": "enqueue", "content": notice,
            "timestamp": "2099-01-01T00:00:00Z" });
        std::fs::write(self.folder.join("s.jsonl"), format!("{row}\n")).unwrap();
    }

    fn waits(&self) -> bool {
        let tracker = self.host.sessions[0].tracker.as_ref().unwrap();
        assert_eq!(tracker.status(), Status::Idle);
        tracker.waits()
    }

    /// What the window is told of the wait.
    fn background(&self) -> bool {
        // Not `waits`: that is true for one a question interrupted, too.
        self.host.sessions[0].tracker.as_ref().unwrap().in_background()
    }

    /// The client's own registry entry tells this status.
    fn registry(&mut self, status: &str) {
        let entry = json!({ "pid": u32::MAX, "sessionId": "c", "status": status });
        let entry = reframe_sessions::registry::parse_entry(&entry);
        let tracker = self.host.sessions[0].tracker.as_mut().unwrap();
        assert!(tracker.registry(entry, None).is_some());
    }

    fn announced(&mut self) -> Option<Notify> {
        self.host.sessions[0].tracker.as_mut().unwrap().held.take()
    }

    /// Whether the client's list alone keeps it waiting, once the last hook is worked in.
    fn listed(&self) -> bool {
        let heard = self.host.sessions[0].heard;
        until(|| self.running.listed("t", heard, crate::tasks::now_ms())) == Listed::Work
    }

    /// Handles what the follower tells until the wait is over.
    fn is_over(&mut self) {
        while self.waits() {
            let told = until(|| self.told.try_recv().ok());
            self.host.handle(told);
        }
    }
}

fn until<T>(mut found: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn an_agent_or_a_tool_call_alone_keeps_the_thread_waiting_until_its_list_empties() {
    for kind in ["subagent", "MCP task"] {
        let mut thread = Thread::at_work();
        thread.ends_turn_with("a1", kind);
        assert!(thread.waits(), "{kind}");
        assert!(thread.listed(), "{kind}");
        thread.host.look_at_background(0, crate::tasks::now_ms(), |_| false);
        assert!(thread.waits(), "{kind}");
        assert_eq!(thread.announced(), None, "{kind}");
        // The user stops it in the client's own interface: no hook tells of that.
        thread.task_ends("a1");
        thread.is_over();
        assert_eq!(thread.announced(), Some(Notify::Done), "{kind}");
        thread.host.look_at_background(0, crate::tasks::now_ms(), |_| false);
        assert_eq!(thread.announced(), None, "announced once");
    }
}

#[test]
fn a_shell_still_running_keeps_it_waiting_when_the_list_is_empty() {
    let mut thread = Thread::at_work();
    thread.ends_turn_with("a1", "subagent");
    thread.task_ends("a1");
    until(|| (!thread.listed()).then_some(()));
    // A server that a command left behind with "&".
    thread.host.look_at_background(0, crate::tasks::now_ms(), |_| true);
    assert!(thread.waits());
    assert_eq!(thread.announced(), None);
    thread.host.look_at_background(0, crate::tasks::now_ms(), |_| false);
    assert!(!thread.waits());
    assert_eq!(thread.announced(), Some(Notify::Done));
}

#[test]
fn a_listed_shell_without_its_process_does_not_keep_the_thread_waiting_for_ever() {
    let mut thread = Thread::at_work();
    thread.ends_turn_with("b1", "shell");
    // Too young to be found among the processes: its listing counts.
    assert!(thread.waits() && thread.listed());
    let (heard, later) = (thread.host.sessions[0].heard, crate::tasks::now_ms() + 60_000);
    assert_eq!(thread.running.listed("t", heard, later), Some(Listed::Shells));
    // A hook that is not worked in yet decides nothing.
    assert_eq!(thread.running.listed("t", heard + 1, later), None);
    thread.host.look_at_background(0, later, |_| false);
    assert!(!thread.waits());
}

#[test]
fn a_shell_or_monitor_keeps_it_waiting_after_a_question_too() {
    for kind in ["shell", "monitor"] {
        let mut thread = Thread::at_work();
        thread.ends_turn_with("b1", kind);
        assert!(thread.listed(), "{kind}");
        let later = crate::tasks::now_ms() + 60_000;
        // The client asks something and the user answers, or opens its list and closes it.
        thread.registry("waiting");
        thread.registry("idle");
        thread.host.look_at_background(0, later, |_| true);
        assert!(thread.background(), "{kind}");
        assert_eq!(thread.announced(), None, "{kind}");
        thread.host.look_at_background(0, later, |_| false);
        assert!(!thread.background(), "{kind}");
        assert_eq!(thread.announced(), Some(Notify::Done), "{kind}");
        thread.host.look_at_background(0, later, |_| false);
        assert_eq!(thread.announced(), None, "announced once");
    }
}

#[test]
fn a_listed_shell_starts_the_wait_of_a_thread_that_did_not_wait() {
    let mut thread = Thread::at_work();
    thread.ends_turn_with("b1", "shell");
    assert!(thread.listed());
    let later = crate::tasks::now_ms() + 60_000;
    thread.host.look_at_background(0, later, |_| false);
    assert!(!thread.background());
    thread.host.look_at_background(0, later, |_| true);
    assert!(thread.background());
}

#[test]
fn a_turn_that_ends_with_nothing_running_is_done_at_once() {
    let mut thread = Thread::at_work();
    thread.hook("Stop", json!({ "background_tasks": [] }));
    assert!(!thread.waits());
    assert_eq!(thread.announced(), Some(Notify::Done));
}
