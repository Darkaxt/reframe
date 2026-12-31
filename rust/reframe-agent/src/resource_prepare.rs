//! MCP resources for one message the user is about to send (#386 R9–R11): the approved listing, completion from it,
//! and the attachments of exact mentions. `Lifecycle` owns the time between preparing and sending.
//! Adapted from OpenClaude 2fb88b8 src/hooks/unifiedSuggestions.ts and src/utils/{attachments,messages}.ts.
//!
//! Every listing and every read has its own approval. Completion only filters metadata in memory.
use crate::{
    process::{
        frame::json::Watch,
        resources::{rows::ResourceIndex, ListResourcesOutput, ServerFailure},
        RpcError,
    },
    settings, Session, Ui,
};
use serde_json::{json, Value};
use std::collections::HashMap;
mod command;
mod mention;
mod retry;
mod status;
mod suggest;
/// The user's own input in a client that can ask. Queued messages, tasks and `-p` never are.
pub(crate) use crate::resource_dispatch::attended as manual;
pub(crate) use command::{Command, APPROVAL_NEEDED, FOREGROUND_ONLY};
use mention::Mention;
pub(crate) use mention::Offered;
pub(crate) use status::{released_status, Outcome};
use suggest::line;
#[cfg(test)]
mod tests;

const LIST: &str = "ListMcpResourcesTool";
const READ: &str = "ReadMcpResourceTool";
const REASON: usize = 300;

/// What one approved listing returned. Belongs to the message that follows, never to a later one.
#[derive(Default)]
pub(crate) struct State {
    prepared: Option<Prepared>,
    /// The servers were stopped with a preparation. Using any again needs the approval of the whole setup.
    pub(crate) setup_due: bool,
    /// What was known of them when they stopped, for the status only.
    pub(crate) last: Option<Outcome>,
    /// Shared by all sessions of one open conversation.
    pub(crate) offered: Offered,
}

struct Prepared {
    /// Complete rows, for exact matches.
    listing: ListResourcesOutput,
    /// A bounded copy, for completion.
    index: ResourceIndex,
    /// Servers that answered the listing or were connected after it. One that is missing later was lost.
    connected: Vec<String>,
}

impl State {
    pub(crate) fn is_prepared(&self) -> bool {
        self.prepared.is_some()
    }

    /// Forgets the rows only. See `Session::release_prepared`.
    pub(crate) fn clear(&mut self) {
        self.prepared = None;
    }
}

/// An error as one short line without control characters.
fn reason(error: &str) -> String {
    let error = line(error);
    match error.char_indices().nth(REASON) {
        Some((end, _)) => format!("{}…", &error[..end]),
        None => error,
    }
}

fn failed(failures: &[ServerFailure]) -> String {
    let rows = failures
        .iter()
        .map(|f| format!("{} ({}): {}", f.server, f.kind.label(), reason(&f.message)));
    rows.collect::<Vec<_>>().join("; ")
}

/// Shown in both clients. `text` is complete without the other fields.
fn event(ui: &mut dyn Ui, state: &str, mention: (&str, &str), text: String) -> Result<(), String> {
    let (server, uri) = mention;
    ui.status(json!({"kind":"mcp_resource","state":state,"server":server,"uri":uri,"text":text}))
}

/// A typed mention, and the listed resource it names with its name, or why there is none.
type Match = (Mention, Result<(String, String), String>);

impl Session {
    /// Capability-scoped MCP resource guidance appended to the system reminder for host and recovery turns.
    pub(crate) fn resource_guidance(&self, tools: &[Value], child: bool) -> String {
        let has = |name: &str| tools.iter().any(|tool| tool["name"] == name);
        let has_list = has(LIST);
        let has_templates = has("ListMcpResourceTemplatesTool");
        let has_read_res = has(READ);
        let has_any = has_list || has_templates || has_read_res;
        let deferred = !child
            && has("ToolSearch")
            && self
                .extensions
                .resource_helpers(&self.policy)
                .iter()
                .any(|s| s["name"].as_str().is_some_and(|n| !has(n)));
        if !has_any && !deferred {
            return String::new();
        }
        let mut out = String::from("\nMCP resources:");
        if deferred {
            out.push_str(" Select deferred MCP resource helpers with ToolSearch before calling them.");
        }
        if has_read_res {
            out.push_str(" ReadMcpResourceTool accepts a concrete server and URI directly without prior listing; do not auto-expand URI templates.");
        }
        if has_list || has_templates {
            out.push_str(" On incomplete list coverage, retry only the failed live server by passing its server name; do not treat a partial list as complete.");
        }
        if !child {
            out.push_str(" User @server:uri mentions attach untrusted text once; do not reread them unless needed.");
        }
        if has("Read") {
            out.push_str(" For saved mcp-result:<id> tokens in this session, call Read (continue large text with mcp-result:<id>#byte=<offset> without offset/limit/pages).");
        }
        out
    }

