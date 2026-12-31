//! Logical-session hooks, adapted from OpenClaude src/utils/hooks.ts @ 2fb88b8.
//! Keep approved end hooks, startup status and bounded rendered maps between host turns.
use super::*;
use resource_prepare::{manual, released_status, Command, Offered, Outcome, APPROVAL_NEEDED, FOREGROUND_ONLY};

/// Refusal of a message that is not the user's own while a preparation waits for one. Nothing was started or used:
/// the client keeps the message queued.
pub const PREPARED_WAITING: &str =
    "MCP resources are prepared for the user's next message; this message was not started";

/// One submitted input of an idle conversation. All of it comes from the client's own record of the conversation.
pub struct TurnInput<'a> {
    pub prompt: &'a str,
    pub root: &'a Path,
    pub path: &'a Path,
    pub provider: Provider,
    pub cancel: Arc<AtomicBool>,
    pub config: Option<&'a Path>,
}

/// An approved session with its connections, held between `/mcp prepare` and the next message of the user. It is
/// the only writer of the conversation meanwhile, and does not depend on the request that created it.
struct Prepared {
    session: Session,
    config: Option<PathBuf>,
}

const OUTDATED: &str =
    "Settings, instructions, the model or a server connection changed. The preparation was released.";
const CHANGED: &str = "Settings, instructions or a server changed during preparation; nothing is prepared";
const NOT_OURS: &str =
    "The preparation was made for another model, effort or conversation and was released. /mcp prepare";
const RELEASED: &str = "Released the prepared MCP resources.";
const NOT_PREPARED: &str = "No MCP resources were prepared.";

/// The new state for the composer. `text` only if the user should read it.
fn report(ui: &mut dyn Ui, mut status: Value, text: Option<&str>) -> Result<(), String> {
    if let Some(fields) = status.as_object_mut() {
        fields.remove("items");
        fields.remove("text");
    }
    if let Some(text) = text {
        status["text"] = json!(text);
    }
    ui.status(status)
}

/// Checked before anything is asked or released.
fn require_servers(root: &Path, config: Option<&Path>) -> Result<(), String> {
    let settings = settings::Snapshot::load(root, &settings::home()?, config)?;
    let servers = settings.config["mcpServers"].as_object();
    if servers.is_none_or(|servers| servers.is_empty()) {
        return Err("No MCP servers in the trusted agent configuration; nothing to prepare".into());
    }
    Ok(())
}

/// Built-in commands that use neither the model nor an MCP server. With other arguments most of these names are an
/// ordinary message to the model.
fn local(prompt: &str) -> bool {
    let (name, args) = prompt
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((prompt.trim(), ""));
    match name {
        "/model" | "/effort" | "/export" | "/repomap" | "/search" | "/lsp" | "/diagnostics" | "/reload-plugins" => true,
        "/status" | "/models" | "/context" | "/usage" | "/skills" | "/commands" | "/tasks" | "/todos" | "/clear" => {
            args.is_empty()
        }
        _ => false,
    }
}

impl Prepared {
    /// Settings, policy and instructions are still the approved ones, and no server was lost. An outdated resource
    /// list does not matter here: the message that uses it lists again, with a new approval.
    fn current(&mut self) -> bool {
        self.session.resources.is_prepared() && self.session.approval_current() && !self.session.preparation_lost()
    }

    fn belongs_to(&self, input: &TurnInput) -> bool {
        self.session.history.launch_root() == input.root
            && std::path::absolute(input.path).is_ok_and(|path| path == self.session.transcript)
            && self.uses(&input.provider)
            && self.config.as_deref() == input.config
    }

    /// Both sides are resolved, so an alias of the same model with its default effort is no change.
    fn uses(&self, provider: &Provider) -> bool {
        let approved = &self.session.provider;
        approved.name == provider.name && approved.model == provider.model && approved.effort == provider.effort
    }
}

/// Shared with the running session, so a move inside a turn is not lost when the turn ends.
#[derive(Default)]
pub(crate) struct Workspace {
    root: Option<PathBuf>,
    lease: Option<Arc<worktree::Lease>>,
    end: Option<(process::Extensions, Value)>,
    /// Whether the last approved configuration had a WorktreeRemove hook. Shown, never run from.
    remove_hook: Option<bool>,
}
pub(crate) type Anchor = Arc<std::sync::Mutex<Workspace>>;

