//! Who did the work (docs/manager-work-spec.md): a record of the commits threads make.
//!
//! A thread is known to have committed, not to have typed the lines. The hooks only hand over what they saw; one thread of
//! the host reads the logs and asks git (track.rs).

mod log;
mod measure;
mod patch;
mod places;
mod record;
mod track;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};

use serde_json::Value;

use self::track::{Event, Started, Tracker, What};

/// Claude Code's hooks for the end of a call of a shell tool (spawn_plan's SHELL_MATCHER).
pub(crate) const POST_EVENTS: [&str; 2] = ["PostToolUse", "PostToolUseFailure"];
/// The keys the client may name a background task by in a tool's answer.
const TASK_KEYS: [&str; 3] = ["backgroundTaskId", "taskId", "task_id"];

pub(crate) struct Commits {
    events: Sender<Event>,
}

impl Commits {
    pub(crate) fn new(profile: PathBuf) -> Self {
        let (events, received) = channel();
        let tracker = Tracker::new(profile);
        // Ends when the hooks do.
        std::thread::spawn(move || tracker.follow(&received));
        Self { events }
    }

    /// Hands over what a hook tells of the thread's commands. A call that is refused never ran: not for it.
    pub(crate) fn saw(&self, id: &str, event: &str, payload: &Value) {
        let Some(what) = what(event, payload) else {
            return;
        };
        let _ = self.events.send(Event {
            thread: id.to_owned(),
            at_ms: crate::tasks::now_ms(),
            what,
        });
    }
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
            task: TASK_KEYS.iter().find_map(|key| text(&payload["tool_response"][key])),
        }),
        "UserPromptSubmit" if agy => Some(What::ModelCall),
        "Stop" => Some(What::Stopped {
            tasks: payload["background_tasks"]
                .is_array()
                .then(|| payload["background_tasks"].to_string()),
            idle: agy && payload["background"] != true,
        }),
        "SessionStart" if agy || matches!(payload["source"].as_str(), Some("startup" | "resume")) => Some(What::Began),
        _ => None,
    }
}