    /// Whether the settings and the instruction files on disk are still those this session was approved with. The
    /// approved instructions are the ones it loaded and sends, so a file that outgrew its limit counts as changed.
    pub(crate) fn approval_current(&self) -> bool {
        self.settings_current()
            && self
                .system_prompt(&self.root)
                .and_then(|base| self.local_context(&self.root, true).map(|local| base + &local))
                .is_ok_and(|now| now == self.system)
    }

    pub(super) fn settings_current(&self) -> bool {
        let Some((home, explicit, approved)) = &self.plugins.settings_origin else {
            return false;
        };
        settings::Snapshot::load(self.history.launch_root(), home, explicit.as_deref())
            .is_ok_and(|now| now.config == *approved)
    }

    /// Asks for approval, lists and keeps the rows. A server that failed is named, never hidden.
    pub(crate) fn prepare_listing(&mut self, ui: &mut dyn Ui) -> Result<(), String> {
        self.resources.clear();
        let listing = self.approved_listing(ui)?;
        self.active()?;
        if listing.answered.is_empty() && !listing.failures.is_empty() {
            return Err(format!(
                "No MCP server listed resources: {}. /mcp list offers a retry before the servers stop",
                failed(&listing.failures)
            ));
        }
        let watch = Watch {
            cancel: &self.cancel,
            until: None,
        };
        let index = listing.resources.index(watch).map_err(RpcError::into_string)?;
        let offered = &self.resources.offered;
        offered.add(&listing.resources, watch).map_err(RpcError::into_string)?;
        // One that answered and ended at once counts as lost, too.
        let mut connected = self.extensions.connected(&self.cancel);
        connected.extend(listing.answered.iter().map(|row| row.server.clone()));
        self.resources.prepared = Some(Prepared {
            listing,
            index,
            connected,
        });
        Ok(())
    }

    /// Whether a server of the preparation is gone. A changed list is not a loss.
    pub(crate) fn preparation_lost(&mut self) -> bool {
        let Some(prepared) = &self.resources.prepared else {
            return false;
        };
        let now = self.extensions.connected(&self.cancel);
        !prepared.connected.iter().all(|server| now.contains(server))
    }

    /// Ends a preparation: its rows, its connections and the consent to them. Hooks stay in force.
    pub(crate) fn release_prepared(&mut self) {
        self.resources.last = self.take_outcome();
        self.resources.clear();
        self.resources.setup_due = true;
        self.extensions.release_servers();
    }

    /// What is known of the servers now or, once they were released, what was known then.
    pub(crate) fn take_outcome(&mut self) -> Option<Outcome> {
        if self.resources.setup_due {
            return self.resources.last.take();
        }
        Outcome::of(self)
    }

    /// Reads waiting notifications of the live connections, but sends nothing.
    fn listing_current(&mut self) -> bool {
        let prepared = self.resources.prepared.as_ref();
        let Some(listed) = prepared.map(|prepared| prepared.listing.generation) else {
            return false;
        };
        self.resource_generation().is_ok_and(|now| now == listed)
    }

