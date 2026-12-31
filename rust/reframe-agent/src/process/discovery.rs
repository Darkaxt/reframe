//! Stdio counterpart of OpenClaude useManageMCPConnections.ts at 2fb88b8.
//! Publish complete tool generations only, tied to the live transport slot.
use super::frame::json::{Json, Watch, ITEM_LIMIT};
use super::rpc::Envelope;
use super::*;
use std::sync::mpsc::TryRecvError;

impl Server {
    pub(super) fn notification_rpc(
        &mut self,
        message: Envelope,
        until: Instant,
        cancel: &AtomicBool,
    ) -> std::result::Result<(), RpcError> {
        let method = message
            .method
            .and_then(|method| method.text()?.within(INPUT as u64).ok())
            .ok_or_else(|| RpcError::MalformedFrame("unexpected unsolicited MCP response".into()))?;
        if let Some(id) = message.id {
            let mut reply = json!({"jsonrpc":"2.0","id":id});
            if method == "ping" {
                reply["result"] = json!({});
            } else {
                reply["error"] = json!({"code":-32601,"message":"Method not supported"});
            }
            self.send_rpc(&reply, until, cancel)?;
        } else if self.watch_tools && method == "notifications/tools/list_changed" {
            self.dirty = true;
        } else if method == "notifications/resources/list_changed" {
            self.resource_changes += 1;
        }
        Ok(())
    }

    pub(super) fn drain_rpc(&mut self, until: Instant, cancel: &AtomicBool) -> std::result::Result<(), RpcError> {
        let watch = Watch {
            cancel,
            until: Some(until),
        };
        for _ in 0..128 {
            rpc_checkpoint(cancel, until)?;
            match self.frames.try_recv() {
                Ok(frame) => {
                    let message = Envelope::parse(&frame?, watch)?;
                    self.notification_rpc(message, until, cancel)?;
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => {
                    return Err(RpcError::Disconnected("MCP stdout closed".into()));
                }
            }
        }
        Err(RpcError::MalformedFrame("MCP unsolicited frame limit exceeded".into()))
    }

    pub(super) fn drain(&mut self, until: Instant, cancel: &AtomicBool) -> Result<()> {
        self.drain_rpc(until, cancel).map_err(RpcError::into_string)
    }

    pub(super) fn discover(
        &mut self,
        slot: usize,
        capacity: usize,
        until: Instant,
        cancel: &AtomicBool,
    ) -> std::result::Result<Vec<Tool>, RpcError> {
        if !self.tools {
            return Ok(Vec::new());
        }
        let invalid = |message: &str| RpcError::Invalid(message.into());
        self.dirty = false;
        let mut tools: Vec<Tool> = Vec::new();
        let mut params = json!({});
        let mut cursors = std::collections::HashSet::new();
        let watch = Watch {
            cancel,
            until: Some(until),
        };
        for _ in 0..16 {
            let result = self.request_rpc("tools/list", params, until, cancel)?;
            if self.dirty {
                return Err(invalid(
                    "MCP tool list changed during discovery; incomplete generation discarded",
                ));
            }
            let [list, cursor] = result.fields(["tools", "nextCursor"], watch)?;
            let list = list
                .filter(Json::is_array)
                .ok_or_else(|| invalid("missing MCP tool list"))?;
            for tool in list.items(watch) {
                // Fields this client does not use, such as icons and output schemas, may have any size.
                let [name, description, input, meta] =
                    tool?.fields(["name", "description", "inputSchema", "_meta"], watch)?;
                let remote = name
                    .and_then(|name| name.text()?.within(64).ok())
                    .filter(|s| tool_component(s))
                    .ok_or_else(|| invalid("invalid MCP tool name"))?;
                let local = format!("mcp__{}__{remote}", self.name);
                if tools.len() >= capacity || local.len() > 64 || tools.iter().any(|t| t.schema["name"] == local) {
                    return Err(invalid("too many, duplicate or oversized MCP tool names"));
                }
                let input = input.map_or(Ok(Value::Null), |input| input.value(ITEM_LIMIT))?;
                if input["type"] != "object" {
                    return Err(invalid("MCP tool requires an object inputSchema"));
                }
                let description = match description.and_then(|text| text.text()) {
                    Some(text) => text.within(INPUT as u64)?,
                    None => String::new(),
                };
                let [always] = match meta {
                    Some(meta) => meta.fields(["anthropic/alwaysLoad"], watch)?,
                    None => [None],
                };
                let schema = json!({"name":local,"description":description,"input_schema":input});
                message_bytes(&schema).map_err(RpcError::Oversized)?;
                tools.push(Tool {
                    server: slot,
                    remote,
                    schema,
                    always: always.and_then(|flag| flag.boolean()) == Some(true),
                });
            }
            let Some(cursor) = cursor else {
                return Ok(tools);
            };
            let cursor = cursor
                .text()
                .and_then(|cursor| cursor.within(INPUT as u64).ok())
                .filter(|s| !s.is_empty() && cursors.insert(s.clone()))
                .ok_or_else(|| invalid("invalid or repeated MCP pagination cursor"))?;
            params = json!({"cursor":cursor});
        }
        Err(invalid("MCP tool list exceeded pagination limit"))
    }
}

// Discovery is owned by one Session. Hooks are resolved synchronously; only
// approved stdio startup overlaps inference. Never detach workers on teardown.
pub(super) struct Pending {
    /// The servers that are starting, to name them if the startup is given up.
    names: Vec<String>,
    stop: std::sync::Arc<AtomicBool>,
    ready: Receiver<Result<startup::Started>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(crate) struct Relocation {
    next: Extensions,
    launches: Vec<startup::Launch>,
}

impl Relocation {
    /// Moving is decided before any new process starts. Commit drops the old connections first,
    /// including pending startup, so a server with an exclusive lock cannot race its replacement.
    pub(crate) fn commit(self, current: &mut Extensions, eager: bool, cancel: &AtomicBool) {
        *current = self.next;
        let launches = self.launches;
        if launches.is_empty() {
            return;
        }
        let names = launches.iter().map(|launch| launch.name.clone()).collect();
        let result = if eager {
            startup::start(&current.root, &launches, RPC_TIMEOUT, cancel).map(Some)
        } else {
            current.begin_validated(launches, cancel).map(|()| None)
        };
        match result {
            Ok(Some(started)) => current.startup_error = current.install(started).err(),
            Ok(None) => {}
            Err(error) => {
                let _ = current.install(startup::Started::none(names, &error));
                current.startup_error = Some(error);
            }
        }
    }
}

impl Extensions {
    /// As `open`, but the servers of a valid configuration start in the background.
    #[cfg(test)]
    pub fn begin(root: &Path, config: &Value, cancel: &AtomicBool) -> Result<Self> {
        Self::begin_at(root_path(root)?, config, cancel)
    }

