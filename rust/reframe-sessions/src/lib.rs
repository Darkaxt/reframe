//! The session status engine of the PTY host's `sessions` service (docs/ptyhost-protocol.md, "Services"), as
//! reframe's `SessionManager` (src/main/sessions.ts) runs it in-process: a session's status from Claude Code's hooks
//! (prompt submitted, response finished, needs input) and its session registry entry (src/main/claude/registry.ts),
//! and what to announce (a notification *intent*, never text). What depends on reframe (whether a session was ended
//! by it, how an early exit counts, whether a notification is shown) stays there.
#![forbid(unsafe_code)]

pub mod registry;
pub mod turn_error;

use std::path::PathBuf;

use registry::{find_entry, looks_like_claude, read_entry, Entry};
use serde_json::{json, Value};
use turn_error::TurnError;

/// What a session is doing, as `SessionStatus` names it (the host's part of it: `error` is reframe's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Starting,
    Idle,
    Busy,
    Waiting,
    Ended,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Starting => "starting",
            Status::Idle => "idle",
            Status::Busy => "busy",
            Status::Waiting => "waiting",
            Status::Ended => "ended",
        }
    }

    fn from_registry(status: &str) -> Option<Self> {
        match status {
            // Claude Code's own word for idle with a shell of the thread still running.
            "idle" | SHELL => Some(Status::Idle),
            "busy" => Some(Status::Busy),
            "waiting" => Some(Status::Waiting),
            _ => None,
        }
    }
}

const SHELL: &str = "shell";

/// What reframe may announce (`NotifyKind`): Claude is done, or needs the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notify {
    Done,
    Waiting,
}

impl Notify {
    pub fn as_str(self) -> &'static str {
        match self {
            Notify::Done => "done",
            Notify::Waiting => "waiting",
        }
    }
}

/// The executables of the shells Claude Code runs its tools in (Bash and PowerShell tools, and what they start).
pub const TOOL_SHELLS: &[&str] = &["bash.exe", "sh.exe", "pwsh.exe", "powershell.exe", "cmd.exe"];
/// A shell younger than this is not counted: status line and hook commands come and go within it.
pub const TOOL_SHELL_MIN_AGE_MS: f64 = 5_000.0;
/// How often a session idle with background work is looked at again (only those sessions).
pub const BACKGROUND_RECHECK_MS: u64 = 20_000;

/// A FILETIME (100 ns since 1601) as ms since 1970.
pub fn filetime_ms(filetime: u64) -> f64 {
    filetime as f64 / 10_000.0 - 11_644_473_600_000.0
}

/// Whether a claude has tool shells running: direct children (`exe`, started at ms since 1970) named as in
/// `TOOL_SHELLS` (any case), at least `TOOL_SHELL_MIN_AGE_MS` old, and not older than claude (`parent_start`: a
/// child of an earlier process under the same id). A child whose start is unknown is not counted.
pub fn has_tool_shells<'a>(
    children: impl IntoIterator<Item = (&'a str, Option<f64>)>,
    parent_start: Option<f64>,
    now_ms: f64,
) -> bool {
    children.into_iter().any(|(exe, start)| {
        TOOL_SHELLS.iter().any(|shell| exe.eq_ignore_ascii_case(shell))
            && start.is_some_and(|start| {
                now_ms - start >= TOOL_SHELL_MIN_AGE_MS && parent_start.is_none_or(|parent| start >= parent)
            })
    })
}

/// A tool shell the client itself keeps for the session, not work the thread left running: a stdio server such as
/// the language server Claude Code's LSP plugin starts (`cmd.exe /c pyright-langserver.cmd "--stdio"`). Must match
/// BackgroundWork.ClientServer in the shell.
pub fn client_server(command_line: &str) -> bool {
    command_line
        .trim_end()
        .trim_end_matches(['"', '^', ' '])
        .to_ascii_lowercase()
        .ends_with("--stdio")
}

/// Where a session's registry entry is, from what reframe put with it (its spawn's `meta`).
#[derive(Clone, Debug, PartialEq)]
pub enum Lookup {
    /// Claude's own process: `<claudeHome>/sessions/<pid>.json`.
    Direct { home: PathBuf },
    /// Run through cmd.exe: claude's entry, found by its session id once, then by its process id.
    Launched { home: PathBuf, claude_session_id: String },
    /// In WSL (no hooks): the entry of the Linux process, found by the session id over the distribution's share.
    Wsl {
        home: PathBuf,
        share: PathBuf,
        distro: String,
        claude_session_id: String,
    },
    /// Antigravity CLI (agy, a Gemini thread): no registry; its hooks (relayed by reframe-host --agy-hook) tell its
    /// status and its conversation id (the one it was started with until agy names its own).
    Agy { conversation_id: String },
}