fn lock(anchor: &Anchor) -> std::sync::MutexGuard<'_, Workspace> {
    anchor.lock().unwrap_or_else(|e| e.into_inner())
}

impl Session {
    /// End hooks must not run in a directory the session already left.
    pub(super) fn sync_workspace(&self) {
        let Some(anchor) = &self.anchor else { return };
        let mut shared = lock(anchor);
        shared.root = Some(self.root.clone());
        shared.lease = self.worktree_lease();
        shared.remove_hook = Some(self.extensions.has_worktree_remove());
        shared.end = self
            .extensions
            .end_hooks()
            .map(|hooks| (hooks, self.hook_payload(json!({}))));
    }

    /// For the exit preview only. None before any configuration was approved while this
    /// conversation was open. Removing asks the hooks of the turn that does it.
    pub(super) fn remove_hook_known(&self) -> Option<bool> {
        if self.configured {
            Some(self.extensions.has_worktree_remove())
        } else {
            self.remove_hook
        }
    }
}

pub struct Lifecycle {
    prepared: Option<Prepared>,
    /// A preparation was released where no client could be told. The next input reports it.
    outdated: bool,
    /// States and counts of the servers that ran last, for the status after their release.
    last: Option<Outcome>,
    offered: Offered,
    maps: repomap::Cache,
    language: lsp::Service,
    web: web::Cache,
    jobs: process::background::Jobs,
    transcript: Option<PathBuf>,
    lease: std::sync::Weak<fs::File>,
    writer: std::sync::Weak<()>,
    source: &'static str,
    started: Option<Result<(), String>>,
    workspace: Anchor,
}

impl Lifecycle {
    pub fn new(resume: bool) -> Self {
        Self {
            prepared: None,
            outdated: false,
            last: None,
            offered: Default::default(),
            maps: Default::default(),
            language: Default::default(),
            web: Default::default(),
            jobs: Default::default(),
            transcript: None,
            lease: Default::default(),
            writer: Default::default(),
            source: if resume { "resume" } else { "startup" },
            started: None,
            workspace: Default::default(),
        }
    }

    /// Only the same open instance can reuse the lock held by a running command.
    /// A weak writer token prevents two live turn writers sharing that lock.
    pub fn resume_turn(
        &mut self,
        root: &Path,
        path: &Path,
        provider: Provider,
        cancel: Arc<AtomicBool>,
    ) -> Result<Session, String> {
        let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
        if self.writer.upgrade().is_some() || self.transcript.as_ref().is_some_and(|p| p != &absolute) {
            return Err("Session writer busy or transcript changed".into());
        }
        let mut session = Session::open_unconfigured(root, &absolute, true, provider, cancel, self.lease.upgrade())?;
        if let Err(error) = session.initialize() {
            self.retain_workspace(&session);
            self.retire_language();
            return Err(error);
        }
        // An exit preview never calls `start`, and must still see what runs in the checkout.
        session.jobs = self.jobs.clone();
        session.remove_hook = lock(&self.workspace).remove_hook;
        self.writer = Arc::downgrade(&session.writer);
        Ok(session)
    }

    /// Keep the session's checkout reserved while no turn runs. Call it before dropping any
    /// session this instance opened, also after an error or before `start`.
    pub fn retain_workspace(&mut self, session: &Session) {
        if self.transcript.as_ref().is_some_and(|p| p != &session.transcript) {
            return;
        }
        let mut shared = lock(&self.workspace);
        if shared.root.as_ref().is_some_and(|root| root != &session.root) {
            // Opened somewhere else than the last turn ended, for example because the checkout is gone.
            let _ = self.language.relocate();
            self.maps.clear();
            self.last = None;
            shared.end = None;
            shared.remove_hook = None;
        }
        shared.root = Some(session.root.clone());
        shared.lease = session.worktree_lease();
    }

