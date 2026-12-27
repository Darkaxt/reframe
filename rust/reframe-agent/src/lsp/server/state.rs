//! Generation and per-document lifecycle. Adapted from
//! https://github.com/Twigpine/openclaude/tree/2fb88b8/src/services/lsp/LSPServerManager.ts
//! The state mutex is never held across process or pipe I/O, so status, invalidation and close intents
//! get through while a launch or a write is blocked. Lock order: state, then diagnostics.
use super::super::{diagnostics::Diagnostics, wire::Wire};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    time::Duration,
};

type Result<T> = std::result::Result<T, String>;
type Notice = Arc<dyn Fn(String) + Send + Sync>;
pub(super) const CLOSED: &str = "LSP cancelled or document closed";
pub(super) const EXITED: &str = "Language server exited unexpectedly";
const TICK: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Phase {
    #[default]
    Configured,
    Starting,
    Running,
    Error,
    Stopping,
    Stopped,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Configured => "configured",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Error => "error",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Clone)]
pub(super) struct Open {
    pub uri: String,
    pub digest: [u8; 32],
    pub version: u64,
}

#[derive(Default)]
pub(super) struct Doc {
    /// What the server was last told, recorded when its write is queued.
    pub open: Option<Open>,
    /// That write was acknowledged.
    pub ready: bool,
    /// The file moved on, or was closed, since the last write: its publications are old.
    pub stale: bool,
    /// Closes requested, counted before the close waits for its turn.
    pub epoch: u64,
    /// Failed writes. Requests bound before one are never replayed.
    pub faults: u64,
    /// Lifecycle writes in the order they were requested; the front one runs.
    turns: VecDeque<u64>,
}

#[derive(Default)]
pub(super) struct State {
    pub wire: Option<Arc<Wire>>,
    pub phase: Phase,
    pub launching: bool,
    pub generation: u64,
    pub failures: u64,
    pub last: Option<String>,
    pub docs: HashMap<String, Doc>,
    pub retired: bool,
    tickets: u64,
    /// The newest failure not yet delivered to the notice callback.
    outbox: Option<String>,
}

impl State {
    pub fn live(&self, generation: u64) -> bool {
        self.generation == generation && self.wire.as_ref().is_some_and(|w| w.healthy())
    }

    fn unchanged(&self, key: &str, bound: &Bound) -> bool {
        !self.retired
            && self
                .docs
                .get(key)
                .is_some_and(|d| d.epoch == bound.epoch && d.faults == bound.faults)
    }

    /// Err when the request must never be answered or replayed, false when it needs one resync.
    pub fn current(&self, key: &str, bound: &Bound, cancel: &AtomicBool) -> Result<bool> {
        if cancel.load(Ordering::Acquire) || !self.unchanged(key, bound) {
            return Err(CLOSED.into());
        }
        Ok(self.live(bound.generation)
            && self
                .docs
                .get(key)
                .and_then(|d| d.open.as_ref().filter(|_| d.ready))
                .is_some_and(|open| open.version == bound.open.version))
    }
}

/// The exact revision a request belongs to.
#[derive(Clone)]
pub(super) struct Bound {
    pub wire: Arc<Wire>,
    pub generation: u64,
    pub open: Open,
    pub epoch: u64,
    pub faults: u64,
}

pub(super) struct Shared {
    name: String,
    state: Mutex<State>,
    changed: Condvar,
    pub diagnostics: Arc<Mutex<Diagnostics>>,
    notice: Mutex<Option<Notice>>,
}

/// A place in one document's write order, given up on drop. Never drop it with the state locked.
pub(super) struct Turn<'a> {
    shared: &'a Shared,
    key: String,
    id: u64,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if let Some(doc) = self.shared.lock().docs.get_mut(&self.key) {
            doc.turns.retain(|id| *id != self.id);
        }
        self.shared.changed.notify_all();
    }
}

