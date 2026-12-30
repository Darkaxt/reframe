//! Who did the work (docs/manager-work-spec.md): a record of the commits threads make, a note to a manager that commits code
//! itself, and what the audit brief, `thread_facts` and the window tell of it.
//!
//! A thread is known to have committed, not to have typed the lines. The hooks only hand over what they saw; one thread of
//! the host reads the logs and asks git (track.rs).

mod log;
mod measure;
mod note;
mod notes;
mod patch;
mod places;
mod record;
mod share;
mod shell;
mod source;
mod track;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;

use serde_json::{json, Value};

use self::notes::Notes;
pub(crate) use self::share::{brief, line, share};
use self::track::{Event, Started, Tracker, What};
use crate::running::{self, Running};

/// Claude Code's hooks for the end of a call of a shell tool (spawn_plan's SHELL_MATCHER).
pub(crate) const POST_EVENTS: [&str; 2] = ["PostToolUse", "PostToolUseFailure"];

pub(crate) struct Commits {
    events: Sender<Event>,
    notes: Arc<Notes>,
    running: Running,
}

impl Commits {
    pub(crate) fn new(profile: PathBuf, running: Running) -> Self {
        let (events, received) = channel();
        let notes = Arc::new(Notes::new(profile.clone()));
        let tracker = Tracker::new(profile, Arc::clone(&notes));
        // Ends when the hooks do.
        std::thread::spawn(move || tracker.follow(&received));
        Self { events, notes, running }
    }

    /// Hands over what a hook tells of the thread's commands, also to what follows those that go on (running.rs), whose
    /// number for it is given back. A call that is refused never ran: not for it.
    pub(crate) fn saw(&self, id: &str, event: &str, payload: &Value) -> u64 {
        let heard = self.running.saw(id, event, payload);
        let Some(what) = what(event, payload) else {
            return heard;
        };
        if matches!(what, What::Began) {
            // Before its first prompt, which can carry them.
            self.notes.starts(id);
        }
        self.tell(id, what);
        heard
    }

    fn tell(&self, id: &str, what: What) {
        let _ = self.events.send(Event {
            thread: id.to_owned(),
            at_ms: crate::tasks::now_ms(),
            what,
        });
    }

    pub(crate) fn has_note(&self, id: &str) -> bool {
        self.notes.wait(id)
    }

    /// The hook's answer with the thread's note, if one waits and this hook can carry it.
    pub(crate) fn give(&self, id: &str, event: &str, payload: &Value, answer: Option<Value>) -> Option<Value> {
        if !carries(event, payload, answer.as_ref()) {
            return answer;
        }
        let Some(notes) = self.notes.take(id) else {
            return answer;
        };
        let note = notes.join("\n");
        let mut given = answer.clone().unwrap_or_else(|| json!({}));
        let output = &mut given["hookSpecificOutput"];
        output["hookEventName"] = json!(event);
        let before = output["additionalContext"].as_str().unwrap_or_default().to_owned();
        if payload["reframe_agy"] == true && event != "Stop" {
            let mut contexts = match output["additionalContexts"].take() {
                Value::Array(notes) => notes,
                _ if before.is_empty() => Vec::new(),
                _ => vec![json!(before)],
            };
            contexts.push(json!(note));
            output["additionalContexts"] = Value::Array(contexts);
            self.tell(id, What::Given(notes));
            return Some(given);
        }
        let text = if before.is_empty() {
            note
        } else {
            format!("{before}\n{note}")
        };
        // The next hook has room.
        if text.chars().count() > crate::thread_facts::HOOK_TEXT_LIMIT && !before.is_empty() {
            self.notes.put_back(id, notes);
            return answer;
        }
        output["additionalContext"] = json!(text);
        self.tell(id, What::Given(notes));
        Some(given)
    }
}

/// Whether the answer to this hook reaches the thread's model: not an inner agent's, nor one that refuses.
fn carries(event: &str, payload: &Value, answer: Option<&Value>) -> bool {
    let refuses = answer.is_some_and(|a| {
        a["decision"].is_string()
            || matches!(
                a["hookSpecificOutput"]["permissionDecision"].as_str(),
                Some("deny" | "ask")
            )
    });
    if refuses || payload["agent_id"].is_string() {
        return false;
    }
    match event {
        "Stop" => ended_itself(payload),
        "UserPromptSubmit" => true,
        // agy takes no text with a call.
        "PreToolUse" => payload["reframe_agy"] != true,
        _ => POST_EVENTS.contains(&event),
    }
}

/// Whether the turn came to its own end, so that the thread may be asked to go on: not one that goes on already, that has
/// background work, or that was cancelled, failed or cut off (agy tells why).
pub(crate) fn ended_itself(stop: &Value) -> bool {
    let cut_off = stop["termination"].as_str().is_some_and(|why| {
        let why = why.to_ascii_lowercase();
        ["cancel", "error", "max_"].iter().any(|part| why.contains(part))
    });
    stop["stop_hook_active"] != true && stop["background"] != true && stop["error"].is_null() && !cut_off
}

fn what(event: &str, payload: &Value) -> Option<What> {
    let agy = payload["reframe_agy"] == true;
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let shell = matches!(payload["tool_name"].as_str(), Some("Bash" | "PowerShell" | "Monitor"));
    match event {
        "PreToolUse" if shell => {
            let input = &payload["tool_input"];
            Some(What::Started(Started {
                call: text(&payload["tool_use_id"]),
                inner: payload["agent_id"].is_string(),
                command: text(&input["command"])?,
                cwd: text(&payload["cwd"]).unwrap_or_default(),
                background: input["run_in_background"] == true || payload["tool_name"] == "Monitor",
                // Without a number: it may go on at once.
                wait_ms: agy.then(|| payload["wait_ms"].as_i64().unwrap_or(0)),
            }))
        }
        _ if POST_EVENTS.contains(&event) && shell => Some(What::Ended {
            call: text(&payload["tool_use_id"])?,
            task: running::task_of(&payload["tool_response"]).map(str::to_owned),
        }),
        "UserPromptSubmit" if agy => Some(What::ModelCall),
        "Stop" => Some(What::Stopped {
            tasks: running::listed(payload).map(|tasks| tasks.iter().filter_map(|task| text(&task["id"])).collect()),
            idle: agy && payload["background"] != true,
        }),
        "SessionStart" if agy || matches!(payload["source"].as_str(), Some("startup" | "resume")) => Some(What::Began),
        _ => None,
    }
}
