//! Stdio counterpart of OpenClaude useManageMCPConnections.ts at 2fb88b8.
//! Publish complete tool generations only, tied to the live transport slot.
use super::*;
use std::sync::mpsc::TryRecvError;

impl Server {
    pub(super) fn notification(&mut self, frame: &Value, until: Instant, cancel: &AtomicBool) -> Result<()> {
        let method = frame["method"].as_str().ok_or("unexpected unsolicited MCP response")?;
        if let Some(id) = frame.get("id") {
            let mut reply = json!({"jsonrpc":"2.0","id":id});
            if method == "ping" {
                reply["result"] = json!({});
            } else {
                reply["error"] = json!({"code":-32601,"message":"Method not supported"});
            }
            self.send(&reply, until, cancel)?;
        } else if self.watch_tools && method == "notifications/tools/list_changed" {
            self.dirty = true;
        }
        Ok(())
    }

    pub(super) fn drain(&mut self, until: Instant, cancel: &AtomicBool) -> Result<()> {
        for _ in 0..128 {
            checkpoint(cancel, until)?;
            match self.frames.try_recv() {
                Ok(frame) => {
                    let frame = frame?;
                    if frame["jsonrpc"] != "2.0" {
                        return Err("invalid MCP JSON-RPC version".into());
                    }
                    self.notification(&frame, until, cancel)?;
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => return Err("MCP stdout closed".into()),
            }
        }
        Err("MCP unsolicited frame limit exceeded".into())
    }

    pub(super) fn discover(
        &mut self,
        slot: usize,
        capacity: usize,
        until: Instant,
        cancel: &AtomicBool,
    ) -> Result<Vec<Tool>> {
        if !self.tools {
            return Ok(Vec::new());
        }
        self.dirty = false;
        let mut tools: Vec<Tool> = Vec::new();
        let mut params = json!({});
        let mut cursors = std::collections::HashSet::new();
        for _ in 0..16 {
            let result = self.request("tools/list", params, until, cancel)?;
            if self.dirty {
                return Err("MCP tool list changed during discovery; incomplete generation discarded".into());
            }
            for tool in result["tools"].as_array().ok_or("missing MCP tool list")? {
                let remote = tool["name"]
                    .as_str()
                    .filter(|s| tool_component(s))
                    .ok_or("invalid MCP tool name")?;
                let local = format!("mcp__{}__{remote}", self.name);
                if tools.len() >= capacity || local.len() > 64 || tools.iter().any(|t| t.schema["name"] == local) {
                    return Err("too many, duplicate or oversized MCP tool names".into());
                }
                if tool["inputSchema"]["type"] != "object" {
                    return Err("MCP tool requires an object inputSchema".into());
                }
                let schema = json!({"name":local,"description":tool["description"].as_str().unwrap_or(""),"input_schema":tool["inputSchema"]});
                message_bytes(&schema)?;
                tools.push(Tool {
                    server: slot,
                    remote: remote.to_owned(),
                    schema,
                    always: tool["_meta"]["anthropic/alwaysLoad"] == true,
                });
            }
            let Some(cursor) = result.get("nextCursor") else {
                return Ok(tools);
            };
            let cursor = cursor
                .as_str()
                .filter(|s| !s.is_empty() && cursors.insert(s.to_string()))
                .ok_or("invalid or repeated MCP pagination cursor")?;
            params = json!({"cursor":cursor});
        }
        Err("MCP tool list exceeded pagination limit".into())
    }
}

// Discovery is owned by one Session. Hooks are resolved synchronously; only
// approved stdio startup overlaps inference. Never detach workers on teardown.
pub(super) struct Pending {
    stop: std::sync::Arc<AtomicBool>,
    ready: Receiver<Result<Extensions>>,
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

impl Extensions {
    pub fn begin(root: &Path, config: &Value, cancel: &AtomicBool) -> Result<Self> {
        let Some(servers) = config.get("mcpServers") else {
            return Self::open(root, config, cancel);
        };
        let map = servers.as_object().ok_or("expected mcpServers object")?;
        if map.is_empty() {
            return Self::open(root, config, cancel);
        }
        if map.len() > 8
            || map
                .keys()
                .any(|name| !tool_component(name) || name.len() > 64 || name.contains("__"))
        {
            return Err("Invalid MCP server list".into());
        }
        let mut ext = Self {
            root: root_path(root)?,
            hooks: hook_list(config)?,
            ..Self::default()
        };
        let root = ext.root.opened.clone();
        let config = json!({"mcpServers":servers});
        // Dropping discovery (including after a successful receive) must not cancel the turn.
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (tx, ready) = mpsc::sync_channel(1);
        checkpoint(cancel, Instant::now() + RPC_TIMEOUT)?;
        let worker = thread::Builder::new()
            .name("agent-mcp-discovery".into())
            .spawn(move || {
                let result = Self::open(&root, &config, &flag);
                let _ = tx.send(result);
            })
            .map_err(io_error)?;
        ext.pending = Some(Pending {
            stop,
            ready,
            worker: Some(worker),
        });
        Ok(ext)
    }
    pub(super) fn finish_discovery(&mut self, wait: bool, cancel: &AtomicBool) -> Result<()> {
        let Some(pending) = self.pending.as_ref() else {
            return Ok(());
        };
        let result = loop {
            if cancel.load(Ordering::Acquire) {
                self.pending = None;
                return Err("MCP discovery cancelled".into());
            }
            match pending.ready.recv_timeout(if wait { TICK } else { Duration::ZERO }) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Timeout) if !wait => return Ok(()),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break Err("MCP discovery worker stopped".into()),
            }
        };
        self.pending = None;
        self.updated = true;
        let discovered = result?;
        self.servers = discovered.servers;
        self.resource_servers = discovered.resource_servers;
        self.tools = discovered.tools;
        Ok(())
    }
    pub fn refresh(&mut self, cancel: &AtomicBool) -> Result<bool> {
        self.finish_discovery(false, cancel)?;
        let until = Instant::now() + RPC_TIMEOUT;
        let mut changed = std::mem::take(&mut self.updated);
        for (index, slot) in self.servers.iter_mut().enumerate() {
            let Some(server) = slot.as_mut() else {
                continue;
            };
            let result = server.drain(until, cancel).and_then(|()| {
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
                    self.tools.retain(|t| t.server != index);
                    self.resource_servers.retain(|_, i| *i != index);
                    *slot = None;
                    return Err(format!("MCP discovery stopped; no call replayed: {error}"));
                }
            }
        }
        let before = self.tools.len();
        self.tools.retain(|t| self.servers[t.server].is_some());
        let resources = self.resource_servers.len();
        self.resource_servers.retain(|_, i| self.servers[*i].is_some());
        Ok(changed || self.tools.len() != before || self.resource_servers.len() != resources)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(ext.run(old, &json!({}), &cancel).unwrap().contains("changed"));
        assert!(ext.run(old, &json!({}), &cancel).unwrap_err().contains("changed"));
        assert!(ext.refresh(&cancel).unwrap());
        let updated = ext.schemas();
        assert_eq!(updated.len(), 2);
        assert_eq!(updated[0]["name"], "mcp__fixture__after");
        assert_eq!(updated[1]["name"], "mcp__fixture__second");
        assert!(ext.run(old, &json!({}), &cancel).is_err());
        assert!(ext
            .run("mcp__fixture__after", &json!({}), &cancel)
            .unwrap()
            .contains("fresh"));
    }
}