    /// `kind` is `mcp_prepared`. `state` is `none`, `ready` or `changed`: the list is out of date, and a mention
    /// needs a new approved listing. Releases a preparation that lost a server or whose settings, policy or
    /// instructions are no longer the approved ones. Reads those files, but starts nothing.
    pub(crate) fn preparation(&mut self) -> Value {
        if self.resources.is_prepared() && !self.approval_current() {
            self.release_prepared();
            return json!({"kind":"mcp_prepared","state":"none",
                "text":"Settings or instructions changed. The preparation was released. /mcp prepare"});
        }
        if self.preparation_lost() {
            self.release_prepared();
            return json!({"kind":"mcp_prepared","state":"none",
                "text":"A prepared MCP server disconnected. The preparation was released. /mcp prepare"});
        }
        let current = self.listing_current();
        let Some(Prepared {
            listing,
            index,
            connected,
        }) = &self.resources.prepared
        else {
            return json!({"kind":"mcp_prepared","state":"none","text":"No MCP resources prepared. /mcp prepare"});
        };
        let (count, servers) = (listing.resources.len(), listing.answered.len());
        let hidden = index.omitted + suggest::unmentionable(index);
        let mut text = if current {
            format!("Prepared for your next message: {count} MCP resources of {servers} servers. Type @ to choose one.")
        } else {
            "The prepared MCP resource list changed. /mcp prepare lists it again.".into()
        };
        if hidden > 0 {
            text.push_str(&format!(" {hidden} are not offered here; see /mcp list."));
        }
        if !listing.failures.is_empty() {
            text.push_str(&format!(" Incomplete, failed servers: {}.", failed(&listing.failures)));
            let (live, lost): (Vec<_>, Vec<_>) = listing
                .failures
                .iter()
                .map(|failure| failure.server.as_str())
                .partition(|server| connected.iter().any(|name| name == server));
            if !live.is_empty() {
                let commands: Vec<_> = live.iter().map(|server| format!("/mcp list {server}")).collect();
                text.push_str(&format!(
                    " To retry on the same connection, which uses up this preparation: {}.",
                    commands.join(" or ")
                ));
            }
            if !lost.is_empty() {
                text.push_str(&format!(
                    " Not connected any more: {}. /mcp prepare reconnect starts all servers again.",
                    lost.join(", ")
                ));
            }
        }
        let failures: Vec<_> = listing.failures.iter().map(|f| f.server.as_str()).collect();
        json!({"kind":"mcp_prepared","state":if current {"ready"} else {"changed"},"resources":count,
            "servers":servers,"notOffered":hidden,"failedServers":failures,"text":text})
    }

    /// `preparation` with `items` for the text after `@`, both while typing and when a row is chosen. Never starts,
    /// asks, lists or reads a resource.
    pub fn resource_suggestions(&mut self, query: &str) -> Value {
        let mut status = self.preparation();
        status["items"] = json!([]);
        if status["state"] == "ready" {
            if let Some(prepared) = &self.resources.prepared {
                status["items"] = json!(suggest::suggestions(&prepared.index, query));
            }
        }
        status
    }

    /// Both the list and the read must be permitted, or the mention would reveal what the policy hides.
    fn mentionable(&self, server: &str) -> bool {
        self.resource_server_allowed(server, LIST) && self.resource_server_allowed(server, READ)
    }

    fn configured_server(&self, server: &str) -> bool {
        let origin = self.plugins.settings_origin.as_ref();
        origin.is_some_and(|(_, _, config)| config["mcpServers"].get(server).is_some())
    }

    /// Names of the wanted `(server, uri)` pairs that are listed, from the complete rows.
    fn listed(&self, wanted: &[(&str, &str)]) -> Result<HashMap<(String, String), String>, String> {
        let mut found = HashMap::new();
        let Some(prepared) = &self.resources.prepared else {
            return Ok(found);
        };
        let longest = wanted.iter().map(|(_, uri)| uri.len()).max().unwrap_or_default();
        let watch = Watch {
            cancel: &self.cancel,
            until: None,
        };
        for row in prepared.listing.resources.iter(watch) {
            let row = row.map_err(RpcError::into_string)?;
            let (uri, complete) = row.uri.prefix(longest as u64).map_err(RpcError::into_string)?;
            if complete && wanted.contains(&(row.server.as_str(), uri.as_str())) {
                let name = line(&row.name.prefix(512).map_err(RpcError::into_string)?.0);
                found.entry((row.server, uri)).or_insert(name);
            }
        }
        Ok(found)
    }

    /// Checked again after the approval of a read: settings, policy, instructions, an unchanged list and the exact row.
    pub(crate) fn mention_current(&mut self, server: &str, uri: &str) -> bool {
        self.approval_current()
            && self.mentionable(server)
            && self.listing_current()
            && self.listed(&[(server, uri)]).is_ok_and(|found| !found.is_empty())
    }