    pub(crate) fn begin_at(root: Workspace, config: &Value, cancel: &AtomicBool) -> Result<Self> {
        let (mut ext, launches) = Self::configured(root, config)?;
        ext.begin_validated(launches, cancel)?;
        Ok(ext)
    }

    fn begin_validated(&mut self, launches: Vec<startup::Launch>, cancel: &AtomicBool) -> Result<()> {
        if launches.is_empty() {
            return Ok(());
        }
        let root = self.root.clone();
        let names = launches.iter().map(|launch| launch.name.clone()).collect();
        // Dropping discovery (including after a successful receive) must not cancel the turn.
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (tx, ready) = mpsc::sync_channel(1);
        checkpoint(cancel, Instant::now() + RPC_TIMEOUT)?;
        let worker = thread::Builder::new()
            .name("agent-mcp-discovery".into())
            .spawn(move || {
                let result = startup::start(&root, &launches, RPC_TIMEOUT, &flag);
                let _ = tx.send(result);
            })
            .map_err(io_error)?;
        self.pending = Some(Pending {
            names,
            stop,
            ready,
            worker: Some(worker),
        });
        Ok(())
    }
    /// Approved hooks follow the session. Validate the new connection configuration without starting it.
    pub(crate) fn prepare_relocation(&self, root: Workspace, servers: &Value) -> Result<Relocation> {
        let config = if servers.is_null() {
            json!({})
        } else {
            json!({"mcpServers":servers})
        };
        let (mut next, launches) = Self::configured(root, &config)?;
        next.hooks = self.hooks.clone();
        next.worktree_callbacks = self.worktree_callbacks.clone();
        next.managed_hooks_only = self.managed_hooks_only;
        Ok(Relocation { next, launches })
    }

