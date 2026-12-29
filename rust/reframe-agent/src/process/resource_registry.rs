//! Which approved servers offer resources, who may use them now, and what the last listing found.
//! OpenClaude 2fb88b8 src/tools.ts, services/mcp/client.ts and components/mcp/CapabilitiesSection.tsx.
use super::resources::{ResourceError, ServerCount, ServerFailure};
use super::startup::Failure;
use super::*;
use crate::permissions::{Decision, Policy};
use std::sync::atomic::AtomicU64;

/// Never repeats in this process, so a number taken from replaced `Extensions` cannot match their successor.
pub(super) fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// One approved server. Unlike its connection it is kept after a disconnect or a failed start, so lost coverage can
/// still be named.
pub(super) struct Known {
    pub(super) name: String,
    /// Why it never connected. Its capabilities are unknown then.
    pub(super) failure: Option<Failure>,
    /// Offers resources, or might have offered them if it had started. A list without it is incomplete.
    pub(super) resources: bool,
    tools: bool,
    prompts: bool,
    /// List changes already part of the generation. `None` after the connection was lost.
    seen: Option<u64>,
    listed: [Option<Listed>; 2],
}

impl Known {
    pub(super) fn new(server: &Server) -> Self {
        Self {
            name: server.name.clone(),
            failure: None,
            resources: server.resources,
            tools: server.tools,
            prompts: server.prompts,
            seen: Some(server.resource_changes),
            listed: [None, None],
        }
    }