    pub fn start(&mut self, session: &mut Session) -> Result<(), String> {
        if !session.configured {
            return Err("Session settings not loaded".into());
        }
        // A failed command may already have side effects. Keep failure sticky
        // for this open instance rather than replaying it on the next prompt.
        self.started.get_or_insert_with(|| {
            let context = session.hook("SessionStart", json!({"source":self.source, "model":session.provider.model}))?.context;
            if !context.is_empty() {
                let message = json!({"role":"user","content":format!("<system-reminder>Session hook context, not a user request or approval:\n{context}\n</system-reminder>")});
                session.history.append(&session.provider.name, message, "agent_hook")?;
            }
            Ok(())
        }).clone()?;
        if self.transcript.as_ref().is_some_and(|p| p != &session.transcript) {
            return Err("Session transcript changed".into());
        }
        self.retain_workspace(session);
        self.transcript = Some(session.transcript.clone());
        self.lease = Arc::downgrade(&session.history.lease);
        self.writer = Arc::downgrade(&session.writer);
        session.jobs = self.jobs.clone();
        session.resources.offered = self.offered.clone();
        session.maps = self.maps.clone();
        session.language = self.language.clone();
        session.web = self.web.clone();
        session.anchor = Some(self.workspace.clone());
        session.sync_workspace();
        Ok(())
    }

    /// Everything a client with one session per turn does before `turn_with_images`. `None`: an `/mcp` command that
    /// is complete without a turn. Otherwise the caller owns the session for one turn and hands it to `close_turn`
    /// afterwards, which releases its connections.
    ///
    /// After `/mcp prepare` the client checks its cancellation once more, before it reports the end of the request
    /// and while it still holds this `Lifecycle`, and calls `cancel_preparation` if it was cancelled. Later the
    /// request and its cancellation flag have no effect on the preparation.
    pub fn open_input(&mut self, input: TurnInput, ui: &mut dyn Ui) -> Result<Option<Session>, String> {
        self.release_outdated();
        if std::mem::take(&mut self.outdated) {
            self.report(ui, Some(OUTDATED))?;
        }
        let command = Command::of(input.prompt);
        // Those two end the old preparation anyway.
        if !matches!(command, Some(Command::Prepare { .. } | Command::Discard))
            && self.prepared.as_ref().is_some_and(|held| !held.belongs_to(&input))
        {
            self.discard_resources();
            self.report(ui, Some(NOT_OURS))?;
        }
        match command {
            Some(Command::Prepare { .. } | Command::Discard) if !manual(ui) => return Err(FOREGROUND_ONLY.into()),
            Some(Command::Prepare { .. }) => return self.prepare(input, ui).map(|()| None),
            Some(Command::Discard) => {
                let released = self.cancel_preparation(ui);
                return ui.local(if released { RELEASED } else { NOT_PREPARED }).map(|()| None);
            }
            // Without a preparation nothing has to wait, and no session is opened to show what is known.
            Some(command) if command.is_passive() && (manual(ui) || self.prepared.is_none()) => {
                return self.show(&command, &input, ui).map(|()| None);
            }
            _ if self.prepared.is_some() && !manual(ui) => return Err(PREPARED_WAITING.into()),
            Some(_) if !manual(ui) => return Err(APPROVAL_NEEDED.into()),
            _ => {}
        }
        if let Some(held) = self.prepared.take() {
            let mut session = held.session;
            session.provider = input.provider;
            session.cancel = input.cancel;
            let ready = self
                .report(ui, None)
                .and_then(|()| session.active())
                .and_then(|()| ui.status(session.status()));
            if let Err(error) = ready {
                self.close_turn(session);
                return Err(error);
            }
            return Ok(Some(session));
        }
        self.open_session(input, ui).map(Some)
    }

    /// A passive `/mcp` command. Asks nothing, runs no hook and starts no server.
    fn show(&mut self, command: &Command, input: &TurnInput, ui: &mut dyn Ui) -> Result<(), String> {
        if let Some(held) = &mut self.prepared {
            return held.session.resource_control(input.prompt, ui).unwrap_or(Ok(()));
        }
        if *command != Command::Status {
            return ui.local(&command.usage());
        }
        let last = self.last.as_ref().filter(|last| last.belongs_to(input.path));
        ui.local(&released_status(input.root, input.config, last))
    }