    /// Adopts the approved startup if it is ready. With `wait`, for explicit operations only, also waits for it. An
    /// error means that no server is running. A failure beside running servers only shows in the status and in lists.
    pub(crate) fn finish_discovery(&mut self, wait: bool, cancel: &AtomicBool) -> Result<()> {
        if let Some(error) = self.startup_error.take() {
            return Err(error);
        }
        let Some(pending) = self.pending.as_ref() else {
            return Ok(());
        };
        let result = loop {
            if cancel.load(Ordering::Acquire) {
                break Err("MCP discovery cancelled".to_owned());
            }
            match pending.ready.recv_timeout(if wait { TICK } else { Duration::ZERO }) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Timeout) if !wait => return Ok(()),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break Err("MCP discovery worker stopped".into()),
            }
        };
        // Dropping it stops and joins whatever still runs.
        let names = self
            .pending
            .take()
            .map(|mut pending| std::mem::take(&mut pending.names));
        self.updated = true;
        match result {
            Ok(started) => self.install(started),
            Err(error) => {
                let _ = self.install(startup::Started::none(names.unwrap_or_default(), &error));
                Err(error)
            }
        }
    }
    pub fn refresh(&mut self, cancel: &AtomicBool) -> Result<bool> {
        self.finish_discovery(false, cancel)?;
        let until = Instant::now() + RPC_TIMEOUT;
        let generation = self.generation;
        let mut changed = std::mem::take(&mut self.updated);
        for (index, slot) in self.servers.iter_mut().enumerate() {
            let Some(server) = slot.as_mut() else {
                continue;
            };
            let result = server.drain_rpc(until, cancel).and_then(|()| {
                if !server.dirty {
                    return Ok(None);
                }
                let others = self.tools.iter().filter(|t| t.server != index).count();
                server.discover(index, MAX_TOOLS - others, until, cancel).map(Some)
            });
            match result {
                Ok(None) => continue,
                Ok(Some(replacement)) => {
                    let prefix = format!("mcp__{}__", server.name);
                    self.selected.retain(|name| !name.starts_with(&prefix));
                    self.tools.retain(|t| t.server != index);
                    self.tools.extend(replacement);
                    self.tools.sort_by_key(|t| t.server);
                    changed = true;
                }
                Err(error) => {
                    let prefix = format!("mcp__{}__", server.name);
                    self.selected.retain(|name| !name.starts_with(&prefix));
                    self.tools.retain(|t| t.server != index);
                    *slot = None;
                    self.prune_stale_resource_selection();
                    let error = error.into_string();
                    return Err(format!("MCP discovery stopped; no call replayed: {error}"));
                }
            }
        }
        let before = self.tools.len();
        self.tools.retain(|t| self.servers[t.server].is_some());
        // Lost servers stay in the registry, so later lists still name them.
        changed |= self.sync_generation() != generation;
        let pruned_selected = self.prune_stale_resource_selection();
        Ok(changed || self.tools.len() != before || pruned_selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::tests::tool_text;
    #[test]
    fn abandoning_discovery_stops_only_its_worker() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let config = json!({"mcpServers":{"fixture":{"command":"pwsh","args":["-NoProfile","-NonInteractive","-Command","[Console]::ReadLine() | Out-Null; [Console]::ReadLine() | Out-Null"]}}});
        let ext = Extensions::begin(dir.path(), &config, &cancel).unwrap();
        let stop = ext.pending.as_ref().unwrap().stop.clone();
        drop(ext);
        assert!(stop.load(Ordering::Acquire));
        assert_eq!(std::sync::Arc::strong_count(&stop), 1);
        assert!(!cancel.load(Ordering::Acquire));
    }

    #[test]
    fn invalidation_rejects_stale_calls_and_replaces_the_whole_server_list() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let config = json!({"mcpServers":{"fixture":{"command":"pwsh","args":["-NoProfile","-NonInteractive","-Command",include_str!("../../tests/discovery.ps1")]}}});
        let mut ext = Extensions::open(dir.path(), &config, &cancel).unwrap();
        let old = "mcp__fixture__before";
        assert_eq!(ext.schemas()[0]["name"], old);
        assert!(tool_text(&mut ext, old).unwrap().contains("changed"));
        assert!(tool_text(&mut ext, old).unwrap_err().contains("changed"));
        assert!(ext.refresh(&cancel).unwrap());
        let updated = ext.schemas();
        assert_eq!(updated.len(), 2);
        assert_eq!(updated[0]["name"], "mcp__fixture__after");
        assert_eq!(updated[1]["name"], "mcp__fixture__second");
        assert!(tool_text(&mut ext, old).is_err());
        assert!(tool_text(&mut ext, "mcp__fixture__after").unwrap().contains("fresh"));
    }
}
