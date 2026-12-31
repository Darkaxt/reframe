//! Common tool approval, including the direct-command hook coverage check.
use super::*;

/// Strict providers send null for fields the model left out. Null metadata still means removal.
pub(super) fn task_patch(input: &Value) -> Value {
    let mut patch = input.clone();
    if let Some(fields) = patch.as_object_mut() {
        fields.retain(|key, value| {
            !value.is_null()
                || !matches!(
                    key.as_str(),
                    "subject" | "description" | "owner" | "status" | "activeForm" | "addBlocks" | "addBlockedBy"
                )
        });
    }
    patch
}

impl Session {
    pub(super) fn call(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
        ui: &mut dyn Ui,
        child: bool,
    ) -> Result<Value, String> {
        if name == "LSP" {
            return self.lsp_invoke(input, id, ui);
        }
        if name == "WebSearch" {
            self.active()?;
            return search::invoke(self, input, id, ui, child);
        }
        let result = self.invoke(name, input, id, ui, child, false)?;
        if !child && name == "Bash" {
            if let Some(file) = history::shell_edit(input) {
                self.track_language_file(&file);
            }
        }
        if !child && matches!(name, "Edit" | "Write" | "NotebookEdit") && !plan::document(name, input) {
            if let Some(file) = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str()) {
                self.language_save(file, ui);
            }
        }
        Ok(result)
    }
    pub(super) fn authorize(
        &mut self,
        name: &str,
        input: &Value,
        payload: &mut Value,
        refusal: Option<&'static str>,
        ui: &mut dyn Ui,
    ) -> Result<(), String> {
        self.authorize_route(name, input, payload, refusal, ui, false)
    }
    pub(super) fn authorize_route(
        &mut self,
        name: &str,
        input: &Value,
        payload: &mut Value,
        refusal: Option<&'static str>,
        ui: &mut dyn Ui,
        local_export: bool,
    ) -> Result<(), String> {
        let checklist = matches!(name, "TaskCreate" | "TaskList" | "TaskGet" | "TaskUpdate" | "TodoWrite");
        let document = plan::document(name, input);
        let policy = self.policy.decide(name, input);
        let denied = if refusal.is_some() {
            refusal
        } else if self.history.plan.active
            && !(document
                || local_export && name == "Write"
                || matches!(
                    name,
                    "Read" | "Glob" | "Grep" | "LSP" | "AskUserQuestion" | "ExitPlanMode"
                ))
        {
            Some("Plan mode forbids this operation")
        } else if policy == permissions::Decision::Deny
            || name == "Monitor" && self.policy.decide("Bash", input) == permissions::Decision::Deny
            || name == "RepoMap" && !self.can_map()
        {
            Some("Tool denied by permission policy")
        } else {
            // OpenClaude hooks.ts: PreToolUse can require a prompt even for
            // normally automatic tools. Neither hook can mint UI consent.
            let pre = self.hook("PreToolUse", payload.clone())?;
            if matches!(name, "AskUserQuestion" | "EnterPlanMode" | "ExitPlanMode") {
                let rule = self.policy.explicit_ask(name, input);
                payload["requireConfirmation"] = json!(pre.ask || rule);
                payload["reviewReason"] = json!(if pre.ask {
                    pre.ask_reason.as_deref().map_or_else(
                        || "Review requested by PreToolUse".to_owned(),
                        |reason| format!("PreToolUse: {reason}"),
                    )
                } else if rule {
                    format!("Permission rule requests review of {name}")
                } else if name == "AskUserQuestion" {
                    "Only you can answer. A response never grants tool permission.".into()
                } else {
                    "Interactive plan decision required".into()
                });
            }
            // Only the internal review path can mark a user-selected file or a draft save.
            // Explicit Allow is still required; an Ask rule or hook always prompts.
            let selected = payload["reviewSelection"] == true && (name == "Read" || document && name == "Write");
            let automatic =
                (checklist || selected) && policy == permissions::Decision::Allow || name == "AskUserQuestion";
            if pre.denied {
                Some("Tool denied by PreToolUse hook")
            } else if automatic && !pre.ask {
                None
            } else if self.hook("PermissionRequest", payload.clone())?.denied {
                Some("Tool denied by PermissionRequest hook")
            } else if matches!(name, "EnterPlanMode" | "ExitPlanMode") || self.worktree_prompts(name, input) {
                // The caller must collect a typed or prepared decision after the hook gate.
                None
            } else {
                self.active()?;
                let view = self.worktree_view(name);
                (!ui.approve(name, view.as_ref().unwrap_or(input))).then_some("User rejected tool use")
            }
        };
        if let Some(reason) = denied {
            payload["reason"] = json!(reason);
            self.hook("PermissionDenied", payload.clone())?;
            return Err(reason.into());
        }
        self.active()
    }
    pub(super) fn after_tool(
        &mut self,
        name: &str,
        mut payload: Value,
        result: Result<Value, String>,
        launched: Option<String>,
    ) -> Result<Value, String> {
        let event = match &result {
            Ok(value) => {
                payload["tool_response"] = if name == "LSP" && value.is_object() {
                    self.language_hook(&payload, value)
                } else if value.is_string() {
                    value.clone()
                } else if matches!(name, "AskUserQuestion" | "ExitPlanMode") {
                    value[0]["text"].clone()
                } else {
                    json!("Structured Read result")
                };
                "PostToolUse"
            }
            Err(error) => {
                payload["error"] = json!(error);
                payload["is_interrupt"] = json!(self.cancel.load(Ordering::Acquire));
                "PostToolUseFailure"
            }
        };
        if let Err(e) = self.hook(event, payload) {
            if let Some(id) = launched {
                let _ = self.jobs.control(&format!("stop {id}"));
            }
            if name == "Read" {
                // A failed post hook withholds the result from the model.
                self.files = files::Files::default();
            }
            Err(format!(
                "Post hook failed; operation already attempted, do not repeat: {e}"
            ))
        } else {
            if let Some(id) = launched {
                self.jobs.accept_stream(&id);
            }
            result
        }
    }
    pub(super) fn direct_refusal(&self, child: bool) -> Option<&'static str> {
        if child {
            Some("Read-only subagents cannot use Exec")
        } else if self.history.plan.active {
            Some("Plan mode forbids Exec")
        } else if ["Exec", "Bash", "PowerShell"]
            .iter()
            .any(|tool| self.policy.decide(tool, &json!({})) == permissions::Decision::Deny)
        {
            Some("Exec denied by command permission policy")
        } else if !self.extensions.covers_direct_commands() {
            Some("Shell hook matcher does not cover Exec")
        } else {
            None
        }
    }
    pub(super) fn can_map(&self) -> bool {
        ["Read", "Grep", "Glob"]
            .iter()
            .all(|name| self.policy.decide(name, &json!({})) != permissions::Decision::Deny)
    }
}
