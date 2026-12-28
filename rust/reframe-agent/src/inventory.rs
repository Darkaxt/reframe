//! Install deferred tools and apply current visibility together at each model boundary.
use super::*;

pub(super) fn agent_schema() -> Value {
    let mut entry=schema("Agent","prompt","Run an isolated, synchronous read-only subtask on the same model with up to eight steps. Set tools to null or omit for all eligible tools; [\"*\"] also selects all. Use [] for none or list names to restrict.");
    entry["input_schema"]["properties"]["tools"] = json!({"type":["array","null"],"items":{"type":"string"}});
    entry
}

#[test]
fn strict_agent_preserves_default_and_empty_selections() {
    let transformed = crate::codex_schema::tools(&[agent_schema()]);
    let schema = &transformed[0]["parameters"];
    assert!(schema["required"].as_array().unwrap().contains(&json!("tools")));
    assert_eq!(schema["properties"]["tools"]["type"], json!(["array", "null"]));
    for input in [json!({}), json!({"tools":null}), json!({"tools":["*"]})] {
        assert!(Surface::Explore(&input).accepts("LSP"));
    }
    assert!(!Surface::Explore(&json!({"tools":[]})).accepts("LSP"));
}

// The classifier and REPL wrapper decide eligibility, never consent. Local /lsp query
// uses the same nonprimitive dispatch gate as an explicitly selected Explore tool.
#[derive(Clone, Copy)]
pub(super) enum Surface<'a> {
    Parent,
    Explore(&'a Value),
    Wrapper,
}
impl Surface<'_> {
    pub(super) fn accepts(self, name: &str) -> bool {
        let safe_read = matches!(name, "Read" | "Glob" | "Grep" | "WebSearch" | "LSP");
        let nonprimitive = matches!(name, "WebSearch" | "LSP");
        match self {
            Self::Parent => true,
            Self::Wrapper => nonprimitive && safe_read,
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
        self.refresh_language_inventory();
        self.extensions.lsp = self.language_selection(interactive, Surface::Parent);
        self.extensions.search(&self.policy, input, &self.cancel)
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
