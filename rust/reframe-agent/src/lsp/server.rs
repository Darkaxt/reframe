//! Logical-session language server. Adapted from https://github.com/Twigpine/openclaude/tree/2fb88b8/src/services/lsp
#[cfg(test)]
mod lifetime_tests;
mod state;
use super::{
    diagnostics::Diagnostics,
    document::{self, Document},
    wire::{Wire, CANCELLED, DEADLINE},
};
use crate::{job::OwnedChild, process};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use state::{Bound, Open, Phase, Shared, CLOSED, EXITED};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, String>;
const REQUEST: Duration = Duration::from_secs(30);
/// didClose, shutdown and exit together. Then the process tree is killed.
const RETIRE: Duration = Duration::from_secs(2);
/// How long `retire` waits after that for the killed tree to be gone.
const SETTLE: Duration = Duration::from_secs(1);

#[derive(Clone, PartialEq)]
pub(super) struct Spec {
    pub name: String,
    pub source: String,
    pub root: PathBuf,
    /// Where `exe` was looked up; its own PATH leaves out the same checkouts.
    pub programs: process::Workspace,
    pub cwd: PathBuf,
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub languages: Vec<(String, String)>,
    pub options: Value,
    pub timeout: Duration,
    pub restarts: u64,
    pub display: Value,
}

impl Spec {
    pub fn language(&self, file: &str) -> Option<&str> {
        let (_, ext) = file.rsplit_once('.')?;
        let suffix = format!(".{}", ext.to_lowercase());
        self.languages
            .iter()
            .find(|(k, _)| k == &suffix)
            .map(|(_, v)| v.as_str())
    }

    fn initialize(&self) -> Result<Value> {
        let uri = document::uri(&self.cwd)?;
        Ok(
            json!({"processId":std::process::id(),"initializationOptions":self.options,
            "workspaceFolders":[{"uri":uri,"name":self.cwd.file_name().unwrap_or_default().to_string_lossy()}],
            "rootUri":uri,"rootPath":document::plain(&self.cwd)?,
            "capabilities":{"workspace":{"configuration":false,"workspaceFolders":false},
                "general":{"positionEncodings":["utf-16"]},"textDocument":{
                    "synchronization":{"dynamicRegistration":false,"willSave":false,"willSaveWaitUntil":false,"didSave":true},
                    "publishDiagnostics":{"relatedInformation":true,"tagSupport":{"valueSet":[1,2]},"versionSupport":false,"codeDescriptionSupport":true,"dataSupport":false},
                    "hover":{"dynamicRegistration":false,"contentFormat":["markdown","plaintext"]},
                    "definition":{"dynamicRegistration":false,"linkSupport":true},"references":{"dynamicRegistration":false},
                    "documentSymbol":{"dynamicRegistration":false,"hierarchicalDocumentSymbolSupport":true},
                    "callHierarchy":{"dynamicRegistration":false}}}}),
        )
    }
}

pub(super) struct Server {
    pub spec: Spec,
    shared: Arc<Shared>,
    pub(super) progress: Mutex<Option<super::Notice>>,
}

impl Server {
    pub fn new(spec: Spec, diagnostics: Arc<Mutex<Diagnostics>>) -> Self {
        Self {
            shared: Arc::new(Shared::new(spec.name.clone(), diagnostics)),
            progress: Mutex::default(),
            spec,
        }
    }

    fn transition(&self, phase: Phase) {
        let send = self.progress.lock().unwrap().clone();
        if let Some(send) = send {
            send(super::safe(&format!("LSP: {} [{}]", self.spec.name, phase.label())));
        }
    }

    /// Failures are reported here as they happen, from the thread that saw them and without any
    /// server lock held. A later call replaces the callback.
    pub fn set_notice(&self, notice: Arc<dyn Fn(String) + Send + Sync>) {
        self.shared.set_notice(notice);
    }

