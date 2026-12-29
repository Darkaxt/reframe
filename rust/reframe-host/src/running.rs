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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use self::follow::{Follower, Saw, Tell, Tellers};
use crate::refusal::{self, Refusal};

pub(crate) const SERVICE: &str = "running";

/// A shell's process is not there from its first moment (`TOOL_SHELL_MIN_AGE_MS`): so long its listing alone counts.
const YOUNG_MS: i64 = 10_000;

/// The last list told of a thread.
struct Told {
    work: Value,
    /// The last of its hooks that is worked in.
    heard: u64,
}

/// Of each thread its client told anything of.
type Lists = Arc<Mutex<BTreeMap<String, Told>>>;

/// What the client's list says of a thread whose turn is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Listed {
    Nothing,
    /// Only shells and monitors, long enough that their processes tell whether they go on.
    Shells,
    /// Something that goes on.
    Work,
}

#[derive(Clone)]
pub(crate) struct Running {
    tells: Sender<Tell>,
    lists: Lists,
    heard: Arc<AtomicU64>,
}

impl Running {
    /// `told` gets each thread's list when it is another one, `refused` a provider's refusal of a thread for its limit. While no window is attached, what runs is looked at less.
    pub(crate) fn new(
        attached: Arc<AtomicBool>,
        told: impl Fn(Value) + Send + 'static,
        refused: impl Fn(&str, Refusal) + Send + 'static,
    ) -> Self {
        let (tells, received) = channel();
        let lists = Lists::default();
        let tellers = Tellers {
            told: Box::new(told),
            refused: Box::new(refused),
        };
        let follower = Follower::new(attached, Arc::clone(&lists), tellers, crate::tasks::now_ms());
        // Ends when the host does.
        std::thread::spawn(move || follower.follow(&received));
        Self {
            tells,
            lists,
            heard: Arc::default(),
        }
    }

    /// The thread's client is started with this environment.
    pub(crate) fn starts(&self, thread: &str, env: &Map<String, Value>) {
        if let Some(temp) = temp_of(env) {
            self.tell(Tell::Starts(thread.to_owned(), temp));
        }
    }

    /// Hands over what a hook or status line tells, and gives its number.
    pub(crate) fn saw(&self, thread: &str, event: &str, payload: &Value) -> u64 {
        let heard = self.heard.fetch_add(1, Ordering::SeqCst) + 1;
        let agy = payload["reframe_agy"] == true;
        let began =
            event == "SessionStart" && (agy || matches!(payload["source"].as_str(), Some("startup" | "resume")));
        let file = payload["transcript_path"].as_str().filter(|path| !path.is_empty());
        // Asked for here, before the client goes on: the follower may come to it only after the client's next lines.
        let length = |path| std::fs::metadata(path).map_or(0, |m| m.len());
        let began = began.then(|| file.map_or(u64::MAX, length));
        let at_ms = crate::tasks::now_ms();
        self.tell(Tell::Saw(Saw {
            thread: thread.to_owned(),
            heard,
            at_ms,
            refused: (agy && event == "Stop")
                .then(|| refusal::by_agy(payload, at_ms))
                .flatten(),
            agy,
            began,
            file: file.map(PathBuf::from),
            listed: (event == "Stop").then(|| listed(payload)).flatten(),
        }));
        heard
    }

    /// The thread's process is gone, and all it ran with it.
    pub(crate) fn gone(&self, thread: &str) {
        self.tell(Tell::Gone(thread.to_owned(), crate::tasks::now_ms()));
    }

    fn tell(&self, tell: Tell) {
        let _ = self.tells.send(tell);
    }

    /// What the thread's client lists; None while the hook `heard` is not worked in yet. A shell or monitor goes on by its
    /// process (host/background.rs), which its missed end cannot leave behind.
    pub(crate) fn listed(&self, thread: &str, heard: u64, now_ms: i64) -> Option<Listed> {
        let lists = self.lists.lock().unwrap_or_else(|e| e.into_inner());
        let Some(told) = lists.get(thread) else {
            return (heard == 0).then_some(Listed::Nothing);
        };
        let lasts = |work: &Value| {
            !matches!(work["kind"].as_str(), Some("shell" | "monitor"))
                || work["since"].as_i64().is_some_and(|since| since + YOUNG_MS > now_ms)
        };
        (told.heard >= heard).then(|| match told.work.as_array().map(Vec::as_slice) {
            None | Some([]) => Listed::Nothing,
            Some(work) if work.iter().any(lasts) => Listed::Work,
            Some(_) => Listed::Shells,
        })
    }

    /// `running.list`: a thread that is missing told nothing yet.
    pub(crate) fn list(&self) -> Value {
        let lists = self.lists.lock().unwrap_or_else(|e| e.into_inner());
        let sessions: Vec<Value> = lists.iter().map(|(id, told)| of(id, &told.work)).collect();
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

/// Whether an entry of that list is one that still runs.
pub(crate) fn goes_on(entry: &Value) -> bool {
    entry["id"].is_string() && !tasks::is_over(entry["status"].as_str().unwrap_or("running"))
}

/// The temporary folder of a client with this environment: its own setting, else the system's.
fn temp_of(env: &Map<String, Value>) -> Option<PathBuf> {
    ["CLAUDE_CODE_TMPDIR", "TEMP", "TMP"].iter().find_map(|name| {
        let (_, value) = env.iter().find(|(key, _)| key.eq_ignore_ascii_case(name))?;
        value.as_str().filter(|path| !path.is_empty()).map(PathBuf::from)
    })
}

/// The background task a shell tool's answer names: a command's, or a monitor's.
pub(crate) fn task_of(answer: &Value) -> Option<&str> {
    ["backgroundTaskId", "taskId", "task_id"]
        .iter()
        .find_map(|key| answer[*key].as_str())
}