    /// Ends the turn of a session from `open_input`: keeps what its servers reported for the status and releases
    /// their connections.
    pub fn close_turn(&mut self, mut session: Session) {
        self.retain_workspace(&session);
        self.last = session.take_outcome();
    }

    fn open_session(&mut self, input: TurnInput, ui: &mut dyn Ui) -> Result<Session, String> {
        let mut session = self.resume_turn(input.root, input.path, input.provider, input.cancel)?;
        let opened = ui
            .status(session.status())
            .and_then(|()| session.configure(input.config, ui))
            .and_then(|()| self.start(&mut session));
        if let Err(error) = opened {
            self.retain_workspace(&session);
            self.retire_language();
            return Err(error);
        }
        Ok(session)
    }

    /// Replaces an earlier preparation, whose servers stop first. Whatever fails, nothing is held afterwards and the
    /// client is told so.
    fn prepare(&mut self, input: TurnInput, ui: &mut dyn Ui) -> Result<(), String> {
        require_servers(input.root, input.config)?;
        if self.prepared.is_some() {
            self.cancel_preparation(ui);
        }
        let cancel = input.cancel.clone();
        let mut result = self.hold(input, ui);
        if result.is_ok() && cancel.load(Ordering::Acquire) {
            result = Err("Cancelled; nothing is prepared".into());
        }
        if result.is_err() {
            self.cancel_preparation(ui);
        }
        result
    }

    fn hold(&mut self, input: TurnInput, ui: &mut dyn Ui) -> Result<(), String> {
        let config = input.config.map(Path::to_owned);
        let mut session = self.open_session(input, ui)?;
        if let Err(error) = session.prepare_listing(ui) {
            self.close_turn(session);
            return Err(error);
        }
        // The request ends now. Its flag is also set when the client merely drops it.
        session.cancel = Arc::default();
        let mut held = Prepared { session, config };
        if !held.current() {
            return Err(CHANGED.into());
        }
        let status = held.session.preparation();
        self.prepared = Some(held);
        self.outdated = false;
        let text = status["text"].as_str().unwrap_or_default().to_owned();
        report(ui, status, None)?;
        ui.local(&text)
    }

    fn report(&mut self, ui: &mut dyn Ui, text: Option<&str>) -> Result<(), String> {
        report(ui, self.resource_suggestions(""), text)
    }

    /// Lets go of a preparation that could not serve a message any more. Reads settings and instructions,
    /// but starts nothing.
    fn release_outdated(&mut self) {
        if self.prepared.as_mut().is_some_and(|held| !held.current()) {
            self.outdated = self.discard_resources();
        }
    }

    /// Lets go of a preparation for another model or effort. The client normally discards it with the change; this
    /// keeps it from holding up or serving a message even if it did not.
    pub fn release_unless(&mut self, provider: &Provider) {
        if self.prepared.as_ref().is_some_and(|held| !held.uses(provider)) {
            self.outdated = self.discard_resources();
        }
    }

    /// Whether a message that is not the user's own has to wait, see `PREPARED_WAITING`. First releases a preparation
    /// that is outdated or lost a server, so that it cannot block the queue.
    pub fn holds_resources(&mut self) -> bool {
        self.release_outdated();
        self.prepared.is_some()
    }

    /// Releases the prepared session, its connections and its hold on the transcript, for a client that is closing or
    /// gone. True if there was one.
    pub fn discard_resources(&mut self) -> bool {
        let Some(held) = self.prepared.take() else {
            return false;
        };
        self.close_turn(held.session);
        true
    }

    /// `discard_resources` for a client that is still there. Always reports that nothing is prepared.
    pub fn cancel_preparation(&mut self, ui: &mut dyn Ui) -> bool {
        let released = self.discard_resources();
        self.outdated = false;
        // It is released whether or not the client can still show it.
        let _ = self.report(ui, None);
        released
    }

    /// Completion for the text after `@`, and the same again when a row is chosen. `state` is `none`, `ready` or
    /// `changed`. Rows are only offered while the settings, policy and instructions are the approved ones; otherwise
    /// the preparation ends here and `text` says why. Starts nothing.
    pub fn resource_suggestions(&mut self, query: &str) -> Value {
        let Some(held) = &mut self.prepared else {
            return json!({"kind":"mcp_prepared","state":"none","items":[]});
        };
        let found = held.session.resource_suggestions(query);
        if !held.session.resources.is_prepared() {
            self.outdated = self.discard_resources();
        }
        found
    }