    /// Never waits for a launch, write or request.
    pub fn status(&self) -> (bool, &'static str, Option<String>) {
        let mut state = self.shared.lock();
        self.shared.check(&mut state);
        (
            !state.retired && state.failures <= self.spec.restarts,
            state.phase.label(),
            state.last.clone(),
        )
    }

    /// Retired and its process confirmed gone.
    pub fn stopped(&self) -> bool {
        let state = self.shared.lock();
        state.retired && state.phase == Phase::Stopped
    }

    /// A committed edit, before anyone approved sending it: forget this file's diagnostics and
    /// ignore new ones until it is synchronized. Sends nothing.
    pub fn invalidate(&self, file: &str) {
        self.shared.invalidate(&self.name(file));
    }

    fn name(&self, file: &str) -> String {
        // A deleted file no longer resolves; its relative name is still the key.
        document::location(&self.spec.root, file).unwrap_or_else(|| {
            let raw = file.replace('\\', "/");
            let root = document::plain(&self.spec.root).unwrap_or_default().replace('\\', "/");
            let root = format!("{}/", root.trim_end_matches('/'));
            match raw.get(..root.len()) {
                Some(start) if start.eq_ignore_ascii_case(&root) => raw[root.len()..].to_owned(),
                _ => raw.trim_start_matches("./").to_owned(),
            }
        })
    }

    fn launch(&self, generation: u64, cancel: &AtomicBool) -> Result<Arc<Wire>> {
        let spec = &self.spec;
        let init = spec.initialize()?;
        let mut cmd = spec.programs.command(&spec.exe)?;
        cmd.current_dir(document::plain(&spec.cwd)?)
            .args(&spec.args)
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let until = Instant::now()
            .checked_add(spec.timeout)
            .ok_or("Invalid startup timeout")?;
        let stop = || self.interrupted(cancel);
        let (root, published, ended) = (spec.root.clone(), self.shared.clone(), self.shared.clone());
        let wire = Wire::launch(
            move || OwnedChild::spawn(&mut cmd),
            move |msg| {
                if let Some(file) = msg["uri"].as_str().and_then(|u| document::location(&root, u)) {
                    published.publish(generation, &file, &msg);
                }
            },
            move || ended.exited(generation),
            until,
            &stop,
        )?;
        // Initialization has its own budget. An early return drops the wire, which kills the tree.
        let until = Instant::now() + spec.timeout;
        let request = wire.begin("initialize", init, until)?;
        let result = wire.finish("initialize", request, &stop)?;
        if !result["capabilities"].is_object()
            || result["capabilities"]
                .get("positionEncoding")
                .is_some_and(|s| s != "utf-16")
        {
            return Err("Invalid LSP initialization or unsupported position encoding".into());
        }
        wire.written(wire.write(vec![("initialized", json!({}))])?, until, &stop)?;
        Ok(Arc::new(wire))
    }

    fn interrupted(&self, cancel: &AtomicBool) -> bool {
        cancel.load(Ordering::Acquire) || self.shared.lock().retired
    }

    /// The running generation, or the only launch of a new one.
    fn ready(&self, cancel: &AtomicBool) -> Result<(Arc<Wire>, u64)> {
        let mut state = self.shared.lock();
        let generation = loop {
            self.shared.check(&mut state);
            if state.retired || cancel.load(Ordering::Acquire) {
                return Err(CLOSED.into());
            }
            if let Some(wire) = &state.wire {
                return Ok((wire.clone(), state.generation));
            }
            if !state.launching {
                if state.failures > self.spec.restarts {
                    return Err("LSP recovery exhausted; use /lsp restart".into());
                }
                state.launching = true;
                state.phase = Phase::Starting;
                state.generation += 1;
                break state.generation;
            }
            state = self.shared.pause(state);
        };
        drop(state);
        self.transition(Phase::Starting);
        let launched = self.launch(generation, cancel);
        let mut state = self.shared.lock();
        state.launching = false;
        let result = match launched {
            _ if state.retired => Err(CLOSED.into()),
            Ok(wire) if wire.healthy() => {
                state.phase = Phase::Running;
                state.last = None;
                state.wire = Some(wire.clone());
                Ok((wire, generation))
            }
            other => {
                let error = other.err().unwrap_or_else(|| EXITED.into());
                self.shared.fail(&mut state, &error, error != CANCELLED);
                Err(error)
            }
        };
        self.shared.wake();
        drop(state);
        self.shared.flush();
        if result.is_ok() {
            self.transition(Phase::Running);
        }
        result
    }