impl Lookup {
    /// Claude Code's session id the spawn gave (through cmd.exe and in WSL); a direct start's comes from its entry.
    pub fn claude_session_id(&self) -> Option<&str> {
        match self {
            Lookup::Direct { .. } => None,
            Lookup::Launched { claude_session_id, .. } | Lookup::Wsl { claude_session_id, .. } => {
                Some(claude_session_id)
            }
            Lookup::Agy { conversation_id } => Some(conversation_id),
        }
    }

    /// `meta.wsl` with its `share`, or `meta.claudeHome` (with `meta.launched` through cmd.exe); else the session is
    /// not followed here (reframe before 0.10.1-claudegpt.22 started it, and follows it itself).
    pub fn from_meta(meta: Option<&Value>) -> Option<Self> {
        let meta = meta?;
        let text = |v: Option<&Value>| v.and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        if let Some(agy) = meta.get("agy") {
            return Some(Lookup::Agy {
                conversation_id: text(agy.get("conversationId"))?,
            });
        }
        if let Some(wsl) = meta.get("wsl") {
            return Some(Lookup::Wsl {
                home: text(wsl.get("home"))?.into(),
                share: text(wsl.get("share"))?.into(),
                distro: text(wsl.get("distro"))?,
                claude_session_id: text(wsl.get("claudeSessionId"))?,
            });
        }
        let home: PathBuf = text(meta.get("claudeHome"))?.into();
        Some(
            match text(meta.get("launched").and_then(|l| l.get("claudeSessionId"))) {
                Some(claude_session_id) => Lookup::Launched {
                    home,
                    claude_session_id,
                },
                None => Lookup::Direct { home },
            },
        )
    }
}

/// One read of a session's registry entry, made off the host's task (a WSL share can take seconds).
#[derive(Clone, Debug)]
pub struct Read {
    lookup: Lookup,
    pid: u32,
    found: Option<u32>,
}

impl Read {
    /// Whether the read looks at anything (agy has no registry: its read finds nothing, at once).
    pub fn reads_files(&self) -> bool {
        !matches!(self.lookup, Lookup::Agy { .. })
    }

    /// Whether the read goes over a WSL distribution's share (which can stall while the distribution starts).
    pub fn is_wsl(&self) -> bool {
        matches!(self.lookup, Lookup::Wsl { .. })
    }

    /// The entry (None: none yet), and the process id it was found under (for the next read).
    pub fn run(
        &self,
        alive: impl Fn(u32) -> bool,
        start_of: impl Fn(u32) -> Option<String>,
    ) -> (Option<Entry>, Option<u32>) {
        match &self.lookup {
            Lookup::Direct { home } => (read_entry(home, self.pid), None),
            Lookup::Launched {
                home,
                claude_session_id,
            } => {
                if let Some(known) = self.found.and_then(|pid| read_entry(home, pid)) {
                    return (Some(known), self.found);
                }
                let found = find_entry(home, claude_session_id, |e| registry::is_running(e, &alive, &start_of));
                let pid = found.as_ref().and_then(Entry::pid);
                (found, pid)
            }
            Lookup::Wsl {
                home,
                share,
                distro,
                claude_session_id,
            } => {
                if let Some(known) = self.found.and_then(|pid| read_entry(home, pid)) {
                    return (Some(known), self.found);
                }
                let is_claude = |e: &Entry| {
                    e.pid().is_some_and(|pid| {
                        let file = share.join(distro).join("proc").join(pid.to_string()).join("cmdline");
                        looks_like_claude(&String::from_utf8_lossy(&std::fs::read(file).unwrap_or_default()))
                    })
                };
                let found = find_entry(home, claude_session_id, is_claude);
                let pid = found.as_ref().and_then(Entry::pid);
                (found, pid)
            }
            Lookup::Agy { .. } => (None, None),
        }
    }
}

/// A change to tell reframe: the status, the registry entry (as last read) and, at times, what to announce.
#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub status: Status,
    pub registry: Option<Entry>,
    pub notify: Option<Notify>,
    /// Claude Code's session id as last known: the registry entry's, a hook's, or the spawn's.
    pub claude_session_id: Option<String>,
    /// Idle, with work of its own still running (tool shells, agents, tool calls): `done` waits until it is over.
    pub background: bool,
    /// Its last turn ended in this error, and no other began since.
    pub error: Option<TurnError>,
}

/// The hook of a turn that ended in an API error. Claude Code sends it beside going on with a queued message, whose
/// start its registry entry can tell some 20 ms earlier: so much earlier an entry still counts.
pub const STOP_FAILURE: &str = "StopFailure";
const FAILURE_LAG_MS: f64 = 1_000.0;