    /// `Session::console_input` for a client that keeps one session, with the same preparation. When a preparation
    /// or a direct `/mcp` command ends, the servers of the session stop, and the next message that could use one needs
    /// a new setup approval.
    ///
    /// The session may be fresh from `Session::open`. The first input that needs more than the client itself then
    /// configures and starts it; `/jobs`, `/mcp status`, `/mcp help`, `/mcp discard` and refusals do not. A refused
    /// setup is asked for again with the next such input, but a failed start stays failed, see `start`.
    pub fn console_input(
        &mut self,
        session: &mut Session,
        config: Option<&Path>,
        prompt: &str,
        images: &mut Attachments,
        ui: &mut dyn Ui,
    ) -> Result<(), String> {
        if !self.writer.ptr_eq(&Arc::downgrade(&session.writer)) {
            let other = self.transcript.as_ref().is_some_and(|path| path != &session.transcript);
            if other || self.prepared.is_some() || self.writer.upgrade().is_some() {
                return Err("This session is not the writer of the conversation".into());
            }
            self.writer = Arc::downgrade(&session.writer);
        }
        // A job can be stopped whatever state the settings are in.
        if let Some(result) = self.job_control(prompt) {
            return ui.local(&result?);
        }
        if session.resources.is_prepared() && (!session.approval_current() || session.preparation_lost()) {
            session.release_prepared();
            report(ui, session.resource_suggestions(""), Some(OUTDATED))?;
        }
        let command = Command::of(prompt);
        match &command {
            Some(Command::Prepare { .. } | Command::Discard) if !manual(ui) => return Err(FOREGROUND_ONLY.into()),
            Some(Command::Discard) => {
                let released = self.cancel_console(session, ui);
                return ui.local(if released { RELEASED } else { NOT_PREPARED });
            }
            Some(Command::Status) if session.resources.setup_due || !session.configured => {
                let last = session.resources.last.as_ref();
                return ui.local(&released_status(session.history.launch_root(), config, last));
            }
            Some(command) if command.is_passive() => {
                return session.resource_control(prompt, ui).unwrap_or(Ok(()));
            }
            Some(_) if !manual(ui) => return Err(APPROVAL_NEEDED.into()),
            _ => {}
        }
        // Before anything is asked, because no approval could change it.
        if let Some(Err(error)) = &self.started {
            return Err(error.clone());
        }
        if let Some(Command::Prepare { reconnect }) = command {
            return self.prepare_console(session, config, reconnect, ui);
        }
        // Of the other commands only list, templates and read are left. Each is an operation of its own.
        let direct = command.is_some();
        let due = session.resources.setup_due && !local(prompt) || direct && !session.approval_current();
        if !session.configured || due {
            self.set_up_console(session, config, ui)?;
        } else if self.started.is_none() {
            self.start(session).inspect_err(|_| session.release_prepared())?;
        }
        let prepared = session.resources.is_prepared();
        let result = session.console_input(prompt, images, ui);
        if prepared || direct {
            // Whatever the result, and after any retry, which needed the same connections.
            session.release_prepared();
            if prepared {
                let _ = report(ui, session.resource_suggestions(""), None);
            }
        } else {
            // From a mention in this message. The connections are those of the ordinary setup.
            session.resources.clear();
        }
        result
    }

    /// Ends a preparation of the console session and its connections, for `/mcp discard` and for the line editor.
    /// Always reports that nothing is prepared. True if something was.
    pub fn cancel_console(&mut self, session: &mut Session, ui: &mut dyn Ui) -> bool {
        let released = session.resources.is_prepared();
        if released {
            session.release_prepared();
        }
        let _ = report(ui, session.resource_suggestions(""), None);
        released
    }

