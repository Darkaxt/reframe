//! In-process turns for the authenticated primary. Idle agents keep no runtime or transcript copy.
mod history;
mod stage_binding;
mod stage_command;
mod stage_release;
mod switch;
#[cfg(test)]
mod tests;

use crate::{host::Input, tasks::Tasks, threads};
#[cfg(test)]
use reframe_agent::Session;
use reframe_agent::{Provider, Ui};
use serde_json::{json, Value};
pub use stage_binding::StageBound;
use stage_binding::{Place, StageCandidate};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Default)]
pub struct Agents {
    trusted_profile: Option<PathBuf>,
    turns: HashMap<String, Turn>,
    sessions: HashMap<String, OpenSession>,
    closing: Vec<std::thread::JoinHandle<()>>,
    stage_release: Arc<stage_release::Release>,
    #[cfg(test)]
    config_override: Option<PathBuf>,
}
struct OpenSession {
    instance: u64,
    conn: u64,
    path: PathBuf,
    root: PathBuf,
    lifecycle: Arc<std::sync::Mutex<reframe_agent::Lifecycle>>,
    jobs: reframe_agent::Jobs,
    generation: Arc<AtomicBool>,
    prepared: bool,
    stage_candidate: Option<StageCandidate>,
    stage: Option<Arc<stage_release::Owner>>,
    stage_binding: bool,
    /// `discardResources` during the running turn. Each turn has its own.
    discard: Arc<AtomicBool>,
}
const DISCARDED: &str = "The MCP preparation was released because the model, effort or settings changed.";

impl Drop for Agents {
    fn drop(&mut self) {
        self.clear();
        for worker in self.closing.drain(..) {
            if worker.join().is_err() {
                eprintln!("Agent session shutdown panicked");
            }
        }
    }
}
struct Turn {
    instance: u64,
    conn: u64,
    cancel: Arc<AtomicBool>,
    review_cancel: Arc<std::sync::atomic::AtomicU64>,
    pending: Option<(u64, Interaction)>,
    answers: mpsc::SyncSender<(u64, Value)>,
    interrupt: Box<dyn Fn() + Send + Sync>,
    completed: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Interaction {
    Approval,
    Question,
    Plan,
    Setup,
    Recommendation,
}
impl Interaction {
    fn from_event(data: &Value) -> Option<Self> {
        match data["kind"].as_str()? {
            "approve" => Some(Self::Approval),
            "question" => Some(Self::Question),
            "plan_review" => Some(Self::Plan),
            "lsp_setup" if data["view"]["kind"] == "recommend" => Some(Self::Recommendation),
            "lsp_setup" | "search_setup" => Some(Self::Setup),
            _ => None,
        }
    }
    fn method(self) -> &'static str {
        match self {
            Self::Approval => "answer",
            Self::Plan => "review",
            _ => "respond",
        }
    }
    fn timeout(self) -> Option<Duration> {
        match self {
            Self::Question | Self::Plan => None,
            Self::Recommendation => Some(Duration::from_secs(30)),
            Self::Approval | Self::Setup => Some(Duration::from_secs(300)),
        }
    }
}
impl Turn {
    fn stop(&self) {
        if !self.cancel.swap(true, Ordering::AcqRel) {
            (self.interrupt)();
            let _ = self.answers.try_send((0, Value::Null));
        }
    }
}
impl Drop for Turn {
    fn drop(&mut self) {
        if !self.completed {
            self.stop();
        }
    }
}
pub struct Event {
    turn: Arc<AtomicBool>,
    conn: u64,
    id: String,
    instance: u64,
    data: Value,
    adopt: Option<AdoptedSession>,
}
struct AdoptedSession {
    prior_generation: Arc<AtomicBool>,
    session: OpenSession,
    confirm: mpsc::SyncSender<bool>,
}
pub(super) fn checked_store_dir(profile: &std::path::Path) -> Result<PathBuf, String> {
    #[cfg(windows)]
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    let store = profile.join("agent-sessions");
    match std::fs::symlink_metadata(&store) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err("Session store must not be a symlink or reparse point".into());
            }
            #[cfg(windows)]
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err("Session store must not be a symlink or reparse point".into());
            }
            let canonical = std::fs::canonicalize(&store)
                .ok()
                .filter(|dir| dir.is_dir())
                .ok_or("Invalid or unavailable session store")?;
            if canonical != store {
                return Err("Session store is redirected from the host launch profile".into());
            }
            Ok(canonical)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(store),
        Err(_) => Err("Invalid or unavailable session store".into()),
    }
}