impl Shared {
    pub fn new(name: String, diagnostics: Arc<Mutex<Diagnostics>>) -> Self {
        Self {
            name,
            state: Mutex::default(),
            changed: Condvar::new(),
            diagnostics,
            notice: Mutex::default(),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Release the state until something changes, or briefly, to look at a cancel flag again.
    pub fn pause<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait_timeout(state, TICK).unwrap().0
    }

    pub fn wake(&self) {
        self.changed.notify_all();
    }

    pub fn set_notice(&self, notice: Notice) {
        *self.notice.lock().unwrap() = Some(notice);
    }

    /// Deliver the newest failure. Call without any lock held: the callback is the owner's code.
    pub fn flush(&self) {
        let Some(notice) = self.notice.lock().unwrap().clone() else {
            return;
        };
        let text = self.lock().outbox.take();
        if let Some(text) = text {
            notice(text);
        }
    }

    /// End the current generation. Uncharged ends (cancellation) neither count nor get reported.
    pub fn fail(&self, state: &mut State, error: &str, charge: bool) {
        if state.retired {
            return;
        }
        if let Some(wire) = state.wire.take().filter(|w| w.healthy()) {
            wire.kill();
        }
        self.forget(state);
        if charge {
            state.failures = state.failures.saturating_add(1);
            state.last = Some(error.to_owned());
            state.outbox = Some(format!("{}: {error}", self.name));
        }
        state.phase = if state.last.is_some() {
            Phase::Error
        } else {
            Phase::Configured
        };
        self.wake();
    }

    fn forget(&self, state: &mut State) {
        for doc in state.docs.values_mut() {
            doc.open = None;
            doc.ready = false;
        }
        self.diagnostics.lock().unwrap().clear_server(&self.name);
    }

    /// Notice a dead transport before its supervisor reports it.
    pub fn check(&self, state: &mut State) {
        if state.wire.as_ref().is_some_and(|w| !w.healthy()) {
            self.fail(state, EXITED, true);
        }
    }

    /// The supervisor saw this generation end on its own.
    pub fn exited(&self, generation: u64) {
        {
            let mut state = self.lock();
            // While launching, the launcher itself fails and charges the generation once.
            if state.generation == generation && !state.launching && state.wire.is_some() {
                self.fail(&mut state, EXITED, true);
            }
        }
        self.flush();
    }

    /// Refuse all further work. Returns the wire and what it has open.
    pub fn retire(&self) -> Option<(Arc<Wire>, Vec<String>)> {
        let mut state = self.lock();
        state.retired = true;
        state.phase = Phase::Stopping;
        state.last = None;
        state.outbox = None;
        let uris = state
            .docs
            .values()
            .filter_map(|d| d.open.as_ref().map(|open| open.uri.clone()))
            .collect();
        for doc in state.docs.values_mut() {
            doc.epoch += 1;
        }
        self.forget(&mut state);
        self.wake();
        state.wire.take().map(|wire| (wire, uris))
    }

    /// Whether this request must stop waiting for its reply.
    pub fn revoked(&self, key: &str, bound: &Bound, cancel: &AtomicBool) -> bool {
        cancel.load(Ordering::Acquire) || !self.lock().unchanged(key, bound)
    }

    /// Record a write or close intent before waiting for anything. Returns its turn and epoch.
    pub fn enter(&self, key: &str, close: bool, expected: Option<u64>) -> Result<(Turn<'_>, u64)> {
        let mut state = self.lock();
        if state.retired {
            return Err(CLOSED.into());
        }
        state.tickets += 1;
        let id = state.tickets;
        let doc = state.docs.entry(key.to_owned()).or_default();
        if expected.is_some_and(|epoch| epoch != doc.epoch) {
            return Err(CLOSED.into());
        }
        if close {
            doc.epoch += 1;
            doc.stale = true;
        }
        doc.turns.push_back(id);
        let epoch = doc.epoch;
        drop(state);
        self.wake();
        Ok((
            Turn {
                shared: self,
                key: key.to_owned(),
                id,
            },
            epoch,
        ))
    }

    /// Wait until every earlier intent for this document is done. A write gives up when a close was
    /// requested after it; a close (`epoch` None) keeps its place.
    pub fn turn(&self, turn: &Turn<'_>, epoch: Option<u64>, cancel: &AtomicBool) -> Result<()> {
        let mut state = self.lock();
        loop {
            let doc = &state.docs[&turn.key];
            if cancel.load(Ordering::Acquire) || state.retired || epoch.is_some_and(|e| e != doc.epoch) {
                return Err(CLOSED.into());
            }
            if doc.turns.front() == Some(&turn.id) {
                return Ok(());
            }
            state = self.pause(state);
        }
    }

    /// Hold a reply until the writes requested before now are done, then judge it.
    pub fn fence(&self, key: &str, bound: &Bound, cancel: &AtomicBool) -> Result<bool> {
        let mut state = self.lock();
        let last = state.tickets;
        loop {
            self.check(&mut state);
            let current = state.current(key, bound, cancel)?;
            let waiting = state
                .docs
                .get(key)
                .is_some_and(|d| d.turns.front().is_some_and(|id| *id <= last));
            if !waiting {
                return Ok(current);
            }
            state = self.pause(state);
        }
    }

    pub fn publish(&self, generation: u64, file: &str, message: &Value) {
        let state = self.lock();
        if state.generation != generation || !matches!(state.phase, Phase::Starting | Phase::Running) {
            return;
        }
        if let Some(doc) = state.docs.get(&file.to_lowercase()) {
            let old = message["version"]
                .as_u64()
                .zip(doc.open.as_ref())
                .is_some_and(|(version, open)| version < open.version);
            if doc.stale || old {
                return;
            }
        }
        // Still under the state lock: a failure, close or edit clears after this or excludes it.
        self.diagnostics
            .lock()
            .unwrap()
            .publish(&self.name, file, &message["diagnostics"]);
    }

    pub fn invalidate(&self, file: &str) {
        let mut state = self.lock();
        state.docs.entry(file.to_lowercase()).or_default().stale = true;
        self.diagnostics.lock().unwrap().invalidate_file(file);
    }

    #[cfg(test)]
    pub fn queued(&self, key: &str) -> usize {
        self.lock().docs.get(key).map_or(0, |d| d.turns.len())
    }
}