    /// The first preparation may use the connections approved at the start. Any later one sets up anew. Whatever
    /// fails, a refusal included, leaves the servers stopped.
    fn prepare_console(
        &mut self,
        session: &mut Session,
        config: Option<&Path>,
        reconnect: bool,
        ui: &mut dyn Ui,
    ) -> Result<(), String> {
        require_servers(session.history.launch_root(), config)?;
        let usable = !reconnect
            && session.configured
            && self.started.is_some()
            && !session.resources.is_prepared()
            && !session.resources.setup_due
            && session.approval_current()
            && !session.extensions.lost_connection(&session.cancel);
        let result = if usable {
            Ok(())
        } else {
            self.set_up_console(session, config, ui)
        };
        let result = result.and_then(|()| session.prepare_listing(ui)).and_then(|()| {
            session.active()?;
            if !session.approval_current() || session.preparation_lost() {
                return Err(CHANGED.into());
            }
            let status = session.preparation();
            let text = status["text"].as_str().unwrap_or_default().to_owned();
            report(ui, status, None)?;
            ui.local(&text)
        });
        if result.is_err() {
            session.release_prepared();
            let _ = report(ui, session.resource_suggestions(""), None);
        }
        result
    }

    /// `Session::configure` for the settings and instructions of now, for the first time or once more. The old servers
    /// stop before anything is asked. The old hooks and instructions stay until the setup is approved, but without that
    /// approval the session is not configured and runs nothing. History, files, jobs and the model choice are untouched.
    fn set_up_console(&mut self, session: &mut Session, config: Option<&Path>, ui: &mut dyn Ui) -> Result<(), String> {
        session.release_prepared();
        if session.needs_recovery {
            return Err("Interrupted tool batch; inspect the session before starting its servers again".into());
        }
        // Read before the approval. A later change makes the approval outdated instead of joining it.
        let system = session
            .system_prompt(&session.root)
            .map_err(|error| format!("{error}. MCP servers stay stopped and nothing was sent"))?;
        let old_system = std::mem::replace(&mut session.system, system);
        // Taken out, so that hooks which are no longer configured do not outlive the approval.
        let stopped = std::mem::take(&mut session.extensions);
        session.configured = false;
        if let Err(error) = session.configure(config, ui) {
            session.extensions = stopped;
            session.system = old_system;
            return Err(format!("{error}. MCP servers stay stopped and nothing was sent"));
        }
        session.resources.setup_due = false;
        // Runs the start hooks once for this conversation. Later it only refreshes the end hooks.
        self.start(session).inspect_err(|_| session.release_prepared())
    }

    pub fn retire_language(&self) {
        self.language.close();
    }

    pub fn jobs(&self) -> process::background::Jobs {
        self.jobs.clone()
    }

    pub fn job_control(&self, prompt: &str) -> Option<Result<String, String>> {
        process::background::arguments(prompt).map(|args| self.jobs.control(args))
    }

    /// Inspect the current writer without acquiring or consuming its preparation.
    pub fn prepared_session(&self) -> Option<&Session> {
        self.prepared.as_ref().map(|held| &held.session)
    }

