//! What each thread keeps running beside its conversation: commands in the background, monitors, agents, tool calls
//! (docs/chat-threads-spec.md, part B).
//!
//! The client tells it twice. Its transcript has every start and end, also of a compaction what ran then; the hook at the end
//! of a turn has the whole list, which decides where the two differ. A hook or status line is the sign to look at the
//! transcript, and only what was added is read. One thread of the host does it, so no hook waits.

mod agy;
mod claude;
mod follow;
mod tasks;

#[cfg(test)]
pub(crate) mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use self::follow::{Follower, Saw, Tell};

pub(crate) const SERVICE: &str = "running";

/// The last list told of each thread its client told anything of.
type Lists = Arc<Mutex<BTreeMap<String, Value>>>;

#[derive(Clone)]
pub(crate) struct Running {
    tells: Sender<Tell>,
    lists: Lists,
}

impl Running {
    /// `told` gets each thread's list when it is another one. While no window is attached, what runs is not looked at.
    pub(crate) fn new(attached: Arc<AtomicBool>, told: impl Fn(Value) + Send + 'static) -> Self {
        let (tells, received) = channel();
        let lists = Lists::default();
        let follower = Follower::new(attached, Arc::clone(&lists), Box::new(told), crate::tasks::now_ms());
        // Ends when the host does.
        std::thread::spawn(move || follower.follow(&received));
        Self { tells, lists }
    }

    /// Hands over what a hook or status line tells.
    pub(crate) fn saw(&self, thread: &str, event: &str, payload: &Value) {
        let agy = payload["reframe_agy"] == true;
        let began =
            event == "SessionStart" && (agy || matches!(payload["source"].as_str(), Some("startup" | "resume")));
        let file = payload["transcript_path"].as_str().filter(|path| !path.is_empty());
        self.tell(Tell::Saw(Saw {
            thread: thread.to_owned(),
            at_ms: crate::tasks::now_ms(),
            agy,
            began,
            file: file.map(PathBuf::from),
            listed: (event == "Stop").then(|| listed(payload)).flatten(),
        }));
    }

    /// The thread's process is gone, and all it ran with it.
    pub(crate) fn gone(&self, thread: &str) {
        self.tell(Tell::Gone(thread.to_owned(), crate::tasks::now_ms()));
    }

    fn tell(&self, tell: Tell) {
        let _ = self.tells.send(tell);
    }

    /// `running.list`: a thread that is missing told nothing yet.
    pub(crate) fn list(&self) -> Value {
        let lists = self.lists.lock().unwrap_or_else(|e| e.into_inner());
        let sessions: Vec<Value> = lists.iter().map(|(id, work)| of(id, work)).collect();
        json!({ "sessions": sessions })
    }
}

/// A thread's list as the service gives it.
fn of(thread: &str, work: &Value) -> Value {
    json!({ "sessionId": thread, "work": work })
}

/// The background tasks that go on at the end of a turn, as the client lists them; None when it does not say. agy tells
/// only whether there are any.
pub(crate) fn listed(stop: &Value) -> Option<Vec<Value>> {
    if stop["reframe_agy"] == true {
        return (stop["background"] != true).then(Vec::new);
    }
    stop["background_tasks"].as_array().cloned()
}

/// The background task a shell tool's answer names: a command's, or a monitor's.
pub(crate) fn task_of(answer: &Value) -> Option<&str> {
    ["backgroundTaskId", "taskId", "task_id"]
        .iter()
        .find_map(|key| answer[*key].as_str())
}
