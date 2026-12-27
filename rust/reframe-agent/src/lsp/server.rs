//! Logical-session language server. Adapted from https://github.com/Twigpine/openclaude/tree/2fb88b8/src/services/lsp
use super::{
    diagnostics::Diagnostics,
    document::{self, Document},
    wire::Wire,
};
use crate::process;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, String>;
const REQUEST: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq)]
pub(super) struct Spec {
    pub name: String,
    pub source: String,
    pub root: PathBuf,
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

#[derive(Clone)]
struct Open {
    uri: String,
    digest: [u8; 32],
    version: u64,
}
#[derive(Default)]
struct State {
    wire: Option<Arc<Wire>>,
    generation: u64,
    failures: u64,
    last: Option<String>,
    docs: HashMap<String, Open>,
    retired: bool,
    close_epoch: u64,
}

pub(super) struct Server {
    pub spec: Spec,
    state: Mutex<State>,
    diagnostics: Arc<Mutex<Diagnostics>>,
    // Readers never take the document mutex: didChange can be waiting for a pipe write.
    active: Arc<AtomicU64>,
}

impl Server {
    pub fn new(spec: Spec, diagnostics: Arc<Mutex<Diagnostics>>) -> Self {
        Self {
            spec,
            state: Mutex::new(State::default()),
            diagnostics,
            active: Arc::default(),
        }
    }

    fn launch(&self, cancel: &AtomicBool) -> Result<Arc<Wire>> {
        let spec = &self.spec;
        let init = spec.initialize()?;
        let mut cmd = process::direct_command(&spec.root, &spec.exe)?;
        cmd.current_dir(document::plain(&spec.cwd)?)
            .args(&spec.args)
            .envs(spec.env.iter().map(|(k, v)| (k, v)));
        let (root, name, diagnostics) = (spec.root.clone(), spec.name.clone(), self.diagnostics.clone());
        let active = self.active.clone();
        let epoch = active.load(Ordering::Acquire);
        let until = Instant::now()
            .checked_add(spec.timeout)
            .ok_or("Invalid startup timeout")?;
        let wire = Wire::spawn(&mut cmd, move |msg| {
            let Some(file) = msg["uri"].as_str().and_then(|u| document::location(&root, u)) else {
                return;
            };
            let mut queue = diagnostics.lock().unwrap();
            if active.load(Ordering::Acquire) == epoch && msg["diagnostics"].is_array() {
                queue.publish(&name, &file, &msg["diagnostics"]);
            }
        })?;
        if Instant::now() >= until {
            return Err("LSP process startup timed out".into());
        }
        let until = Instant::now() + spec.timeout;
        let result = wire.request("initialize", init, cancel, until)?;
        if !result["capabilities"].is_object()
            || result["capabilities"]
                .get("positionEncoding")
                .is_some_and(|s| s != "utf-16")
        {
            return Err("Invalid LSP initialization or unsupported position encoding".into());
        }
        wire.notify("initialized", json!({}), cancel, until)?;
        Ok(Arc::new(wire))
    }

    fn fail(&self, state: &mut State, error: String, charge: bool) {
        self.active.fetch_add(1, Ordering::AcqRel);
        state.wire.take();
        state.docs.clear();
        state.last = Some(error);
        if charge {
            state.failures = state.failures.saturating_add(1);
        }
        self.diagnostics.lock().unwrap().clear_server(&self.spec.name);
    }

    fn check(&self, state: &mut State) {
        if state.wire.as_ref().is_some_and(|w| !w.healthy()) {
            self.fail(state, "Language server exited unexpectedly".into(), true);
        }
    }

    pub fn status(&self) -> (bool, &'static str, Option<String>) {
        let mut state = self.state.lock().unwrap();
        self.check(&mut state);
        let label = if state.retired {
            "stopped"
        } else if state.wire.is_some() {
            "running"
        } else if state.last.is_some() {
            "error"
        } else {
            "configured"
        };
        (
            !state.retired && state.failures <= self.spec.restarts,
            label,
            state.last.clone(),
        )
    }

    fn ready(&self, state: &mut State, cancel: &AtomicBool) -> Result<Arc<Wire>> {
        self.check(state);
        if state.retired || cancel.load(Ordering::Acquire) {
            return Err("LSP operation cancelled".into());
        }
        if state.failures > self.spec.restarts {
            return Err("LSP recovery exhausted; use /lsp restart".into());
        }
        if let Some(wire) = &state.wire {
            return Ok(wire.clone());
        }
        match self.launch(cancel) {
            Ok(wire) => {
                state.generation += 1;
                state.last = None;
                state.wire = Some(wire.clone());
                Ok(wire)
            }
            Err(e) => {
                self.fail(state, e.clone(), !cancel.load(Ordering::Acquire));
                Err(e)
            }
        }
    }