/// The status of one session (one start of it), as SessionManager keeps it in its Runtime.
#[derive(Debug)]
pub struct Tracker {
    lookup: Lookup,
    pid: u32,
    /// The claude's own process id once its entry was found (through cmd.exe: claude's; in WSL: the Linux one).
    found: Option<u32>,
    status: Status,
    /// The registry's status as last followed, and since when it was.
    registry_status: (Option<String>, Option<f64>),
    /// When the last hook came that told the status (ms since 1970).
    heard_at: f64,
    error: Option<TurnError>,
    last: Option<Entry>,
    /// When the process was started (ms since 1970), and its start as the system tells it.
    started_at: f64,
    proc_start: Option<String>,
    /// An announcement made while no reframe was attached: the next one gets it with the statuses.
    pub held: Option<Notify>,
    claude_session_id: Option<String>,
    /// Idle while its own work goes on (see `Update::background`).
    background: bool,
    /// It was so when a question or the client's own list opened: once that is closed, its work is looked at again.
    left_waiting: bool,
    /// The host's status revision of its last change (the host keeps the counter, one for every session).
    pub revision: u64,
}

impl Tracker {
    pub fn new(lookup: Lookup, pid: u32, started_at: f64, proc_start: Option<String>) -> Self {
        Self {
            pid,
            found: None,
            status: Status::Starting,
            registry_status: (None, None),
            heard_at: 0.0,
            error: None,
            last: None,
            started_at,
            claude_session_id: lookup.claude_session_id().map(str::to_string),
            lookup,
            proc_start,
            held: None,
            background: false,
            left_waiting: false,
            revision: 0,
        }
    }

    pub fn claude_session_id(&self) -> Option<&str> {
        self.claude_session_id.as_deref()
    }

    pub fn status(&self) -> Status {
        self.status
    }

    /// SessionManager.isRunning: starting, idle, busy or waiting.
    pub fn running(&self) -> bool {
        self.status != Status::Ended
    }

    fn update(&self, notify: Option<Notify>) -> Update {
        Update {
            status: self.status,
            registry: self.last.clone(),
            notify,
            claude_session_id: self.claude_session_id.clone(),
            background: self.background,
            error: self.error.clone(),
        }
    }

    /// Any status but idle ends background work's wait (a new turn, a question, the end).
    fn set(&mut self, status: Status) -> bool {
        let changed = self.status != status || (self.background && status != Status::Idle);
        if status != Status::Idle {
            self.left_waiting = status == Status::Waiting && (self.background || self.left_waiting);
            self.background = false;
            self.error = None;
        }
        self.status = status;
        changed
    }

    /// Claude's own Windows process, whose children are its tool shells: none in WSL, or before a launched one's
    /// entry was found.
    pub fn claude_pid(&self) -> Option<u32> {
        match self.lookup {
            Lookup::Direct { .. } => Some(self.pid),
            Lookup::Launched { .. } => self.found,
            Lookup::Wsl { .. } | Lookup::Agy { .. } => None,
        }
    }

    /// Whether the session is idle waiting for its background work to end, or was before a question.
    pub fn waits(&self) -> bool {
        self.background || self.left_waiting
    }

    /// Whether it is told as idle with background work.
    pub fn in_background(&self) -> bool {
        self.background
    }

    /// A look at an idle session: whether work of its own goes on. Once none does (and no new turn started), it is
    /// plain idle and `done` is announced; one that left the wait for a question or the client's own list waits again.
    pub fn recheck(&mut self, works: bool) -> Option<Update> {
        if self.status != Status::Idle || self.waits() == works && self.background == works {
            return None;
        }
        self.left_waiting = false;
        self.background = works;
        Some(self.update((!works).then_some(Notify::Done)))
    }

    /// A hook of the session, without looking for background work (as if there were none).
    pub fn hook(&mut self, event: &str, payload: &Value) -> Option<Update> {
        self.hook_with(event, payload, 0.0, false, |_| false)
    }