pub fn fork(p: &Value, trusted_profile: &std::path::Path) -> Result<Value, String> {
    let field = |key: &str| {
        p[key]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("Missing {key}"))
    };
    let root = PathBuf::from(field("cwd")?);
    if !trusted_profile.is_absolute() || !root.is_absolute() {
        return Err("Expected absolute profile and workspace".into());
    }
    let store = checked_store_dir(trusted_profile)?;
    let path = |key: &str| {
        let id = field(key)?;
        if id.len() != 36 || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
            return Err("Invalid conversation".to_string());
        }
        Ok(store.join(format!("{id}.jsonl")))
    };
    reframe_agent::fork_session(
        &path("conversation")?,
        &path("destination")?,
        &root,
        field("provider")?,
        field("at")?,
        p["before"].as_bool().ok_or("Missing cut direction")?,
    )?;
    Ok(json!(true))
}

impl Agents {
    pub fn new(trusted_profile: Option<PathBuf>) -> Self {
        Self {
            trusted_profile,
            turns: HashMap::new(),
            sessions: HashMap::new(),
            closing: Vec::new(),
            stage_release: Arc::default(),
            #[cfg(test)]
            config_override: None,
        }
    }

    pub fn validate_supplied_profile(&self, p: &Value, required: bool) -> Result<PathBuf, String> {
        let trusted = self
            .trusted_profile
            .as_deref()
            .ok_or("Host launch profile is unavailable")?;
        let current_trusted = std::fs::canonicalize(trusted)
            .ok()
            .filter(|dir| dir.is_dir() && dir.as_path() == trusted)
            .ok_or("Host launch profile is unavailable or replaced")?;
        let raw = match p.get("profile") {
            None | Some(Value::Null) => {
                if required {
                    return Err("Missing profile".into());
                }
                return Ok(current_trusted);
            }
            Some(value) => value.as_str().filter(|s| !s.is_empty()).ok_or("Invalid profile")?,
        };
        let supplied = PathBuf::from(raw);
        if !supplied.is_absolute() {
            return Err("Expected an absolute profile".into());
        }
        let canonical = std::fs::canonicalize(&supplied)
            .ok()
            .filter(|dir| dir.is_dir())
            .ok_or("Invalid or unavailable profile")?;
        if canonical != current_trusted {
            return Err("Profile does not match host launch profile".into());
        }
        Ok(current_trusted)
    }
    pub fn dispose(&mut self, id: &str, instance: Option<u64>) {
        if self
            .turns
            .get(id)
            .is_some_and(|t| instance.is_none_or(|i| i == t.instance))
        {
            self.turns.remove(id);
        }
        if self
            .sessions
            .get(id)
            .is_some_and(|s| instance.is_none_or(|i| i == s.instance))
        {
            let session = self.sessions.remove(id).unwrap();
            self.retire(session);
        }
    }
    fn retire(&mut self, mut session: OpenSession) {
        session.generation.store(true, Ordering::Release);
        drop(session.stage.take());
        drop(session.stage_candidate.take());
        // Never run an extension or wait for a cancelled turn on the pipe router.
        if session.lifecycle.try_lock().is_ok_and(|life| !life.needs_finish()) {
            return;
        }
        self.closing.retain(|worker| !worker.is_finished());
        match std::thread::Builder::new()
            .name("agent-session-end".into())
            .spawn(move || {
                session.jobs.close();
                let mut life = session.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(e) = life.finish("other") {
                    eprintln!("Agent session end failed: {e}");
                }
            }) {
            Ok(worker) => self.closing.push(worker),
            Err(e) => eprintln!("Agent session end did not start: {e}"),
        }
    }
    pub fn clear(&mut self) {
        self.turns.clear();
        for session in std::mem::take(&mut self.sessions).into_values() {
            self.retire(session);
        }
    }
    pub fn event(&mut self, event: Event) -> Option<Value> {
        if let Some(adopted) = event.adopt {
            let valid_turn = self.turns.get(&event.id).is_some_and(|t| {
                t.instance == event.instance
                    && t.conn == event.conn
                    && Arc::ptr_eq(&event.turn, &t.cancel)
                    && !t.cancel.load(Ordering::Acquire)
            });
            let valid_session = self.sessions.get(&event.id).is_some_and(|s| {
                s.conn == event.conn
                    && s.instance == event.instance
                    && Arc::ptr_eq(&s.generation, &adopted.prior_generation)
            });
            if !valid_turn || !valid_session {
                let _ = adopted.confirm.try_send(false);
                return None;
            }
            adopted.confirm.try_send(true).ok()?;
            if let Some(previous) = self.sessions.insert(event.id.clone(), adopted.session) {
                self.retire(previous);
            }
            return Some(json!({"type":"agent","sessionId":event.id,"instance":event.instance,"data":event.data}));
        }
        if event.data["kind"] == "job"
            || event.data["kind"] == "history"
            || event.data["kind"] == "exitPreview"
            || event.data["kind"] == "lsp_notice" && event.data["sessionEvent"] == true
        {
            let session = self.sessions.get(&event.id)?;
            if session.conn != event.conn
                || session.instance != event.instance
                || !Arc::ptr_eq(&session.generation, &event.turn)
            {
                return None;
            }
            return Some(json!({"type":"agent","sessionId":event.id,"instance":event.instance,"data":event.data}));
        }
        let t = self.turns.get_mut(&event.id)?;
        if t.instance != event.instance || t.conn != event.conn || !Arc::ptr_eq(&event.turn, &t.cancel) {
            return None;
        }
        let mut data = event.data;
        if let Some(question) = Interaction::from_event(&data) {
            if t.cancel.load(Ordering::Acquire) || t.pending.is_some() {
                return None;
            }
            t.pending = Some((data["token"].as_u64()?, question));
        }
        if data["kind"] == "done" {
            let cancelled = t.cancel.load(Ordering::Acquire) && data["switchCommitted"] != true;
            let switching = data["switch"] == true;
            let local_stage = data["stage"] == true;
            if let Some(mut finished) = self.turns.remove(&event.id) {
                if let Some(session) = self.sessions.get_mut(&event.id) {
                    // The worker checks both once more itself, but may have sent `done` before.
                    let discarded = session.discard.load(Ordering::Acquire);
                    if (cancelled && !switching && !local_stage) || discarded {
                        let life = session.lifecycle.lock();
                        life.unwrap_or_else(|e| e.into_inner()).discard_resources();
                        if discarded && data["prepared"] == true {
                            data["local"] = json!(DISCARDED);
                        }
                        data["prepared"] = json!(false);
                    }
                    session.prepared = data["prepared"] == true;
                }
                if cancelled {
                    if !switching && !local_stage {
                        data["prepared"] = json!(false);
                    }
                    if data["error"].is_null() {
                        data["error"] = json!("Cancelled; inspect any actions already started before retrying");
                    }
                }
                finished.completed = true;
            }
        }
        Some(json!({"type":"agent","sessionId":event.id,"instance":event.instance,"data":data}))
    }
    fn attachments(p: &Value, provider: &Provider) -> Result<reframe_agent::Attachments, String> {
        let Some(list) = p.get("images") else {
            return Ok(Default::default());
        };
        let images = reframe_agent::Attachments::from_encoded(list.as_array().ok_or("Expected image array")?)?;
        images.validate(&provider.name)?;
        Ok(images)
    }

