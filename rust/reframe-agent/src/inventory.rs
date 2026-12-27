//! Install deferred tools and apply current visibility together at each model boundary.
use super::*;

impl Session {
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
        self.extensions.lsp = self.lsp_schema(interactive);
        self.extensions.search(&self.policy, input, &self.cancel)
    }
    pub(super) fn inventory(&mut self, tools: &[Value], interactive: bool) -> Result<Vec<Value>, String> {
        let web_search = interactive
            .then(|| search::schema(self))
            .flatten()
            .filter(|s| self.visible(s));
        self.extensions.set_web_search(web_search);
        let language = self.lsp_schema(interactive);
        let plan = self.history.plan.active;
        self.extensions.lsp = if plan { None } else { language.clone() };
        let available: Vec<_> = tools
            .iter()
            .cloned()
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