    fn sync(&self, state: &mut State, doc: &Document, save: bool, cancel: &AtomicBool) -> Result<(Arc<Wire>, Open)> {
        let wire = self.ready(state, cancel)?;
        let key = doc.file.to_lowercase();
        let digest = Sha256::digest(doc.text.as_bytes()).into();
        let until = Instant::now() + REQUEST;
        let previous = state.docs.get(&key);
        if !save {
            if let Some(open) = previous.filter(|d| d.digest == digest) {
                return Ok((wire, open.clone()));
            }
        }
        let (open, method, params) = if let Some(prev) = previous {
            let next = Open {
                uri: prev.uri.clone(),
                digest,
                version: prev.version + 1,
            };
            let params =
                json!({"textDocument":{"uri":next.uri,"version":next.version},"contentChanges":[{"text":doc.text}]});
            (next, "textDocument/didChange", params)
        } else {
            let language = self.spec.language(&doc.file).ok_or("Unsupported LSP extension")?;
            let next = Open {
                uri: doc.uri.clone(),
                digest,
                version: 1,
            };
            let params = json!({"textDocument":{"uri":next.uri,"languageId":language,"version":1,"text":doc.text}});
            (next, "textDocument/didOpen", params)
        };
        self.diagnostics.lock().unwrap().activity(&doc.file, save);
        if let Err(e) = wire.notify(method, params, cancel, until) {
            state.close_epoch += 1;
            self.fail(state, e.clone(), !cancel.load(Ordering::Acquire));
            return Err(e);
        }
        state.docs.insert(key, open.clone());
        if save {
            wire.notify(
                "textDocument/didSave",
                json!({"textDocument":{"uri":open.uri}}),
                cancel,
                until,
            )?;
        }
        Ok((wire, open))
    }

    pub fn saved(&self, doc: &Document, cancel: &AtomicBool) -> Result<()> {
        self.sync(&mut self.state.lock().unwrap(), doc, true, cancel)
            .map(|_| ())
    }

    pub fn query(&self, doc: &Document, op: &str, pos: Value, cancel: &AtomicBool) -> Result<Value> {
        let key = doc.file.to_lowercase();
        let (mut wire, mut open, mut generation, epoch) = {
            let mut state = self.state.lock().unwrap();
            let (wire, open) = self.sync(&mut state, doc, false, cancel)?;
            (wire, open, state.generation, state.close_epoch)
        };
        for attempt in 0..=1 {
            let (method, params) = parameters(op, &open.uri, &pos)?;
            let mut request = (method, params);
            let mut retries = [500, 1000, 2000].into_iter();
            loop {
                // Bind the write to this exact URI and revision while allowing edits during the reply.
                let mut state = self.state.lock().unwrap();
                self.check(&mut state);
                let current = |s: &State| {
                    s.generation == generation && s.docs.get(&key).is_some_and(|d| d.version == open.version)
                };
                let result = if current(&state) && !state.retired && state.close_epoch == epoch {
                    let pending = wire.begin(request.0, request.1.clone(), cancel, Instant::now() + REQUEST);
                    drop(state);
                    let result = pending.and_then(|p| wire.finish(request.0, p, cancel));
                    state = self.state.lock().unwrap();
                    Some(result)
                } else {
                    None
                };
                if cancel.load(Ordering::Acquire) || state.retired || state.close_epoch != epoch {
                    if !wire.healthy() && state.generation == generation {
                        self.fail(&mut state, "LSP cancelled".into(), false);
                    }
                    return Err("LSP cancelled or document closed".into());
                }
                self.check(&mut state);
                if let Some(Err(e)) = &result {
                    if e == "LSP deadline exceeded" {
                        return Err(e.clone());
                    }
                }
                let current = state.docs.get(&key);
                if state.generation != generation || current.is_none_or(|d| d.version != open.version) {
                    if attempt != 0 {
                        return Err("LSP document changed again".into());
                    }
                    if let (Some(next), Some(running)) = (current, &state.wire) {
                        open = next.clone();
                        wire = running.clone();
                    } else {
                        let fresh = Document::read(&self.spec.root, &doc.file)?;
                        (wire, open) = self.sync(&mut state, &fresh, false, cancel)?;
                    }
                    generation = state.generation;
                    break;
                }
                let reply = match result.ok_or("LSP request invalidated")? {
                    Err(e) if e.ends_with("(-32801)") => {
                        let delay = retries.next().ok_or(e)?;
                        drop(state);
                        retry_delay(&wire, delay, cancel)?;
                        continue;
                    }
                    other => other?,
                };
                retries = [500, 1000, 2000].into_iter();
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
        Err("LSP resynchronization failed".into())
    }

    pub fn retire(&self) {
        let mut state = self.state.lock().unwrap();
        self.active.fetch_add(1, Ordering::AcqRel);
        state.retired = true;
        state.close_epoch += 1;
        if let Some(wire) = state.wire.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            for doc in state.docs.values() {
                if wire
                    .notify(
                        "textDocument/didClose",
                        json!({"textDocument":{"uri":doc.uri}}),
                        &AtomicBool::new(false),
                        deadline,
                    )
                    .is_err()
                {
                    break;
                }
            }
        }
        state.docs.clear();
        self.diagnostics.lock().unwrap().clear_server(&self.spec.name);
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

fn retry_delay(wire: &Wire, delay: u64, cancel: &AtomicBool) -> Result<()> {
    let until = Instant::now() + Duration::from_millis(delay);
    while Instant::now() < until {
        if cancel.load(Ordering::Acquire) || !wire.healthy() {
            return Err("LSP interrupted".into());
        }
        std::thread::sleep(
            until
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(20)),
        );
    }
    Ok(())
}
