//! Install deferred tools and apply current visibility together at each model boundary.
use super::*;

pub(super) fn agent_schema() -> Value {
    let mut entry=schema("Agent","prompt","Run an isolated, synchronous read-only subtask on the same model with up to eight steps. Set tools to null or omit for all eligible tools; [\"*\"] also selects all. Use [] for none or list names to restrict.");
    entry["input_schema"]["properties"]["tools"] = json!({"type":["array","null"],"items":{"type":"string"}});
    entry
}

// The classifier and REPL wrapper decide eligibility, never consent. Local /lsp query
// uses the same nonprimitive dispatch gate as an explicitly selected Explore tool.
#[derive(Clone, Copy)]
pub(crate) enum Surface<'a> {
    Parent,
    Explore(&'a Value),
    Wrapper,
}
impl Surface<'_> {
    pub(super) fn accepts(self, name: &str) -> bool {
        let nonprimitive = matches!(name, "WebSearch" | "LSP") || process::is_resource_tool(name);
        let safe_read = nonprimitive || matches!(name, "Read" | "Glob" | "Grep");
        match self {
            Self::Parent => true,
            Self::Wrapper => nonprimitive,
            Self::Explore(input) => {
                safe_read
                    && input["run_in_background"] != true
                    && input.get("tools").filter(|v| !v.is_null()).is_none_or(|names| {
                        names
                            .as_array()
                            .is_some_and(|tools| tools.iter().any(|t| t == name || t == "*"))
                    })
            }
        }
    }
}
impl Session {
    pub(super) fn explore_inventory(&mut self, input: &Value, interactive: bool) -> Vec<Value> {
        self.refresh_language_inventory();
        let surface = Surface::Explore(input);
        files::schemas(self.provider.name == "chatgpt")
            .into_iter()
            .chain(interactive.then(|| search::schema(self)).flatten())
            .chain(self.language_selection(interactive, surface))
            .chain(self.extensions.resource_helpers(&self.policy).into_iter().cloned())
            .filter(|s| s["name"].as_str().is_some_and(|n| surface.accepts(n)) && self.visible(s))
            .collect()
    }
    pub(super) fn language_selection(&self, interactive: bool, surface: Surface<'_>) -> Option<Value> {
        self.lsp_schema(interactive)
            .filter(|s| surface.accepts("LSP") && self.visible(s))
    }
    pub(super) fn visible(&self, schema: &Value) -> bool {
        if schema["name"] == "Monitor" && self.policy.decide("Bash", &json!({})) == permissions::Decision::Deny {
            return false;
        }
        if schema["name"] == "Exec" && self.direct_refusal(false).is_some() {
            return false;
        }
        if schema["name"] == "RepoMap" && !self.can_map() {
            return false;
        }
        let Some(name) = schema["name"].as_str() else {
            return false;
        };
        if self.history.plan.active {
            if !matches!(
                name,
                "Read" | "Write" | "Edit" | "Glob" | "Grep" | "LSP" | "AskUserQuestion" | "ExitPlanMode"
            ) {
                return false;
            }
        } else if name == "ExitPlanMode"
            || name == "EnterPlanMode"
                && (self.policy.decide("ExitPlanMode", &json!({})) == permissions::Decision::Deny
                    || self.policy.decide("Write", &json!({})) == permissions::Decision::Deny)
        {
            return false;
        }
        if name == "WebFetch" {
            return self.policy.web_visible();
        }
        self.policy.decide(name, &json!({})) != permissions::Decision::Deny
    }
    pub(super) fn discover(&mut self, input: &Value, interactive: bool) -> Result<String, String> {
        if self.history.plan.active {
            return Err("ToolSearch is unavailable in plan mode".into());
        }
        self.refresh_language_inventory();
        self.extensions.lsp = self.language_selection(interactive, Surface::Parent);
        let mut found = self.extensions.search(&self.policy, input, &self.cancel)?;
        if let Some(note) = self.extensions.startup_note() {
            found.push('\n');
            found.push_str(&note);
        }
        Ok(found)
    }
    /// Checks one resource helper call, before and again after consent. Returns the permitted servers by name, also
    /// disconnected ones. Only the parent selects tools with ToolSearch, so only it must have loaded the helper. The
    /// others may be the first to need the approved servers, so they wait for a startup that is still running.
    pub(crate) fn resource_guard(
        &mut self,
        name: &str,
        input: &Value,
        surface: Surface<'_>,
    ) -> Result<Vec<String>, String> {
        if self.history.plan.active {
            return Err(format!("{name} is unavailable in plan mode"));
        }
        if !surface.accepts(name) {
            return Err(format!("{name} is not available to this caller"));
        }
        let deferred = matches!(surface, Surface::Parent);
        self.extensions
            .resource_guard(name, input, &self.policy, deferred, &self.cancel)
    }
    pub(super) fn resource_server_allowed(&self, server: &str, helper: &str) -> bool {
        self.policy.resource_server_allowed(server, helper)
    }
    /// Changes when a server is replaced or lost, or announces another resource list. Reads only what connected
    /// servers already sent.
    pub(crate) fn resource_generation(&mut self) -> Result<u64, String> {
        self.extensions.resource_generation(&self.cancel)
    }
    /// The resource helpers an approved embedding may call now. Offering them neither starts a server nor loads
    /// them for the model.
    pub fn resource_inventory(&mut self) -> Vec<Value> {
        self.extensions.poll_resources(&self.cancel);
        let helpers = self.extensions.resource_helpers(&self.policy).into_iter();
        helpers
            .filter(|s| s["name"].as_str().is_some_and(|n| Surface::Wrapper.accepts(n)) && self.visible(s))
            .cloned()
            .collect()
    }
    /// Capabilities and last known counts per approved server, without their content.
    pub fn resource_status(&self) -> Value {
        self.extensions.resource_status()
    }
    pub(super) fn inventory(
        &mut self,
        tools: &[Value],
        interactive: bool,
        interviews: bool,
    ) -> Result<Vec<Value>, String> {
        let web_search = interactive
            .then(|| search::schema(self))
            .flatten()
            .filter(|s| self.visible(s));
        self.extensions.set_web_search(web_search);
        let language = self.language_selection(interactive, Surface::Parent);
        let plan = self.history.plan.active;
        self.extensions.lsp = if plan { None } else { language.clone() };
        let mut eager = Vec::new();
        self.extensions.interactions.clear();
        if interactive && interviews {
            for schema in plan::schemas().into_iter().chain([question::schema()]) {
                if !self.visible(&schema) {
                    continue;
                }
                if plan || self.history.plan.more_questions {
                    eager.push(schema);
                } else {
                    self.extensions.interactions.push(schema);
                }
            }
        }
        // Unattended turns may learn that these exist; running them is checked separately.
        let worktree = self.worktree_schemas();
        self.extensions.interactions.extend(worktree);
        let available: Vec<_> = tools
            .iter()
            .cloned()
            .chain(eager)
            .chain(self.extensions.available(&self.policy))
            .chain(language.filter(|_| plan))
            .filter(|t| self.visible(t))
            .collect();
        let mut names = HashSet::new();
        if !available.iter().all(|t| names.insert(&t["name"])) {
            return Err("Conflicting tool names".into());
        }
        Ok(available)
    }
}

#[cfg(test)]
mod tests;