    /// A hook of the session (SessionManager.onHook) that came at `at` (ms since 1970); the status line is no state
    /// change, nor is the end or tool call of an agent it started. At a Stop, `works` tells whether the client lists work that goes on, and `shells`, asked only without, whether claude (that process id)
    /// has tool shells running.
    pub fn hook_with(
        &mut self,
        event: &str,
        payload: &Value,
        at: f64,
        works: bool,
        shells: impl FnOnce(u32) -> bool,
    ) -> Option<Update> {
        if !self.running() {
            return None;
        }
        // Every hook says which Claude Code session it is (it changes on /clear).
        let id = payload
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let id_changed = id.is_some_and(|id| self.claude_session_id.as_deref() != Some(id));
        if id_changed {
            self.claude_session_id = id.map(str::to_string);
        }
        let main = payload["agent_id"].as_str().is_none_or(str::is_empty);
        let update = match event {
            // A turn that no prompt told of: one that a Stop hook of the user's kept going. Not a call from before the turn's end.
            "PreToolUse" if main && self.status == Status::Idle && at >= self.heard_at => {
                self.heard_at = at;
                self.set(Status::Busy).then(|| self.update(None))
            }
            "UserPromptSubmit" => {
                self.heard_at = at;
                self.set(Status::Busy).then(|| self.update(None))
            }
            // agy's conversation started (its first prompt, or a resume): ready, if nothing said otherwise yet.
            "SessionStart" if self.status == Status::Starting => self.set(Status::Idle).then(|| self.update(None)),
            "Stop" | STOP_FAILURE if main => {
                let failed = event == STOP_FAILURE;
                self.heard_at = if failed {
                    self.heard_at.max(at - FAILURE_LAG_MS)
                } else {
                    at
                };
                self.error = (failed || payload["error"].as_str().is_some_and(|error| !error.trim().is_empty()))
                    .then(|| TurnError::of(payload, at));
                self.set(Status::Idle);
                self.left_waiting = false;
                // Background work (a shell, monitor, agent or tool call left running, or agy's background tasks: its relay marks such a
                // Stop) can start a turn of its own: not done yet.
                self.background = payload.get("background").and_then(Value::as_bool) == Some(true)
                    || works
                    || self.claude_pid().is_some_and(shells);
                Some(self.update((!self.background).then_some(Notify::Done)))
            }
            // idle_prompt repeats "waiting for input" a minute after Stop; that was already announced.
            "Notification" if payload.get("notification_type").and_then(Value::as_str) != Some("idle_prompt") => {
                self.heard_at = at;
                self.set(Status::Waiting);
                Some(self.update(Some(Notify::Waiting)))
            }
            _ => None,
        };
        update.or_else(|| id_changed.then(|| self.update(None)))
    }

    /// The next read of the registry, unless the session is over.
    pub fn read(&self) -> Option<Read> {
        self.running().then(|| Read {
            lookup: self.lookup.clone(),
            pid: self.pid,
            found: self.found,
        })
    }

    /// What a read found (SessionManager.followRegistry, after its stale check).
    pub fn registry(&mut self, entry: Option<Entry>, found: Option<u32>) -> Option<Update> {
        if !self.running() {
            return None;
        }
        // agy has no registry: once it runs, it is idle until its hooks say otherwise.
        if matches!(self.lookup, Lookup::Agy { .. }) {
            return (self.status == Status::Starting && self.set(Status::Idle)).then(|| self.update(None));
        }
        if !matches!(self.lookup, Lookup::Direct { .. }) {
            self.found = found;
        }
        let entry = entry?;
        if self.is_stale(&entry) {
            return None;
        }
        let entry_changed = self.last.as_ref() != Some(&entry);
        if !entry.session_id.is_empty() {
            self.claude_session_id = Some(entry.session_id.clone());
        }
        self.last = Some(entry.clone());
        let wsl = matches!(self.lookup, Lookup::Wsl { .. });
        let mut notify = None;
        let mut changed = false;
        // Follow the registry only where it is newer than the last hook, so it does not undo a fresher status. It alone tells
        // that the client went on with a queued message, or stopped without a hook, also between two reads. An older client
        // does not say since when: there only a change counts.
        let status = entry.status.as_deref().and_then(Status::from_registry);
        let told = (entry.status.clone(), entry.status_at);
        let is_new = told != self.registry_status;
        let follows = entry.status_at.map_or(is_new, |at| at > self.heard_at);
        if let Some(status) = status.filter(|_| follows) {
            let (before, _) = std::mem::replace(&mut self.registry_status, told);
            changed = self.set(status);
            // Told before, only the status counts again: background work is looked at apart (`recheck`).
            if is_new && entry.status.as_deref() == Some(SHELL) {
                changed |= !self.background;
                self.background = true;
                self.left_waiting = false;
            } else if is_new && wsl {
                self.background = false;
                self.left_waiting = false;
            }
            // Without hooks (WSL), the registry is also what tells that Claude is done or needs the user.
            if wsl && is_new && status == Status::Waiting {
                notify = Some(Notify::Waiting);
            }
            if wsl && status == Status::Idle && !self.background && matches!(before.as_deref(), Some("busy" | SHELL)) {
                notify = Some(Notify::Done);
            }
        } else if self.status == Status::Starting {
            changed = self.set(status.unwrap_or(Status::Idle));
        }
        (entry_changed || changed || notify.is_some()).then(|| self.update(notify))
    }