    fn provider(p: &Value) -> Result<Provider, String> {
        Provider::new(
            p["provider"].as_str().ok_or("Missing provider")?,
            p["model"].as_str().ok_or("Missing model")?,
            p["effort"].as_str().map(str::to_owned),
        )
    }

    pub fn job_control(&self, conn: u64, p: &Value) -> Result<reframe_agent::Jobs, String> {
        let owner = p["sessionId"]
            .as_str()
            .and_then(|id| self.sessions.get(id))
            .filter(|s| s.conn == conn && Some(s.instance) == p["instance"].as_u64())
            .ok_or("Stale session instance")?;
        Ok(owner.jobs.clone())
    }
    pub fn request(
        &mut self,
        conn: u64,
        method: &str,
        p: &Value,
        inputs: UnboundedSender<Input>,
    ) -> Result<Value, String> {
        if method == "models" {
            return Ok(reframe_agent::models::catalog());
        }
        let string = |key: &str| {
            p[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("Missing {key}"))
        };
        if method == "resolve" {
            let provider = Self::provider(p)?;
            return Ok(json!({"model":provider.model,"effort":provider.effort}));
        }
        let id = string("sessionId")?.to_owned();
        let instance = p["instance"].as_u64().ok_or("Missing instance")?;
        if method == "discardResources" {
            return self.discard_resources(conn, &id, instance, &Place::of(self, &id, p)?);
        }
        if let Some(t) = self.turns.get_mut(&id) {
            if t.conn != conn || t.instance != instance {
                return Err("Stale session instance".into());
            }
            match method {
                "cancel" => t.stop(),
                "cancelReview" => {
                    let token = p["token"].as_u64().filter(|n| *n > 0).ok_or("Missing review token")?;
                    t.review_cancel
                        .compare_exchange(token, 0, Ordering::AcqRel, Ordering::Acquire)
                        .map_err(|_| "Review already finished")?;
                }
                "answer" | "respond" | "review" => {
                    let token = p["token"].as_u64().ok_or("Missing interaction token")?;
                    let (expected, kind) = t.pending.ok_or("No pending interaction")?;
                    if expected != token || kind.method() != method || t.cancel.load(Ordering::Acquire) {
                        return Err("Stale or mismatched interaction".into());
                    }
                    let reply = if kind != Interaction::Approval {
                        p["responses"].clone()
                    } else {
                        json!(p["approved"] == true)
                    };
                    t.answers.try_send((token, reply)).map_err(|_| "Stale approval")?;
                    t.pending = None;
                }
                _ => return Err("A turn is already running".into()),
            }
            return Ok(json!(true));
        }
        if method == "history" {
            return history::dispatch(self, conn, id, instance, p, inputs);
        }
        if method == "exitPreview" {
            return history::dispatch_exit_preview(self, conn, id, instance, p, inputs);
        }
        if matches!(method, "resume" | "branch") {
            return switch::dispatch(self, conn, method, id, instance, p, inputs);
        }
        if matches!(method, "open" | "openFresh") {
            return self.open_request(conn, id, instance, method == "openFresh", p);
        }
        if !matches!(method, "submit" | "resourceSuggestions") {
            return Err("No active agent turn".into());
        }
        let place = Place::of(self, &id, p)?;
        if method == "resourceSuggestions" {
            return self.resource_suggestions(conn, &id, instance, &place, p);
        }
        let provider = Self::provider(p)?;
        self.submit_turn(conn, id, instance, place, provider, p, inputs)
    }