    /// End this generation, unless something else already did.
    fn fail(&self, generation: u64, error: &str, charge: bool) {
        {
            let mut state = self.shared.lock();
            if state.generation == generation && state.wire.is_some() {
                self.shared.fail(&mut state, error, charge);
            }
        }
        self.shared.flush();
    }

    fn sync(&self, doc: &Document, save: bool, expected: Option<u64>, cancel: &AtomicBool) -> Result<Bound> {
        let key = doc.file.to_lowercase();
        let language = self.spec.language(&doc.file).ok_or("Unsupported LSP extension")?;
        let digest: [u8; 32] = Sha256::digest(doc.text.as_bytes()).into();
        let (turn, epoch) = self.shared.enter(&key, false, expected)?;
        self.shared.turn(&turn, Some(epoch), cancel)?;
        let (wire, generation) = self.ready(cancel)?;
        let until = Instant::now() + REQUEST;
        let mut state = self.shared.lock();
        if !state.live(generation) && !state.retired {
            return Err(EXITED.into());
        }
        let retired = state.retired;
        let entry = state.docs.entry(key.clone()).or_default();
        if retired || entry.epoch != epoch {
            return Err(CLOSED.into());
        }
        let mut bound = Bound {
            wire: wire.clone(),
            generation,
            open: Open {
                uri: doc.uri.clone(),
                digest,
                version: 1,
            },
            epoch,
            faults: entry.faults,
        };
        let mut messages = Vec::new();
        let edited = save || entry.stale || entry.open.is_some();
        if let Some(open) = &entry.open {
            if !save && !entry.stale && open.digest == digest {
                bound.open = open.clone();
                return Ok(bound);
            }
            bound.open.uri = open.uri.clone();
            bound.open.version = open.version + 1;
            messages.push((
                "textDocument/didChange",
                json!({"textDocument":{"uri":bound.open.uri,"version":bound.open.version},"contentChanges":[{"text":doc.text}]}),
            ));
        } else {
            messages.push((
                "textDocument/didOpen",
                json!({"textDocument":{"uri":bound.open.uri,"languageId":language,"version":1,"text":doc.text}}),
            ));
        }
        if save {
            messages.push(("textDocument/didSave", json!({"textDocument":{"uri":bound.open.uri}})));
        }
        entry.open = Some(bound.open.clone());
        entry.ready = false;
        entry.stale = false;
        self.shared.diagnostics.lock().unwrap().activity(&doc.file, edited);
        // Queued under the lock, so the wire's order is the order of recorded versions.
        let receipt = wire.write(messages);
        drop(state);
        self.commit(&key, &bound, receipt, until, cancel)?;
        Ok(bound)
    }

    /// Wait for a queued write. A failed one leaves the peer's copy unknown, so its generation ends.
    fn commit(
        &self,
        key: &str,
        bound: &Bound,
        receipt: Result<std::sync::mpsc::Receiver<()>>,
        until: Instant,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let written = receipt.and_then(|r| bound.wire.written(r, until, &|| self.interrupted(cancel)));
        let mut state = self.shared.lock();
        let live = state.live(bound.generation);
        let entry = state.docs.entry(key.to_owned()).or_default();
        let error = match written {
            Ok(()) if live => {
                entry.ready = true;
                return Ok(());
            }
            Ok(()) => EXITED.to_owned(),
            Err(e) => e,
        };
        entry.faults += 1;
        drop(state);
        if error == CANCELLED {
            self.fail(bound.generation, &error, false);
            return Err(CLOSED.into());
        }
        self.fail(bound.generation, &error, true);
        Err(error)
    }