    /// A registry entry under the session's process id that another process left behind (SessionManager.isStale).
    fn is_stale(&self, entry: &Entry) -> bool {
        if !matches!(self.lookup, Lookup::Direct { .. }) {
            return false;
        }
        match (&entry.proc_start, &self.proc_start) {
            (Some(theirs), Some(ours)) => theirs != ours,
            _ => entry.started_at.is_some_and(|at| at < self.started_at - 2_000.0),
        }
    }

    /// The process exited: nothing changes it any more (how that counts is reframe's).
    pub fn exited(&mut self) -> Option<Update> {
        self.set(Status::Ended).then(|| self.update(None))
    }

    /// The session as `sessions.list` gives it; an announcement held for the next reframe goes with it (once).
    pub fn snapshot(&mut self, session_id: &str, instance: u64) -> Value {
        self.snapshot_with(session_id, instance, true)
    }

    /// As `snapshot`; `take`: false for an observer, which leaves what is held for the primary.
    pub fn snapshot_with(&mut self, session_id: &str, instance: u64, take: bool) -> Value {
        let notify = if take { self.held.take() } else { None };
        update_json(session_id, instance, &self.update(notify), self.revision)
    }
}

/// `{ sessionId, instance, status, registry?, notify?, claudeSessionId?, background?, turnError?, revision }`: a `sessions.status` event's
/// data, and a `list` item.
pub fn update_json(session_id: &str, instance: u64, update: &Update, revision: u64) -> Value {
    let mut value = json!({
        "sessionId": session_id, "instance": instance, "status": update.status.as_str(), "revision": revision,
    });
    if let Some(id) = &update.claude_session_id {
        value["claudeSessionId"] = json!(id);
    }
    if let Some(entry) = &update.registry {
        value["registry"] = entry.to_json();
    }
    if let Some(notify) = update.notify {
        value["notify"] = json!(notify.as_str());
    }
    if update.background {
        value["background"] = json!(true);
    }
    if let Some(error) = &update.error {
        value["turnError"] = error.to_json();
    }
    value
}

#[cfg(test)]
mod turn_ends;

#[cfg(test)]
mod tests {
    use super::*;