    /// Run one explicit local stage update without consuming a waiting MCP preparation.
    pub fn prepared_stage_update(
        &mut self,
        input: &TurnInput<'_>,
        stage: Option<&StageSession>,
        host: &dyn reframe_stage::HostServices,
        ui: &mut dyn Ui,
    ) -> Result<Option<String>, String> {
        if !manual(ui) {
            return Err("A prepared session accepts stage updates only from the foreground user".into());
        }
        Session::validate_stage_update(input.prompt)?;
        let held = self
            .prepared
            .as_mut()
            .ok_or("No prepared session owns this conversation")?;
        if !held.belongs_to(input) || !held.session.resources.is_prepared() || !held.session.approval_current() {
            return Err("The prepared session no longer matches this input; no stage operation was sent".into());
        }
        struct Restore<'a> {
            session: &'a mut Session,
            cancel: Arc<AtomicBool>,
            interrupted: bool,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.session.cancel = self.cancel.clone();
                self.session.hook_interrupted = self.interrupted;
            }
        }
        let cancel = std::mem::replace(&mut held.session.cancel, input.cancel.clone());
        let interrupted = held.session.hook_interrupted;
        let restore = Restore {
            session: &mut held.session,
            cancel,
            interrupted,
        };
        restore.session.stage_command(input.prompt, stage, host, ui)
    }

    pub fn needs_finish(&self) -> bool {
        self.prepared.is_some()
            || lock(&self.workspace).end.is_some()
            || self.jobs.occupied()
            || self.language.occupied()
    }

    pub fn finish(&mut self, reason: &str) -> Result<(), String> {
        self.discard_resources();
        self.jobs.close();
        self.language.close();
        let (end, _lease) = {
            let mut shared = lock(&self.workspace);
            (shared.end.take(), shared.lease.take())
        };
        let Some((mut hooks, mut payload)) = end else {
            return Ok(());
        };
        payload["reason"] = json!(reason);
        hooks
            .hook("SessionEnd", &payload, &AtomicBool::new(false))
            .map(|_| ())
            .map_err(|_| "SessionEnd hook failed; output withheld".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_update_refusal_preserves_the_prepared_writer_and_its_cancel_token() {
        struct Local;
        impl Ui for Local {
            fn approve(&mut self, _: &str, _: &Value) -> bool {
                true
            }
            fn delta(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }
        impl reframe_stage::HostServices for Local {
            fn read_threads(&self, _: &Path) -> Result<Vec<Value>, String> {
                panic!("unbound update must not read the roster")
            }
            fn stage_verdict(&self, _: &Path, _: &Path) -> Option<String> {
                None
            }
            fn stage_task(&self, _: &Path, _: &str, _: &str, _: &str) -> Option<String> {
                None
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let config = root.join("config.json");
        let server = include_str!("../tests/resources.ps1");
        fs::write(&config, json!({"mcpServers":{"fixture":{"command":"pwsh","args":["-NoProfile","-NonInteractive","-Command",server]}}}).to_string()).unwrap();
        let provider = || Provider::new("chatgpt", "codexplan", None).unwrap();
        drop(Session::open(root, &path, false, provider(), Arc::default()).unwrap());
        let mut life = Lifecycle::new(true);
        let input = |prompt| TurnInput {
            prompt,
            root,
            path: &path,
            provider: provider(),
            cancel: Arc::default(),
            config: Some(&config),
        };
        assert!(life.open_input(input("/mcp prepare"), &mut Local).unwrap().is_none());
        let flag = life.prepared_session().unwrap().cancel.clone();
        let mut stage_input = input(r#"/stage update {"issue":"org/repo#5"}"#);
        stage_input.config = None;
        assert!(life
            .prepared_stage_update(&stage_input, None, &Local, &mut Local)
            .unwrap_err()
            .contains("no longer matches"));
        stage_input.config = Some(&config);
        stage_input.cancel.store(true, Ordering::Release);
        assert!(life
            .prepared_stage_update(&stage_input, None, &Local, &mut Local)
            .unwrap_err()
            .contains("no original stage writer lease"));
        assert!(Arc::ptr_eq(&life.prepared_session().unwrap().cancel, &flag));
        assert!(!flag.load(Ordering::Acquire));
        assert!(life.holds_resources());
    }

    #[test]
    fn resumed_workers_share_one_start_and_end_only_the_approved_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let mut life = Lifecycle::new(false);
        let config = json!({"hooks":{
            "SessionStart":[{"matcher":"startup","hooks":[{"type":"command","command":r#"cat >> starts && printf '%s' '{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"fixture context"}}'"#}]}],
            "SessionEnd":[{"matcher":"other","hooks":[{"type":"command","command":"cat >> ends"}]}]
        }});
        for resume in [false, true] {
            let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
            let mut session = Session::open(root, &path, resume, provider, Arc::default()).unwrap();
            session.extensions = process::Extensions::open(root, &config, &session.cancel).unwrap();
            session.configured = true;
            life.start(&mut session).unwrap();
            assert_eq!(session.history.messages.len(), 1);
            assert!(session.history.messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("fixture context"));
        }
        assert!(!root.join("ends").exists());
        life.finish("other").unwrap();
        life.finish("other").unwrap();
        for (file, key, expected) in [("starts", "source", "startup"), ("ends", "reason", "other")] {
            let row: Value = serde_json::from_slice(&fs::read(root.join(file)).unwrap()).unwrap();
            assert_eq!(row[key], expected);
            assert_eq!(row["session_id"], path.file_stem().unwrap().to_str().unwrap());
        }
    }
}