    pub fn saved(&self, doc: &Document, cancel: &AtomicBool) -> Result<()> {
        self.sync(doc, true, None, cancel).map(|_| ())
    }

    /// Close one document and leave the server running. Its pending requests end at once; the close
    /// is written after the changes requested before it, and the next use opens version 1.
    pub fn close(&self, file: &str, cancel: &AtomicBool) -> Result<()> {
        let file = self.name(file);
        let key = file.to_lowercase();
        let (turn, epoch) = self.shared.enter(&key, true, None)?;
        self.shared.turn(&turn, None, cancel)?;
        let mut state = self.shared.lock();
        self.shared.check(&mut state);
        self.shared.diagnostics.lock().unwrap().invalidate_file(&file);
        let (wire, generation) = (state.wire.clone(), state.generation);
        let entry = state.docs.entry(key.clone()).or_default();
        let (Some(open), Some(wire)) = (entry.open.take(), wire) else {
            return Ok(());
        };
        entry.ready = false;
        let faults = entry.faults;
        let receipt = wire.write(vec![(
            "textDocument/didClose",
            json!({"textDocument":{"uri":open.uri}}),
        )]);
        drop(state);
        let bound = Bound {
            wire,
            generation,
            open,
            epoch,
            faults,
        };
        self.commit(&key, &bound, receipt, Instant::now() + REQUEST, cancel)
    }

    /// One request bound to one revision. None: that revision or its server is gone, synchronize again.
    fn exchange(
        &self,
        key: &str,
        bound: &Bound,
        method: &str,
        params: Value,
        cancel: &AtomicBool,
    ) -> Result<Option<Result<Value>>> {
        let request = {
            let mut state = self.shared.lock();
            self.shared.check(&mut state);
            if !state.current(key, bound, cancel)? {
                return Ok(None);
            }
            bound.wire.begin(method, params, Instant::now() + REQUEST)
        };
        let result = request.and_then(|r| {
            bound
                .wire
                .finish(method, r, &|| self.shared.revoked(key, bound, cancel))
        });
        match &result {
            Err(e) if e == CANCELLED && cancel.load(Ordering::Acquire) => {
                self.fail(bound.generation, CANCELLED, false);
                return Err(CLOSED.into());
            }
            Err(e) if e == DEADLINE => {
                self.fail(bound.generation, e, true);
                return Err(e.clone());
            }
            _ => {}
        }
        let current = self.shared.fence(key, bound, cancel);
        self.shared.flush();
        Ok(current?.then_some(result))
    }

    /// Bind to the revision that replaced this one, reopening the file only on a new server.
    fn resync(&self, doc: &Document, old: &Bound, cancel: &AtomicBool) -> Result<Bound> {
        let key = doc.file.to_lowercase();
        {
            let mut state = self.shared.lock();
            self.shared.check(&mut state);
            state.current(&key, old, cancel)?;
            let open = state.docs.get(&key).and_then(|d| d.open.clone().filter(|_| d.ready));
            if let (Some(open), Some(wire)) = (open, state.wire.clone()) {
                return Ok(Bound {
                    wire,
                    generation: state.generation,
                    open,
                    ..old.clone()
                });
            }
        }
        match Document::read(&self.spec.root, &doc.file) {
            Ok(fresh) => self.sync(&fresh, false, Some(old.epoch), cancel),
            Err(e) => {
                let _ = self.close(&doc.file, cancel);
                Err(e)
            }
        }
    }