    fn owned(&mut self, conn: u64, id: &str, instance: u64, place: &Place) -> Result<&mut OpenSession, String> {
        self.sessions
            .get_mut(id)
            .filter(|s| s.instance == instance && s.conn == conn && s.path == place.path && s.root == place.root)
            .ok_or_else(|| "Open the matching agent session first".into())
    }

    /// Releases a preparation because the client changed what it was approved for. True once none can be used any
    /// more, also if there was none. A running turn goes on: it may use what it already holds, but whatever it
    /// prepared is released with its end.
    fn discard_resources(&mut self, conn: u64, id: &str, instance: u64, place: &Place) -> Result<Value, String> {
        let running = self.turns.contains_key(id);
        let opened = self.owned(conn, id, instance, place)?;
        if running {
            opened.discard.store(true, Ordering::Release);
        } else {
            // No worker holds this lock without a turn. After a panic the preparation still has to go.
            let mut life = opened.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
            life.discard_resources();
            opened.prepared = false;
        }
        Ok(json!(true))
    }

    fn resource_suggestions(
        &mut self,
        conn: u64,
        id: &str,
        instance: u64,
        place: &Place,
        p: &Value,
    ) -> Result<Value, String> {
        let opened = self.owned(conn, id, instance, place)?;
        let query = match p.get("query") {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) => s.as_str(),
            Some(_) => return Err("Expected query string".into()),
        };
        if query.len() > 1024 {
            return Err("Resource suggestion query too long".into());
        }
        let result = opened
            .lifecycle
            .try_lock()
            .map_err(|e| match e {
                std::sync::TryLockError::WouldBlock => "Agent session is busy".to_owned(),
                std::sync::TryLockError::Poisoned(_) => "Previous agent worker panicked; reopen the session".to_owned(),
            })?
            .resource_suggestions(query);
        if result["state"] == "none" {
            opened.prepared = false;
        }
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_turn(
        &mut self,
        conn: u64,
        id: String,
        instance: u64,
        place: Place,
        provider: Provider,
        p: &Value,
        inputs: UnboundedSender<Input>,
    ) -> Result<Value, String> {
        #[cfg(test)]
        let config_override = self.config_override.clone();
        let opened = self.owned(conn, &id, instance, &place)?;
        let Place { path, root, profile } = place;
        let prompt = p["text"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Missing text")?
            .to_owned();
        if prompt.trim_start().starts_with('/') && p["images"].as_array().is_some_and(|v| !v.is_empty()) {
            return Err("Send images with a message, not a slash command".into());
        }
        let interactive = p["interactive"] == true;
        let stage = stage_command::Command::for_prompt(&prompt, opened)?;
        let local_stage = stage.is_some();
        if !local_stage && !interactive && opened.prepared {
            let mut life = opened
                .lifecycle
                .lock()
                .map_err(|_| "Previous agent worker panicked; reopen the session")?;
            life.release_unless(&provider);
            if life.holds_resources() {
                return Ok(json!({"preparedWaiting": true}));
            }
            opened.prepared = false;
        }
        let lifecycle = opened.lifecycle.clone();
        let discard = Arc::<AtomicBool>::default();
        opened.discard = discard.clone();
        let cancel = Arc::<AtomicBool>::default();
        let mut images = Self::attachments(p, &provider)?;
        let (answers, rx) = mpsc::sync_channel(1);
        let mut ui = Bridge {
            generation: opened.generation.clone(),
            inputs,
            conn,
            instance,
            tasks: Tasks {
                session_id: id.clone(),
                dir: profile.join("tasks"),
            },
            cancel: cancel.clone(),
            rx,
            token: 0,
            local: None,
            review_cancel: Arc::default(),
            interactive,
            admitted: false,
        };
        let turn = Turn {
            review_cancel: ui.review_cancel.clone(),
            instance,
            conn,
            cancel: cancel.clone(),
            pending: None,
            answers,
            interrupt: Box::new(provider.interrupt()),
            completed: false,
        };
        std::thread::Builder::new()
            .name("agent-turn".into())
            .stack_size(4 * 1024 * 1024)
            .spawn(move || {
                let (outcome, prepared) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut lifecycle = match lifecycle.lock() {
                        Ok(guard) => guard,
                        Err(_) => return (Err("Previous agent worker panicked; reopen the session".into()), false),
                    };
                    if cancel.load(Ordering::Acquire) {
                        if !local_stage {
                            lifecycle.cancel_preparation(&mut ui);
                        }
                        let prepared = lifecycle.holds_resources();
                        return (Err("Cancelled".into()), prepared);
                    }
                    // A broken transcript or rejected new hook config must never prevent stopping an owned job.
                    let outcome = if let Some(stage) = &stage {
                        #[cfg(test)]
                        let config =
                            config_override.or_else(|| std::env::var_os("REFRAME_AGENT_CONFIG").map(PathBuf::from));
                        #[cfg(not(test))]
                        let config = std::env::var_os("REFRAME_AGENT_CONFIG").map(PathBuf::from);
                        let input = reframe_agent::TurnInput {
                            prompt: &prompt,
                            root: &root,
                            path: &path,
                            provider,
                            cancel: cancel.clone(),
                            config: config.as_deref(),
                        };
                        stage.run(&mut lifecycle, input, &mut ui)
                    } else if let Some(result) = lifecycle.job_control(&prompt) {
                        result.and_then(|text| ui.local(&text))
                    } else {
                        #[cfg(test)]
                        let config =
                            config_override.or_else(|| std::env::var_os("REFRAME_AGENT_CONFIG").map(PathBuf::from));
                        #[cfg(not(test))]
                        let config = std::env::var_os("REFRAME_AGENT_CONFIG").map(PathBuf::from);
                        let input = reframe_agent::TurnInput {
                            prompt: &prompt,
                            root: &root,
                            path: &path,
                            provider,
                            cancel: cancel.clone(),
                            config: config.as_deref(),
                        };
                        match lifecycle.open_input(input, &mut ui) {
                            Ok(None) => Ok(()),
                            Ok(Some(mut session)) => {
                                let result = session.turn_with_images(&prompt, &mut images, &mut ui);
                                let _ = ui.status(session.status());
                                lifecycle.close_turn(session);
                                result
                            }
                            Err(e) => Err(e),
                        }
                    };
                    if ui.cancel.load(Ordering::Acquire) && !local_stage {
                        lifecycle.cancel_preparation(&mut ui);
                    } else if discard.load(Ordering::Acquire) && lifecycle.cancel_preparation(&mut ui) {
                        ui.local = Some(DISCARDED.into());
                    }
                    let prepared = lifecycle.holds_resources();
                    (outcome, prepared)
                }))
                .unwrap_or_else(|_| {
                    (
                        Err("Agent turn panicked; inspect side effects before retrying".into()),
                        false,
                    )
                });
                // The router owns the lease beyond this command; never retain a worker reference
                // across completion, so an immediately following switch can release it.
                drop(stage);
                let error = if ui.cancel.load(Ordering::Acquire) {
                    Some("Cancelled; inspect any actions already started before retrying".to_owned())
                } else {
                    outcome.err()
                };
                let admitted = ui.admitted || error.is_none();
                let _ = ui.event(json!({
                    "kind": "done",
                    "error": error,
                    "local": ui.local,
                    "prepared": prepared,
                    "stage": local_stage,
                    "admitted": admitted
                }));
            })
            .map_err(|e| e.to_string())?;
        self.turns.insert(id, turn);
        Ok(json!(true))
    }
}
struct Bridge {
    generation: Arc<AtomicBool>,
    inputs: UnboundedSender<Input>,
    conn: u64,
    instance: u64,
    tasks: Tasks,
    cancel: Arc<AtomicBool>,
    review_cancel: Arc<std::sync::atomic::AtomicU64>,
    rx: mpsc::Receiver<(u64, Value)>,
    token: u64,
    local: Option<String>,
    interactive: bool,
    admitted: bool,
}
impl Bridge {
    fn interact(&mut self, mut data: Value) -> Result<Value, String> {
        if !self.interactive {
            return Err("Interactive prompt unavailable".into());
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.token = NEXT.fetch_add(1, Ordering::Relaxed);
        data["token"] = json!(self.token);
        let kind = Interaction::from_event(&data).ok_or("Unknown interaction")?;
        if data["view"]["action"] == "audit-preview" {
            self.review_cancel.store(self.token, Ordering::Release);
        }
        self.event(data)?;
        // Stop sends a sentinel, and disposing the session disconnects the sender.
        let reply = match kind.timeout() {
            Some(wait) => self.rx.recv_timeout(wait),
            None => self.rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match reply {
            Err(mpsc::RecvTimeoutError::Timeout) if kind == Interaction::Recommendation => Ok(Value::Null),
            Ok((token, response)) if self.token == token && !self.cancel.load(Ordering::Acquire) => Ok(response),
            _ => {
                self.cancel.store(true, Ordering::Release);
                Err("Interaction cancelled or timed out".into())
            }
        }
    }
    fn event(&self, data: Value) -> Result<(), String> {
        self.inputs
            .send(Input::Agent(Event {
                turn: self.cancel.clone(),
                conn: self.conn,
                id: self.tasks.session_id.clone(),
                instance: self.instance,
                data,
                adopt: None,
            }))
            .map_err(|_| "Host closed".into())
    }
    fn adopt(&self, adopted: AdoptedSession, data: Value) -> Result<(), String> {
        self.inputs
            .send(Input::Agent(Event {
                turn: self.cancel.clone(),
                conn: self.conn,
                id: self.tasks.session_id.clone(),
                instance: self.instance,
                data,
                adopt: Some(adopted),
            }))
            .map_err(|_| "Host closed".into())
    }
}
impl reframe_agent::ReviewSeat for crate::audit::PlanSeat {
    fn destination(&self) -> (&str, &str) {
        (self.provider, self.model)
    }
}
impl Ui for Bridge {
    fn interactive(&self) -> bool {
        self.interactive
    }
    fn interviews_allowed(&self) -> bool {
        self.interactive
    }
    fn review_cancelled(&self) -> bool {
        self.review_cancel.load(Ordering::Acquire) != self.token
    }
    fn review_finished(&mut self) -> bool {
        let completed = self
            .review_cancel
            .compare_exchange(self.token, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        let _ = self.event(json!({"kind":"review_finished","token":self.token}));
        completed
    }
    fn review_broker(&self) -> bool {
        true
    }
    fn review_seat(&self) -> Result<Option<Box<dyn reframe_agent::ReviewSeat>>, String> {
        let profile = self.tasks.dir.parent().ok_or("Missing review profile")?;
        let seat = crate::audit::admit_plan(profile, &self.tasks.session_id)?;
        Ok(Some(Box::new(seat)))
    }
    fn language_notice(&self) -> Arc<dyn Fn(String) + Send + Sync> {
        let inputs = self.inputs.downgrade();
        let turn = self.generation.clone();
        let conn = self.conn;
        let id = self.tasks.session_id.clone();
        let instance = self.instance;
        Arc::new(move |text| {
            if let Some(tx) = inputs.upgrade() {
                let _ = tx.send(Input::Agent(Event {
                    turn: turn.clone(),
                    conn,
                    id: id.clone(),
                    instance,
                    data: json!({"kind":"lsp_notice","sessionEvent":true,"seconds":8,"text":text}),
                    adopt: None,
                }));
            }
        })
    }
    fn job_notice(&self) -> reframe_agent::JobNotice {
        let inputs = self.inputs.downgrade();
        let turn = self.generation.clone();
        let conn = self.conn;
        let id = self.tasks.session_id.clone();
        let instance = self.instance;
        Arc::new(move |text, terminal| {
            if let Some(tx) = inputs.upgrade() {
                let _ = tx.send(Input::Agent(Event {
                    turn: turn.clone(),
                    conn,
                    id: id.clone(),
                    instance,
                    data: json!({"kind":"job","text":text,"terminal":terminal}),
                    adopt: None,
                }));
            }
        })
    }
    fn status(&mut self, status: Value) -> Result<(), String> {
        self.event(status)
    }
    fn local(&mut self, text: &str) -> Result<(), String> {
        if text.len() > 64 * 1024 {
            return Err("Local result too large for chat; use the recovery CLI".into());
        }
        self.local = Some(text.into());
        Ok(())
    }
    fn turn_admitted(&mut self) {
        if !self.admitted {
            self.admitted = true;
            let _ = self.event(json!({"kind": "admitted"}));
        }
    }
    fn delta(&mut self, text: &str) -> Result<(), String> {
        if self.cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        self.event(json!({"kind":"delta","text":text}))
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        if !self.interactive {
            return false;
        }
        self.interact(json!({"kind":"approve","name":name,"input":input}))
            .is_ok_and(|v| v == true)
    }
    fn lsp_setup(&mut self, view: Value) -> Result<Value, String> {
        self.interact(json!({"kind":"lsp_setup","view":view}))
    }
    fn search_setup(&mut self, view: Value) -> Result<Value, String> {
        self.interact(json!({"kind":"search_setup","view":view}))
    }
    fn interview(&mut self, view: Value) -> Result<Value, String> {
        self.interact(json!({"kind":"question","view":view}))
    }
    fn plan_review(&mut self, view: Value) -> Result<Value, String> {
        self.interact(json!({"kind":"plan_review","view":view}))
    }
    fn schemas(&self) -> Vec<Value> {
        let response = threads::answer(&json!({"id":1,"method":"tools/list"}), Some(&self.tasks), &mut |_| {
            false
        })
        .unwrap_or_default();
        response["result"]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| json!({"name":t["name"],"description":t["description"],"input_schema":t["inputSchema"]}))
            .collect()
    }
    fn call(&mut self, name: &str, input: &Value) -> Result<String, String> {
        let message = json!({"id":1,"method":"tools/call","params":{"name":name,"arguments":input}});
        let reply = threads::answer(&message, Some(&self.tasks), &mut |bytes| {
            let Ok(payload) = serde_json::from_slice::<Value>(bytes) else {
                return false;
            };
            !self.cancel.load(Ordering::Acquire) && self.event(json!({"kind":"thread","payload":payload})).is_ok()
        })
        .ok_or("Thread tool returned no answer")?;
        let result = &reply["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .ok_or("Invalid thread tool result")?
            .to_owned();
        if result["isError"] == true {
            Err(text)
        } else {
            Ok(text)
        }
    }
}

#[cfg(test)]
mod interaction_tests {
    use super::*;

    #[test]
    fn only_a_dispatched_current_turn_approval_can_be_answered_once() {
        let mut agents = Agents::default();
        let (answers, rx) = mpsc::sync_channel(1);
        let (tx, _events) = tokio::sync::mpsc::unbounded_channel();
        let cancel = Arc::<AtomicBool>::default();
        agents.turns.insert(
            "tile".into(),
            Turn {
                instance: 1,
                conn: 2,
                cancel: cancel.clone(),
                review_cancel: Arc::default(),
                pending: None,
                answers,
                interrupt: Box::new(|| {}),
                completed: false,
            },
        );
        let answer = |agents: &mut Agents, token: u64| {
            agents.request(
                2,
                "answer",
                &json!({"sessionId":"tile","instance":1,"token":token,"approved":true}),
                tx.clone(),
            )
        };
        let event = |turn, data| Event {
            conn: 2,
            id: "tile".into(),
            instance: 1,
            turn,
            data,
            adopt: None,
        };
        assert!(answer(&mut agents, 17).is_err());
        assert!(agents.event(event(Arc::default(), json!({"kind":"done"}))).is_none());
        assert!(agents
            .event(event(cancel, json!({"kind":"approve","token":17})))
            .is_some());
        assert!(answer(&mut agents, 16).is_err());
        assert!(answer(&mut agents, 17).is_ok());
        assert_eq!(rx.try_recv().unwrap(), (17, json!(true)));
        assert!(answer(&mut agents, 17).is_err());
        let current = agents.turns["tile"].cancel.clone();
        assert!(agents
            .event(event(current, json!({"kind":"question","token":18})))
            .is_some());
        assert!(answer(&mut agents, 18).is_err());
        let response = json!({"sessionId":"tile","instance":1,"token":18,"responses":[{"selected":[0]}]});
        assert!(agents.request(2, "respond", &response, tx.clone()).is_ok());
        assert_eq!(rx.try_recv().unwrap(), (18, response["responses"].clone()));
        assert!(agents.request(2, "respond", &response, tx.clone()).is_err());
        let current = agents.turns["tile"].cancel.clone();
        assert!(agents
            .event(event(current, json!({"kind":"plan_review","token":19})))
            .is_some());
        let review = json!({"sessionId":"tile","instance":1,"token":19,"responses":{"outcome":"leave"}});
        assert!(answer(&mut agents, 19).is_err());
        assert!(agents.request(2, "respond", &review, tx.clone()).is_err());
        assert!(agents.request(2, "review", &review, tx.clone()).is_ok());
        assert_eq!(rx.try_recv().unwrap(), (19, review["responses"].clone()));
        assert!(agents.request(2, "review", &review, tx.clone()).is_err());
        agents.turns["tile"].review_cancel.store(20, Ordering::Release);
        let cancel_review = |agents: &mut Agents, token: u64| {
            agents.request(
                2,
                "cancelReview",
                &json!({"sessionId":"tile","instance":1,"token":token}),
                tx.clone(),
            )
        };
        assert!(cancel_review(&mut agents, 19).is_err());
        assert!(cancel_review(&mut agents, 20).is_ok());
        assert!(cancel_review(&mut agents, 20).is_err());
        assert!(!agents.turns["tile"].cancel.load(Ordering::Acquire));
        assert!(rx.try_recv().is_err());
        for kind in [Interaction::Plan, Interaction::Question] {
            assert_eq!(kind.timeout(), None);
        }
        assert_eq!(Interaction::Approval.timeout(), Some(Duration::from_secs(300)));
        agents.dispose("tile", Some(1));
        assert_eq!(rx.try_recv().unwrap(), (0, Value::Null));
    }
}

#[cfg(test)]
#[path = "agent_resource_tests.rs"]
mod resource_tests;