    pub(super) fn failed(name: &str, failure: Failure) -> Self {
        Self {
            name: name.to_owned(),
            failure: Some(failure),
            resources: true,
            tools: false,
            prompts: false,
            seen: None,
            listed: [None, None],
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ListKind {
    Resources,
    Templates,
}

/// The last listing of one kind, valid until the server announces another change.
struct Listed {
    changes: Option<u64>,
    outcome: std::result::Result<usize, &'static str>,
}

fn count_state(count: usize) -> Value {
    json!({"state": if count == 0 { "empty" } else { "loaded" }, "count": count})
}

/// `changes` is the current count of the live connection.
fn list_state(advertised: bool, changes: Option<u64>, listed: Option<&Listed>) -> Value {
    if !advertised {
        return json!({"state":"not_advertised"});
    }
    let state = match (changes, listed) {
        (None, _) => "disconnected",
        (_, None) => "not_loaded",
        (_, Some(listed)) if listed.changes != changes => "changed",
        (_, Some(listed)) => match listed.outcome {
            Ok(count) => return count_state(count),
            Err(_) => "error",
        },
    };
    match listed.map(|listed| listed.outcome) {
        Some(Err(error)) => json!({"state":state,"lastError":error}),
        _ => json!({"state":state}),
    }
}

/// Both lists of one server in one word.
fn summary(resources: &Value, templates: &Value) -> &'static str {
    let states = [resources, templates].map(|list| list["state"].as_str().unwrap_or_default());
    match states {
        ["not_advertised", _] => "not_advertised",
        ["disconnected", _] => "disconnected",
        ["error", _] | [_, "error"] => "error",
        ["changed", _] | [_, "changed"] => "changed",
        ["empty", "loaded"] => "template_only",
        ["loaded", _] | [_, "loaded"] => "loaded",
        ["empty", "empty"] => "empty",
        _ => "not_loaded",
    }
}

impl Extensions {
    fn live(&self, index: usize) -> Option<&Server> {
        self.servers.get(index).and_then(Option::as_ref)
    }

    fn has_live_resources(&self, allowed: impl Fn(&str) -> bool) -> bool {
        let mut known = self.registry.iter().enumerate();
        known.any(|(index, known)| known.resources && self.live(index).is_some() && allowed(&known.name))
    }

    pub(super) fn has_live_resource_server(&self) -> bool {
        self.has_live_resources(|_| true)
    }

    pub(super) fn has_live_resource_server_for(&self, policy: &Policy, helper: &str) -> bool {
        self.has_live_resources(|server| policy.resource_server_allowed(server, helper))
    }

    /// Checks one helper call without sending anything. `deferred` callers must have loaded the helper with ToolSearch,
    /// which already waited for the approved startup. For all others this waits for it, after the policy check. Returns every permitted resource server in name order, also a disconnected one, so that an
    /// unfiltered list names what it is missing.
    pub(crate) fn resource_guard(
        &mut self,
        name: &str,
        input: &Value,
        policy: &Policy,
        deferred: bool,
        cancel: &AtomicBool,
    ) -> Result<Vec<String>> {
        if !is_resource_tool(name) {
            return Err(format!("Unknown MCP resource tool: {name}"));
        }
        if policy.decide(name, &json!({})) == Decision::Deny {
            return Err(format!("{name} is denied by policy"));
        }
        self.finish_discovery(!deferred, cancel)?;
        let permitted = |resources_only: bool| -> Vec<String> {
            let known = self.registry.iter().filter(|known| known.resources || !resources_only);
            let names = known.map(|known| known.name.clone());
            let mut names: Vec<_> = names
                .filter(|server| policy.resource_server_allowed(server, name))
                .collect();
            names.sort();
            names
        };
        let target = match input.get("server") {
            None | Some(Value::Null) => None,
            Some(Value::String(server)) => Some(server.as_str()),
            Some(_) => return Err("MCP server name must be a string".into()),
        };
        let target = match (name, target) {
            ("ReadMcpResourceTool", None | Some("")) => {
                return Err("ReadMcpResourceTool requires a server name".into());
            }
            // As in the original tool, unlike for templates.
            ("ListMcpResourcesTool", Some("")) => None,
            (_, target) => target,
        };
        let servers = permitted(true);
        if let Some(target) = target {
            self.check_resource_target(target, &permitted(false))?;
        } else if !self.has_live_resource_server_for(policy, name) {
            return Err(if !servers.is_empty() {
                format!(
                    "{name} is unavailable: MCP servers not connected: {}",
                    servers.join(", ")
                )
            } else if self.has_live_resource_server() {
                format!("{name} is denied for all connected MCP resource servers by policy")
            } else {
                format!("{name} is unavailable: no connected MCP server supports resources")
            });
        }
        if deferred && policy.decide("ToolSearch", &json!({})) != Decision::Deny && !self.selected.contains(name) {
            return Err(format!("{name} is deferred; load it with ToolSearch first"));
        }
        Ok(servers)
    }

    /// Reads what live servers already sent. Never asks for a list or starts a server.
    fn drain_connections(&mut self, cancel: &AtomicBool) {
        let until = Instant::now() + RPC_TIMEOUT;
        for slot in &mut self.servers {
            // A cancelled drain would cost a healthy connection.
            if cancel.load(Ordering::Acquire) {
                return;
            }
            if slot.as_mut().is_some_and(|server| server.drain(until, cancel).is_err()) {
                *slot = None;
            }
        }
    }

    /// Names of the servers that are still connected, after reading what they already sent. A list change is no loss.
    pub(crate) fn connected(&mut self, cancel: &AtomicBool) -> Vec<String> {
        self.drain_connections(cancel);
        let live = self.servers.iter().flatten();
        live.map(|server| server.name.clone()).collect()
    }

    /// Whether a server was lost since its start, or none is running. One that failed to start beside running ones is
    /// no loss: it is named in every list, and only an explicit reconnect starts it again.
    pub(crate) fn lost_connection(&mut self, cancel: &AtomicBool) -> bool {
        let connected = self.connected(cancel).len();
        let started = self.registry.iter().filter(|known| known.failure.is_none()).count();
        connected < started || connected == 0 && !self.registry.is_empty()
    }

    /// Stops every server, also one that is still starting, and forgets its tools. The hooks stay in force. The names
    /// stay for `resource_status`, as disconnected.
    pub(crate) fn release_servers(&mut self) {
        self.pending = None;
        self.startup_error = None;
        self.tools.clear();
        self.selected.clear();
        self.servers.iter_mut().for_each(|slot| *slot = None);
        self.updated = true;
        self.sync_generation();
    }

    /// Takes a new number if a server announced a resource change or was lost since the last one.
    pub(super) fn sync_generation(&mut self) -> u64 {
        let mut changed = false;
        for (known, slot) in self.registry.iter_mut().zip(&self.servers) {
            let now = slot.as_ref().map(|server| server.resource_changes);
            changed |= known.seen != now;
            known.seen = now;
        }
        if changed {
            self.generation = next_generation();
        }
        self.generation
    }

    /// Equal numbers mean the same connections and no resource list change received in between. Startup that is
    /// already approved is adopted when it is ready, but not awaited.
    pub(crate) fn resource_generation(&mut self, cancel: &AtomicBool) -> Result<u64> {
        let until = Instant::now() + RPC_TIMEOUT;
        checkpoint(cancel, until)?;
        self.finish_discovery(false, cancel)?;
        self.drain_connections(cancel);
        if cancel.load(Ordering::Acquire) {
            return Err("process cancelled".into());
        }
        Ok(self.sync_generation())
    }

    /// As `resource_generation`, for callers that cannot report an error. A startup failure stays for the turn.
    pub(crate) fn poll_resources(&mut self, cancel: &AtomicBool) {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        match self.finish_discovery(false, cancel) {
            Ok(()) => self.drain_connections(cancel),
            Err(error) => self.startup_error = Some(error),
        }
    }

    /// The generation a listing starts from. Changes announced before it are part of that listing.
    pub(super) fn begin_listing(&mut self, cancel: &AtomicBool) -> std::result::Result<u64, ResourceError> {
        self.drain_connections(cancel);
        if cancel.load(Ordering::Acquire) {
            return Err(ResourceError::Cancelled);
        }
        Ok(self.sync_generation())
    }

    /// The generation the listed rows belong to. A change seen during the listing leaves the older number, which the
    /// next `resource_generation` no longer returns. A server lost during it is already named in the failures, so
    /// the rows of the others stay valid. Nothing is drained here: later news must not look like part of the list.
    pub(super) fn listing_generation(&mut self, started: u64) -> u64 {
        let mut servers = self.registry.iter().zip(&self.servers);
        let changed = servers.any(|(known, slot)| {
            let now = slot.as_ref().map(|server| server.resource_changes);
            now.is_some() && now != known.seen
        });
        if changed {
            started
        } else {
            self.sync_generation()
        }
    }

    /// Keeps counts and failure labels for `resource_status`, never rows. They belong to the changes `begin_listing`
    /// saw, so one received while the pages arrived makes them outdated at once. Call it before the next sync.
    pub(super) fn record_listing(&mut self, kind: ListKind, answered: &[ServerCount], failures: &[ServerFailure]) {
        let counts = answered.iter().map(|row| (&row.server, Ok(row.count)));
        let failed = failures.iter().map(|row| (&row.server, Err(row.kind.label())));
        for (name, outcome) in counts.chain(failed) {
            if let Some(known) = self.registry.iter_mut().find(|known| known.name == *name) {
                let changes = known.seen;
                known.listed[kind as usize] = Some(Listed { changes, outcome });
            }
        }
    }

    /// Capabilities and counts of every approved server. Asks nothing and contains no resource metadata.
    pub(crate) fn resource_status(&self) -> Value {
        let startup = self.startup_state();
        let servers = self.registry.iter().enumerate();
        let servers: Vec<_> = servers.map(|(index, known)| self.server_status(index, known)).collect();
        json!({"startup":startup,"servers":servers})
    }

    fn server_status(&self, index: usize, known: &Known) -> Value {
        if let Some(failure) = &known.failure {
            // Null, not false: it never said what it offers.
            let unknown = json!({"state":"error","lastError":failure.label});
            return json!({
                "server": known.name,
                "connected": false,
                "startupError": failure.reason,
                "capabilities": {"tools": null, "resources": null, "prompts": null},
                "tools": unknown,
                "summary": "error",
                "resources": unknown,
                "templates": unknown
            });
        }
        let live = self.live(index);
        let changes = live.map(|server| server.resource_changes);
        let list = |kind: ListKind| list_state(known.resources, changes, known.listed[kind as usize].as_ref());
        let (resources, templates) = (list(ListKind::Resources), list(ListKind::Templates));
        let tools = match live {
            _ if !known.tools => json!({"state":"not_advertised"}),
            None => json!({"state":"disconnected"}),
            Some(server) if server.dirty => json!({"state":"changed"}),
            Some(_) => count_state(self.tools.iter().filter(|tool| tool.server == index).count()),
        };
        json!({
            "server": known.name,
            "connected": live.is_some(),
            "capabilities": {
                "tools": known.tools,
                "resources": known.resources,
                "prompts": self.offers_prompts(&known.name).unwrap_or(known.prompts)
            },
            "tools": tools,
            "summary": summary(&resources, &templates),
            "resources": resources,
            "templates": templates
        })
    }
}