    pub fn query(&self, doc: &Document, op: &str, pos: Value, cancel: &AtomicBool) -> Result<Value> {
        let key = doc.file.to_lowercase();
        let mut bound = self.sync(doc, false, None, cancel)?;
        'revision: for attempt in 0..=1 {
            if attempt != 0 {
                bound = self.resync(doc, &bound, cancel)?;
            }
            let mut request = parameters(op, &bound.open.uri, &pos)?;
            let mut retries = [500, 1000, 2000].into_iter();
            loop {
                let Some(result) = self.exchange(&key, &bound, request.0, request.1.clone(), cancel)? else {
                    continue 'revision;
                };
                let reply = match result {
                    Err(e) if e.ends_with("(-32801)") => {
                        let delay = retries.next().ok_or(e)?;
                        self.retry_delay(&key, &bound, delay, cancel);
                        continue;
                    }
                    other => other?,
                };
                retries = [500, 1000, 2000].into_iter();
                if request.0.starts_with("callHierarchy/") {
                    // Null from a known item means no calls. Only a missing item stays null.
                    return Ok(if reply.is_null() { json!([]) } else { reply });
                }
                if request.0 != "textDocument/prepareCallHierarchy" || op == "prepareCallHierarchy" {
                    return Ok(reply);
                }
                let Some(item) = reply.as_array().and_then(|items| items.first()) else {
                    return Ok(Value::Null);
                };
                if item["uri"]
                    .as_str()
                    .and_then(|u| document::location(&self.spec.root, u))
                    .is_none()
                {
                    return Err("Invalid LSP hierarchy location".into());
                }
                request = (
                    if op == "incomingCalls" {
                        "callHierarchy/incomingCalls"
                    } else {
                        "callHierarchy/outgoingCalls"
                    },
                    json!({"item":item}),
                );
            }
        }
        Err("LSP document changed again".into())
    }

    /// Ends early when the next exchange would refuse or resynchronize anyway.
    fn retry_delay(&self, key: &str, bound: &Bound, delay: u64, cancel: &AtomicBool) {
        let until = Instant::now() + Duration::from_millis(delay);
        let mut state = self.shared.lock();
        while Instant::now() < until && state.current(key, bound, cancel) == Ok(true) {
            state = self.shared.pause(state);
        }
    }

    /// Stop for good. Requests, writes and a launch in progress give up at once; the process gets
    /// one deadline to close, whoever still holds its wire, and is then killed with its tree.
    pub fn retire(&self) {
        let deadline = Instant::now() + RETIRE;
        {
            let mut state = self.shared.lock();
            if state.retired {
                // Another caller is stopping it; only wait for that.
                while state.phase == Phase::Stopping && Instant::now() < deadline + SETTLE {
                    state = self.shared.pause(state);
                }
                return;
            }
        }
        let retiring = self.shared.retire();
        self.transition(Phase::Stopping);
        let gone = match retiring {
            Some((wire, uris)) => {
                wire.stop(uris, deadline);
                wire.closed(deadline + SETTLE)
            }
            None => true,
        };
        let mut state = self.shared.lock();
        while state.launching && Instant::now() < deadline {
            state = self.shared.pause(state);
        }
        if gone && !state.launching {
            state.phase = Phase::Stopped;
        } else {
            state.last = Some("Language server process exit is unconfirmed".into());
        }
        self.shared.wake();
        let stopped = state.phase == Phase::Stopped;
        drop(state);
        if stopped {
            self.transition(Phase::Stopped);
        }
    }

    #[cfg(test)]
    pub fn queued(&self, file: &str) -> usize {
        self.shared.queued(&file.to_lowercase())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.retire();
    }
}

fn parameters(op: &str, uri: &str, pos: &Value) -> Result<(&'static str, Value)> {
    let mut params = json!({"textDocument":{"uri":uri},"position":pos});
    let method = match op {
        "goToDefinition" => "textDocument/definition",
        "findReferences" => {
            params["context"] = json!({"includeDeclaration":true});
            "textDocument/references"
        }
        "hover" => "textDocument/hover",
        "documentSymbol" => return Ok(("textDocument/documentSymbol", json!({"textDocument":{"uri":uri}}))),
        "workspaceSymbol" => return Ok(("workspace/symbol", json!({"query":""}))),
        "goToImplementation" => "textDocument/implementation",
        "prepareCallHierarchy" | "incomingCalls" | "outgoingCalls" => "textDocument/prepareCallHierarchy",
        _ => return Err("Unknown LSP operation".into()),
    };
    Ok((method, params))
}
