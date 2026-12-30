//! Threads whose turn ended while work of their own goes on: idle with `background` until it is over, which announces
//! `done` once. Two things tell of it: the client's own list (running.rs) and its tool shells in the process table.

use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use reframe_sessions::{client_server, filetime_ms, has_tool_shells, Status, Update, BACKGROUND_RECHECK_MS};

use super::{now_ms, Host, Session};
use crate::hooks::HookMessage;
use crate::running::{self, Listed};

/// Whether claude (process `pid`) has tool shells running (reframe_sessions::has_tool_shells): one toolhelp
/// snapshot of the system's processes and the creation time of claude's children, a few milliseconds.
fn tool_shells(pid: u32) -> bool {
    let parent = reframe_conpty::process_start(pid)
        .and_then(|s| s.parse().ok())
        .map(filetime_ms);
    let children = reframe_conpty::child_processes(pid);
    // A language server the client keeps (reframe_sessions::client_server) is not work the thread left running.
    has_tool_shells(
        children
            .iter()
            .filter(|c| {
                !(c.exe.eq_ignore_ascii_case("cmd.exe")
                    && reframe_conpty::command_line(c.pid).is_some_and(|line| client_server(&line)))
            })
            .map(|c| (c.exe.as_str(), c.start.map(filetime_ms))),
        parent,
        now_ms(),
    )
}

/// How often sessions idle with background work are looked at again: REFRAME_PTYHOST_BACKGROUND_MS (for tests),
/// else BACKGROUND_RECHECK_MS.
pub(super) fn every() -> Duration {
    let ms = std::env::var("REFRAME_PTYHOST_BACKGROUND_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(BACKGROUND_RECHECK_MS);
    Duration::from_millis(ms)
}

/// What a hook of the session changes in its status.
pub(super) fn hook(session: &mut Session, message: &HookMessage) -> Option<Update> {
    let listed = (message.event == "Stop")
        .then(|| running::listed(&message.payload))
        .flatten();
    if listed.is_some() {
        session.heard = message.heard;
    }
    let works = listed.is_some_and(|list| list.iter().any(running::goes_on));
    session.tracker.as_mut()?.hook_with(
        &message.event,
        &message.payload,
        message.at_ms as f64,
        works,
        tool_shells,
    )
}

impl Host {
    /// The session's client starts with this environment: what it had before is gone.
    pub(super) fn runs_from(&self, id: &str, env: &Map<String, Value>) {
        if let Some(running) = &self.services.running {
            running.starts(id, env);
        }
    }

    pub(super) fn runs_nothing(&self, id: &str) {
        if let Some(running) = &self.services.running {
            running.gone(id);
        }
    }

    /// A session's list of running work is another one: told, and its status follows.
    pub(super) fn work_changed(&mut self, data: &Value) {
        self.broadcast(json!({ "type": "svc-event", "service": running::SERVICE, "event": "changed", "data": data }));
        let id = data["sessionId"].as_str().unwrap_or_default();
        if let Some(index) = self.sessions.iter().position(|s| s.id == id) {
            self.look_at_background(index, crate::tasks::now_ms(), tool_shells);
        }
    }

    pub(super) fn recheck_background(&mut self, now: Instant) {
        if now.duration_since(self.background_checked) < self.background_every {
            return;
        }
        self.background_checked = now;
        for index in 0..self.sessions.len() {
            self.look_at_background(index, crate::tasks::now_ms(), tool_shells);
        }
    }

    /// Whether an idle session's own work goes on. The processes are looked at only for one that waits, or whose client
    /// lists a shell: a stopped shell that nothing told of does not keep it waiting, nor does a shell nothing told of
    /// start the wait.
    fn look_at_background(&mut self, index: usize, now_ms: i64, shells: impl FnOnce(u32) -> bool) {
        let session = &mut self.sessions[index];
        let Some(tracker) = session.tracker.as_mut().filter(|t| t.status() == Status::Idle) else {
            return;
        };
        let listed = match &self.services.running {
            Some(running) => running.listed(&session.id, session.heard, now_ms),
            None => Some(Listed::Nothing),
        };
        // Its last Stop is still being worked in: the next look knows.
        let Some(listed) = listed else {
            return;
        };
        let waits = tracker.waits();
        let on = match listed {
            Listed::Work => true,
            Listed::Nothing if !waits => false,
            // Without a process to ask, it stays as it is.
            Listed::Nothing | Listed::Shells => tracker.claude_pid().map_or(waits, shells),
        };
        if let Some(update) = tracker.recheck(on) {
            let serial = session.serial;
            self.status_changed(serial, update);
        }
    }
}

#[cfg(test)]
mod tests;