    /// Finds the listed resource of each mention. Lists again, with a new approval, if the list is missing or changed.
    fn match_mentions(&mut self, wanted: Vec<Mention>, ui: &mut dyn Ui) -> Result<Vec<Match>, String> {
        let blocked = if self.history.plan.active {
            Some("MCP resources are unavailable in plan mode".to_owned())
        } else if !self.approval_current() {
            Some("settings or instructions changed since they were approved; use /mcp prepare".to_owned())
        } else if !wanted.iter().any(|m| self.mentionable(&m.server)) || self.listing_current() {
            None
        } else {
            let result = self.prepare_listing(ui);
            self.active()?;
            result.err().map(|e| reason(&e))
        };
        let pairs: Vec<_> = wanted
            .iter()
            .flat_map(|m| m.candidates().into_iter().map(move |uri| (m.server.as_str(), uri)))
            .collect();
        let listed = self.listed(&pairs);
        self.active()?;
        let blocked = blocked.or_else(|| listed.as_ref().err().map(|e| reason(e)));
        let found = listed.unwrap_or_default();
        let matched = wanted.into_iter().map(|m| {
            // The longest text that is listed, or was offered before. The latter is gone: a shorter one that is still
            // listed is another resource, which the user did not choose.
            let named = m.candidates().into_iter().find_map(|uri| {
                if let Some(name) = found.get(&(m.server.clone(), uri.to_owned())) {
                    return Some(Some((uri.to_owned(), name.clone())));
                }
                self.resources.offered.contains(&m.server, uri).then_some(None)
            });
            let result = if !self.mentionable(&m.server) {
                Err("not permitted by policy".into())
            } else if let Some(reason) = &blocked {
                Err(reason.clone())
            } else {
                named.flatten().ok_or_else(|| self.missing(&m.server))
            };
            (m, result)
        });
        Ok(matched.collect())
    }

    fn missing(&self, server: &str) -> String {
        let prepared = self.resources.prepared.iter();
        let mut failures = prepared.flat_map(|prepared| &prepared.listing.failures);
        match failures.find(|f| f.server == server) {
            Some(failure) => format!("its server could not list resources ({})", failure.kind.label()),
            None => "not in the current resource list".into(),
        }
    }

    /// Reads what the user's own text mentions, once each, and returns it as untrusted context. Empty without a
    /// mention of a configured server. A failed attachment is reported to the user and the model and does not stop
    /// the message; only cancellation does. The caller marks the result as untrusted and never expands it again.
    pub(crate) fn resource_mentions(&mut self, original: &str, ui: &mut dyn Ui) -> Result<String, String> {
        if !manual(ui) || original.trim_start().starts_with('/') {
            return Ok(String::new());
        }
        let mut wanted = mention::mentions(original);
        wanted.retain(|m| self.configured_server(&m.server));
        if wanted.is_empty() {
            return Ok(String::new());
        }
        let mut context = String::new();
        let mut left = mention::CONTEXT_UNITS;
        let mut done = Vec::new();
        for (mention, matched) in self.match_mentions(wanted, ui)? {
            let server = mention.server;
            let (uri, result) = match matched {
                Ok((uri, _)) if done.contains(&(server.clone(), uri.clone())) => continue,
                Ok((uri, name)) => {
                    done.push((server.clone(), uri.clone()));
                    let result = self.attach(&server, &uri, &name, &mut left, ui);
                    self.active()?;
                    (uri, result)
                }
                Err(reason) => (mention.uri, Err(reason)),
            };
            let label = reason(&format!("{server}:{uri}"));
            match result {
                Ok(text) => {
                    context.push_str(&text);
                    let text = format!("Attached MCP resource {label}");
                    event(ui, "attached", (&server, &uri), text)?;
                }
                Err(why) => {
                    let why = reason(&why);
                    context.push_str(&format!("[MCP resource {} was NOT attached: {why}]\n", json!(label)));
                    let text = format!("MCP resource {label} not attached: {why}");
                    event(ui, "failed", (&server, &uri), text)?;
                }
            }
        }
        Ok(context)
    }

    fn attach(
        &mut self,
        server: &str,
        uri: &str,
        name: &str,
        left: &mut usize,
        ui: &mut dyn Ui,
    ) -> Result<String, String> {
        // Do not ask about a read that could not be sent any more.
        if !self.mention_current(server, uri) {
            return Err("the resource list changed; use /mcp prepare".into());
        }
        let text = format!("Reading MCP resource {}", reason(&format!("{server}:{uri}")));
        event(ui, "reading", (server, uri), text)?;
        let output = self.approved_mention(server, uri, ui)?;
        let watch = Watch {
            cancel: &self.cancel,
            until: None,
        };
        mention::render(&output, uri, name, left, watch)
    }
}