    fn claude_hook_fixture(file: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/formats/claude/hooks")
            .join(file);
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    #[test]
    fn claude_hook_fixtures_bind_session_and_drive_busy_waiting_and_idle() {
        const ID: &str = "11111111-1111-4111-8111-111111111111";
        let mut tracker = Tracker::new(Lookup::Direct { home: PathBuf::new() }, 1, 0.0, None);
        for (file, event, status, notify) in [
            ("SessionStart.json", "SessionStart", Status::Idle, None),
            ("UserPromptSubmit.json", "UserPromptSubmit", Status::Busy, None),
            (
                "Notification.json",
                "Notification",
                Status::Waiting,
                Some(Notify::Waiting),
            ),
            ("Stop.json", "Stop", Status::Idle, Some(Notify::Done)),
        ] {
            let update = tracker.hook(event, &claude_hook_fixture(file)).unwrap();
            assert_eq!(update.claude_session_id.as_deref(), Some(ID), "{file}: session_id");
            assert_eq!(
                (update.status, update.notify, update.background),
                (status, notify, false),
                "{file}"
            );
        }
        assert_eq!(
            tracker.hook("Notification", &claude_hook_fixture("Notification-idle.json")),
            None
        );
    }

    #[test]
    fn claude_status_line_fixture_binds_the_session_without_changing_status() {
        let mut tracker = Tracker::new(Lookup::Direct { home: PathBuf::new() }, 1, 0.0, None);
        let payload = claude_hook_fixture("StatusLine.json");
        let update = tracker.hook("StatusLine", &payload).unwrap();
        assert_eq!(
            update.claude_session_id.as_deref(),
            Some("11111111-1111-4111-8111-111111111111")
        );
        assert_eq!((update.status, update.notify), (Status::Starting, None));
        assert_eq!(tracker.hook("StatusLine", &payload), None);
    }

    fn entry(status: Option<&str>, session_id: &str) -> Entry {
        Entry {
            pid: 7.0,
            session_id: session_id.into(),
            cwd: None,
            name: None,
            name_source: None,
            status: status.map(str::to_string),
            status_at: None,
            started_at: None,
            proc_start: None,
        }
    }

    fn direct() -> Tracker {
        Tracker::new(Lookup::Direct { home: "h".into() }, 7, 10_000.0, None)
    }

    #[test]
    fn follows_an_agy_session_by_its_hooks() {
        let meta = json!({ "agy": { "conversationId": "placeholder" } });
        let lookup = Lookup::from_meta(Some(&meta)).unwrap();
        assert_eq!(lookup.claude_session_id(), Some("placeholder"));
        let mut t = Tracker::new(lookup, 7, 10_000.0, None);
        assert_eq!(t.read().unwrap().run(|_| true, |_| None), (None, None));
        // Running and no registry: idle.
        assert_eq!(t.registry(None, None).unwrap().status, Status::Idle);
        assert_eq!(t.registry(None, None), None);
        // agy names its conversation at its first prompt.
        let started = t.hook("SessionStart", &json!({ "session_id": "c1" })).unwrap();
        assert_eq!(
            (started.status, started.claude_session_id.as_deref()),
            (Status::Idle, Some("c1"))
        );
        assert_eq!(
            t.hook("UserPromptSubmit", &json!({ "session_id": "c1" }))
                .unwrap()
                .status,
            Status::Busy
        );
        let done = t.hook("Stop", &json!({ "session_id": "c1" })).unwrap();
        assert_eq!((done.status, done.notify), (Status::Idle, Some(Notify::Done)));
        assert_eq!(t.claude_pid(), None);
    }

    #[test]
    fn follows_a_turn() {
        let mut t = direct();
        let u = t.registry(Some(entry(Some("idle"), "a")), None).unwrap();
        assert_eq!((u.status, u.notify), (Status::Idle, None));
        assert_eq!(t.hook("UserPromptSubmit", &json!({})).unwrap().status, Status::Busy);
        assert_eq!(t.hook("UserPromptSubmit", &json!({})), None);
        let u = t.hook("Stop", &json!({})).unwrap();
        assert_eq!((u.status, u.notify), (Status::Idle, Some(Notify::Done)));
        assert_eq!(
            t.hook("Notification", &json!({ "notification_type": "idle_prompt" })),
            None
        );
        let u = t
            .hook("Notification", &json!({ "notification_type": "permission_prompt" }))
            .unwrap();
        assert_eq!((u.status, u.notify), (Status::Waiting, Some(Notify::Waiting)));
        // The registry saying idle again (unchanged) does not undo the hook.
        assert_eq!(t.registry(Some(entry(Some("idle"), "a")), None), None);
        assert_eq!(t.exited().unwrap().status, Status::Ended);
        assert_eq!(t.hook("Stop", &json!({})), None);
    }

    #[test]
    fn wsl_announces_from_the_registry() {
        let lookup = Lookup::Wsl {
            home: "h".into(),
            share: "s".into(),
            distro: "D".into(),
            claude_session_id: "a".into(),
        };
        let mut t = Tracker::new(lookup, 7, 0.0, None);
        assert_eq!(
            t.registry(Some(entry(Some("idle"), "a")), Some(9)).unwrap().notify,
            None
        );
        assert_eq!(
            t.registry(Some(entry(Some("busy"), "a")), Some(9)).unwrap().notify,
            None
        );
        assert_eq!(
            t.registry(Some(entry(Some("waiting"), "a")), Some(9)).unwrap().notify,
            Some(Notify::Waiting)
        );
        assert_eq!(
            t.registry(Some(entry(Some("idle"), "a")), Some(9)).unwrap().notify,
            None
        );
        t.registry(Some(entry(Some("busy"), "a")), Some(9));
        assert_eq!(
            t.registry(Some(entry(Some("idle"), "a")), Some(9)).unwrap().notify,
            Some(Notify::Done)
        );
        assert_eq!(t.read().unwrap().found, Some(9));
    }

    #[test]
    fn ignores_entries_left_behind() {
        let mut t = direct();
        let mut old = entry(Some("busy"), "a");
        old.started_at = Some(1_000.0);
        assert_eq!(t.registry(Some(old), None), None);
        let mut fresh = entry(None, "a");
        fresh.started_at = Some(9_000.0);
        assert_eq!(t.registry(Some(fresh), None).unwrap().status, Status::Idle);
        let mut t = Tracker::new(Lookup::Direct { home: "h".into() }, 7, 0.0, Some("5".into()));
        let mut other = entry(Some("busy"), "a");
        other.proc_start = Some("6".into());
        assert_eq!(t.registry(Some(other), None), None);
    }

    #[test]
    fn knows_the_claude_session_id() {
        let mut t = direct();
        assert_eq!(t.claude_session_id(), None);
        let u = t.hook("SessionStart", &json!({ "session_id": "c1" })).unwrap();
        assert_eq!(u.claude_session_id.as_deref(), Some("c1"));
        assert_eq!(t.hook("SessionStart", &json!({ "session_id": "c1" })), None);
        t.registry(Some(entry(Some("idle"), "c2")), None);
        assert_eq!(t.claude_session_id(), Some("c2"));
        let json = t.snapshot_with("s", 1, false);
        assert_eq!(
            (json["claudeSessionId"].as_str(), json["revision"].as_u64()),
            (Some("c2"), Some(0))
        );
    }

    #[test]
    fn waits_for_background_work() {
        let mut t = direct();
        t.registry(Some(entry(Some("busy"), "a")), None);
        t.hook("UserPromptSubmit", &json!({}));
        // Stop with a tool shell: idle with background work, nothing announced.
        let u = t.hook_with("Stop", &json!({}), 0.0, false, |pid| pid == 7).unwrap();
        assert_eq!((u.status, u.notify, u.background), (Status::Idle, None, true));
        assert_eq!(update_json("s", 1, &u, 1)["background"], json!(true));
        assert!(t.waits());
        // The registry going idle keeps it waiting.
        assert_eq!(
            t.registry(Some(entry(Some("idle"), "a")), None).map(|u| u.background),
            Some(true)
        );
        assert_eq!(t.recheck(true), None);
        // The last shell is gone: idle, and done.
        let u = t.recheck(false).unwrap();
        assert_eq!(
            (u.status, u.notify, u.background),
            (Status::Idle, Some(Notify::Done), false)
        );
        assert!(update_json("s", 1, &u, 2).get("background").is_none());
        assert_eq!(t.recheck(false), None);
        assert!(!t.waits());
        // Stop without one: done at once.
        let u = t.hook_with("Stop", &json!({}), 0.0, false, |_| false).unwrap();
        assert_eq!((u.notify, u.background), (Some(Notify::Done), false));
    }

    #[test]
    fn a_new_turn_ends_the_wait() {
        let mut t = direct();
        t.hook_with("Stop", &json!({}), 0.0, false, |_| true);
        let u = t.hook("UserPromptSubmit", &json!({})).unwrap();
        assert_eq!((u.status, u.background), (Status::Busy, false));
        assert_eq!(t.recheck(false), None);
        // Claude starting a turn of its own shows in the registry.
        t.registry(Some(entry(Some("idle"), "a")), None);
        t.hook_with("Stop", &json!({}), 0.0, false, |_| true);
        let u = t.registry(Some(entry(Some("busy"), "a")), None).unwrap();
        assert_eq!((u.status, u.background), (Status::Busy, false));
        // A question is announced as before.
        t.hook_with("Stop", &json!({}), 0.0, false, |_| true);
        let u = t
            .hook("Notification", &json!({ "notification_type": "permission_prompt" }))
            .unwrap();
        assert_eq!(
            (u.status, u.notify, u.background),
            (Status::Waiting, Some(Notify::Waiting), false)
        );
    }

    #[test]
    fn work_the_client_lists_waits_without_a_shell() {
        let mut t = direct();
        t.registry(Some(entry(Some("busy"), "a")), None);
        t.hook("UserPromptSubmit", &json!({}));
        let u = t
            .hook_with("Stop", &json!({}), 0.0, true, |_| panic!("not asked"))
            .unwrap();
        assert_eq!((u.status, u.notify, u.background), (Status::Idle, None, true));
        // The user opens the client's own task list and closes it again.
        t.registry(Some(entry(Some("waiting"), "a")), None);
        let u = t.registry(Some(entry(Some("idle"), "a")), None).unwrap();
        assert_eq!((u.status, u.notify, u.background), (Status::Idle, None, false));
        let u = t.recheck(true).unwrap();
        assert_eq!((u.notify, u.background), (None, true));
        let u = t.recheck(false).unwrap();
        assert_eq!((u.notify, u.background), (Some(Notify::Done), false));
        assert_eq!(t.recheck(false), None);
        // It ended while the list was open: that is told once the list is closed.
        t.hook_with("Stop", &json!({}), 0.0, true, |_| false);
        t.registry(Some(entry(Some("waiting"), "a")), None);
        assert_eq!(t.recheck(false), None);
        t.registry(Some(entry(Some("idle"), "a")), None);
        assert_eq!(t.recheck(false).unwrap().notify, Some(Notify::Done));
        // A new turn tells for itself.
        t.hook_with("Stop", &json!({}), 0.0, true, |_| false);
        t.registry(Some(entry(Some("waiting"), "a")), None);
        t.registry(Some(entry(Some("busy"), "a")), None);
        t.registry(Some(entry(Some("idle"), "a")), None);
        assert!(!t.waits());
        assert_eq!(t.recheck(false), None);
    }

    #[test]
    fn the_registrys_shell_is_idle_with_background_work() {
        let mut t = direct();
        t.registry(Some(entry(Some("waiting"), "a")), None);
        let u = t.registry(Some(entry(Some("shell"), "a")), None).unwrap();
        assert_eq!((u.status, u.notify, u.background), (Status::Idle, None, true));
        assert_eq!(t.registry(Some(entry(Some("shell"), "a")), None), None);
        // In WSL nothing else tells of it.
        let lookup = Lookup::Wsl {
            home: "h".into(),
            share: "s".into(),
            distro: "D".into(),
            claude_session_id: "a".into(),
        };
        let mut t = Tracker::new(lookup, 7, 0.0, None);
        t.registry(Some(entry(Some("busy"), "a")), None);
        let u = t.registry(Some(entry(Some("shell"), "a")), None).unwrap();
        assert_eq!((u.status, u.notify, u.background), (Status::Idle, None, true));
        let u = t.registry(Some(entry(Some("idle"), "a")), None).unwrap();
        assert_eq!((u.notify, u.background), (Some(Notify::Done), false));
    }

    #[test]
    fn a_language_server_is_not_background_work() {
        assert!(client_server(
            r#"C:\WINDOWS\system32\cmd.exe /q /d /s /c "C:\Users\u\AppData\Roaming\npm\pyright-langserver.cmd ^"--stdio^"""#
        ));
        assert!(client_server("cmd.exe /c typescript-language-server --STDIO "));
        assert!(!client_server(r#"bash -c "eval 'python x.py --stdio-log'""#));
        assert!(!client_server("bash.exe"));
    }

    #[test]
    fn counts_only_lasting_tool_shells() {
        let now = 100_000.0;
        assert!(has_tool_shells([("bash.exe", Some(now - 6_000.0))], Some(0.0), now));
        assert!(has_tool_shells([("PowerShell.EXE", Some(now - 60_000.0))], None, now));
        assert!(!has_tool_shells([("bash.exe", Some(now - 1_000.0))], None, now));
        assert!(!has_tool_shells([("node.exe", Some(0.0))], None, now));
        assert!(!has_tool_shells([("cmd.exe", None)], None, now));
        // A child of an earlier process with the same id.
        assert!(!has_tool_shells([("cmd.exe", Some(10.0))], Some(50.0), now));
        assert_eq!(filetime_ms(116_444_736_000_000_000), 0.0);
        // No shells are looked for in WSL.
        let lookup = Lookup::Wsl {
            home: "h".into(),
            share: "s".into(),
            distro: "D".into(),
            claude_session_id: "a".into(),
        };
        let mut t = Tracker::new(lookup, 7, 0.0, None);
        let u = t
            .hook_with("Stop", &json!({}), 0.0, false, |_| panic!("not asked in WSL"))
            .unwrap();
        assert_eq!(u.notify, Some(Notify::Done));
    }

    #[test]
    fn agy_stop_with_background_tasks_is_idle_not_done() {
        let lookup = Lookup::Agy {
            conversation_id: "c".into(),
        };
        let mut t = Tracker::new(lookup, 7, 0.0, None);
        t.registry(None, None);
        t.hook("UserPromptSubmit", &json!({}));
        // agy's turn ended at its prompt while its background tasks go on: idle with background work, no done.
        let u = t.hook("Stop", &json!({ "background": true })).unwrap();
        assert_eq!((u.status, u.notify, u.background), (Status::Idle, None, true));
        assert_eq!(update_json("s", 1, &u, 1)["background"], json!(true));
        // agy has no process to look at: its fully idle Stop ends the wait.
        assert_eq!(t.claude_pid(), None);
        let u = t.hook("Stop", &json!({})).unwrap();
        assert_eq!(
            (u.status, u.notify, u.background),
            (Status::Idle, Some(Notify::Done), false)
        );
        // A new turn ends the wait too.
        t.hook("Stop", &json!({ "background": true }));
        let u = t.hook("UserPromptSubmit", &json!({})).unwrap();
        assert_eq!((u.status, u.background), (Status::Busy, false));
    }

    #[test]
    fn reads_the_spawn_meta() {
        assert_eq!(Lookup::from_meta(None), None);
        assert_eq!(
            Lookup::from_meta(Some(&json!({ "launched": { "claudeSessionId": "x" } }))),
            None
        );
        assert_eq!(
            Lookup::from_meta(Some(
                &json!({ "claudeHome": "C:\\h", "launched": { "claudeSessionId": "x" } })
            )),
            Some(Lookup::Launched {
                home: "C:\\h".into(),
                claude_session_id: "x".into()
            })
        );
        let wsl = json!({ "wsl": { "distro": "D", "home": "\\\\s\\D\\h", "claudeSessionId": "x" } });
        assert_eq!(Lookup::from_meta(Some(&wsl)), None);
    }
}
