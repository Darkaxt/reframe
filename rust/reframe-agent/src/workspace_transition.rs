//! Move a session between its launch directory and a worktree, and the shared
//! EnterWorktree/ExitWorktree dispatch. Adapted from OpenClaude
//! src/tools/{EnterWorktreeTool,ExitWorktreeTool} @ 2fb88b8.
//!
//! Only the effective root moves. Transcript, settings origin, policy and the
//! approved hook snapshot stay with the launch directory.
use super::*;

const RESUBMIT: &str = "Worktree changes need the user's own message in an interactive main session. Nothing changed and nothing is queued. Ask the user to send the request again in this conversation while it is open interactively.";
const USAGE: &str = "Use /worktree, /worktree enter [name], /worktree keep or /worktree remove [--discard]";

pub(super) fn is_worktree(name: &str) -> bool {
    matches!(name, "EnterWorktree" | "ExitWorktree")
}

pub(super) fn schemas() -> [Value; 2] {
    [
        json!({"name":"EnterWorktree","description":"Create an isolated worktree, or reopen a kept one by its exact name once its saved record is verified, and move the session into it. One kept by another conversation can be used but not removed from here. Use ONLY when the user explicitly says \"worktree\". A request for a branch, a fix or a feature is not one; use normal Git there. Needs a Git repository or configured WorktreeCreate and WorktreeRemove hooks, and no active worktree session. The user reviews base, location and setup first. Request it alone: later calls in the same batch do not run.",
            "input_schema":{"type":"object","properties":{"name":{"type":["string","null"],"description":"Optional. Segments separated by \"/\" of letters, digits, dots, underscores and dashes; 64 characters in total. Generated when omitted."}},"additionalProperties":false}}),
        json!({"name":"ExitWorktree","description":"Leave the worktree entered with EnterWorktree and return to the original directory. Use only when the user asks to leave. Never touches worktrees made in another way; without an active worktree session it does nothing. Request it alone: later calls in the same batch do not run.",
            "input_schema":{"type":"object","properties":{
                "action":{"type":"string","enum":["keep","remove"],"description":"\"keep\" leaves everything on disk. \"remove\" deletes a Git worktree and then its branch, which can remain if Git cannot delete it safely; the result says so. A worktree made by a hook is removed only by the WorktreeRemove hook. Removal is refused while background commands use the worktree: wait for them, ask the user before stopping any, or use \"keep\"."},
                "discard_changes":{"type":["boolean","null"],"description":"Only with \"remove\". Removal is refused while there are uncommitted files or new commits; set true only after the user confirmed losing the listed work."}},
                "required":["action"],"additionalProperties":false}}),
    ]
}

impl Session {
    /// OpenClaude simple mode: a reduced tool pool without plugins or worktrees.
    pub(crate) fn simple_mode(&self) -> bool {
        self.plugins.bare
            || self.plugins.trusted["bare"] == true
            || std::env::var("OPENCLAUDE_SIMPLE")
                .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
    }

    /// What the model may discover. Not consent: `worktree_tool` checks the caller again.
    pub(super) fn worktree_schemas(&self) -> Vec<Value> {
        if self.simple_mode() {
            return vec![];
        }
        schemas().into_iter().filter(|s| self.visible(s)).collect()
    }

    /// The engine shows a prepared, revalidated view for these. Everything else gets the ordinary prompt.
    pub(super) fn worktree_prompts(&self, name: &str, input: &Value) -> bool {
        if name != "ExitWorktree" {
            return name == "EnterWorktree";
        }
        let status = self.worktree_status();
        status["state"] == "none"
            || input["action"] == "remove" && (status["backend"] != "hook" || self.extensions.has_worktree_remove())
    }
    pub(super) fn worktree_view(&self, name: &str) -> Option<Value> {
        (name == "ExitWorktree").then(|| {
            let status = self.worktree_status();
            json!({"action":"leave the worktree and keep it on disk","worktreePath":status["path"],
                "worktreeBranch":status["branch"],"recovery":status["recovery"],"returnTo":status["originalCwd"]})
        })
    }

    pub(super) fn worktree_tool(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
        ui: &mut dyn Ui,
        child: bool,
    ) -> Result<Value, String> {
        if child || !ui.interactive() || !ui.interviews_allowed() {
            return Err(RESUBMIT.into());
        }
        if self.simple_mode() {
            return Err("Worktree tools are unavailable in simple mode".into());
        }
        // Strict providers send null for omitted fields.
        let mut input = input.clone();
        if let Some(fields) = input.as_object_mut() {
            fields.retain(|_, v| !v.is_null());
        }
        let mut payload = json!({"tool_name":name,"tool_input":input,"tool_use_id":id});
        self.authorize(name, &input, &mut payload, None, ui)?;
        let before = self.root.clone();
        self.workspace_note = None;
        let mut result = self.worktree_call(name, &input, ui);
        self.sync_workspace();
        if let Some(note) = self.workspace_note.take() {
            result = match result {
                Ok(text) => Ok(with_note(&text, &note)),
                Err(e) => Err(format!("{e} {note}")),
            };
        }
        if self.root != before {
            // Display only. A closed view must not turn a finished move into a failure.
            let _ = ui.status(self.status());
        }
        if let Err(reason) = &result {
            if reason.starts_with("User rejected") {
                payload["reason"] = json!(reason);
                self.hook("PermissionDenied", payload)?;
                return Err(reason.clone());
            }
        }
        self.after_tool(name, payload, result.map(Value::String), None)
    }

    /// Switch every root-dependent part at once. On error the previous root, reads,
    /// hooks and servers stay in effect; stopped language servers start again on demand.
    pub(crate) fn rebind_workspace(&mut self, root: PathBuf, ui: &mut dyn Ui) -> Result<(), String> {
        self.active()?;
        if !root.is_absolute() || !root.is_dir() {
            return Err("Workspace directory is unavailable".into());
        }
        if root == self.root {
            return Ok(());
        }
        let system = self.system_prompt(&root)? + &self.local_context(&root, ui.interactive())?;
        // A relative argument names another program in another checkout, so approval
        // for one directory does not cover the next. Approved hooks are enforcement and always follow.
        let mut servers = self.servers.clone();
        let mut approved = false;
        let mut note = None;
        if servers.as_object().is_some_and(|m| !m.is_empty()) {
            if self.resources.setup_due || !self.settings_current() || !resource_dispatch::attended(ui) {
                servers = Value::Null;
                note = Some(
                    "MCP approval is unavailable or expired; servers remain off. Use /mcp prepare to reconnect."
                        .to_owned(),
                );
            } else if !self.server_roots.contains(&root) {
                approved = ui.approve(
                    "Start these MCP commands in the new workspace",
                    &json!({"workspace":root,"mcpServers":process::preview_config(&servers)}),
                );
                self.active()?;
                if !approved || !self.settings_current() {
                    approved = false;
                    servers = Value::Null;
                    note = Some(
                        "MCP servers were not approved for this directory or settings changed; they are off here."
                            .to_owned(),
                    );
                }
            }
        }
        let eager = self.policy.decide("ToolSearch", &json!({})) == permissions::Decision::Deny;
        let extensions = self.extensions.prepare_relocation(self.workspace(&root)?, &servers)?;
        self.language.relocate()?;
        self.active()?;

        // The root change is now committed. Server startup failure is reported in the new workspace,
        // never as a rolled-back move or a reason to keep the previous workspace's processes alive.
        extensions.commit(&mut self.extensions, eager, &self.cancel);
        self.resources.clear();
        self.resources.last = None;
        self.system = system;
        self.files = Default::default();
        self.maps.clear();
        self.history.plan.forget_read();
        if approved {
            self.server_roots.push(root.clone());
        }
        self.root = root;
        self.workspace_note = note;
        self.sync_workspace();
        Ok(())
    }

    /// For /status and /worktree. Empty when there is nothing to report.
    pub(super) fn worktree_text(&self, all: bool) -> String {
        let status = self.worktree_status();
        let field = |v: &Value, key: &str| v[key].as_str().unwrap_or("none").to_owned();
        let mut rows = Vec::new();
        if status["state"] == "active" {
            // Absent for a detached HEAD, outside Git and in older records.
            let original = status["originalBranch"]
                .as_str()
                .map_or_else(String::new, |branch| format!(" · original branch: {branch}"));
            let branch = crate::worktree::observed_branch_label(&status).unwrap_or("none");
            rows.push(format!(
                "Worktree: {} · {} · branch: {branch} · original directory: {}{original}",
                field(&status, "name"),
                field(&status, "path"),
                field(&status, "originalCwd")
            ));
            if status["path"].as_str().is_none_or(|p| Path::new(p) != self.root) {
                rows.push(format!("Current directory: {}", self.root.display()));
            }
        } else if let Some(reason) = status["recovery"].as_str() {
            rows.push(format!("Worktree recovery: {reason}"));
        } else if all {
            rows.push(format!("No active worktree. Working in {}", self.root.display()));
        } else if self.root != self.history.launch_root() {
            rows.push(format!("Current directory: {}", self.root.display()));
        }
        for (label, key) in [("Notice", "notice"), ("Git outside this session", "manualGit")] {
            if let Some(text) = status[key].as_str() {
                rows.push(format!("{label}: {text}"));
            }
        }
        if all {
            for kept in status["retained"].as_array().into_iter().flatten() {
                rows.push(format!(
                    "Kept: {} · {} · branch: {}",
                    field(kept, "name"),
                    field(kept, "path"),
                    field(kept, "branch")
                ));
            }
            rows.push(USAGE.into());
        }
        rows.join("\n")
    }

    /// The user's own control in console and chat. Same policy, hooks and approval as the tools.
    pub(super) fn worktree_command(&mut self, args: &str, ui: &mut dyn Ui) -> Result<(), String> {
        let (name, input) = match args.split_whitespace().collect::<Vec<_>>().as_slice() {
            [] | ["status"] => return ui.local(&self.worktree_text(true)),
            ["enter"] => ("EnterWorktree", json!({})),
            ["enter", slug] => ("EnterWorktree", json!({"name":slug})),
            ["keep"] => ("ExitWorktree", json!({"action":"keep"})),
            ["remove"] => ("ExitWorktree", json!({"action":"remove"})),
            ["remove", "--discard"] => ("ExitWorktree", json!({"action":"remove","discard_changes":true})),
            _ => return Err(USAGE.into()),
        };
        let before = self.root.clone();
        let result = self.invoke(name, &input, &uuid::Uuid::new_v4().to_string(), ui, false, true);
        self.record_move(&before, result.as_ref().map(message))?;
        ui.local(&message(&result?))
    }

    /// The model did not see a local control. Without a record it would keep using old paths.
    fn record_move(&mut self, before: &Path, outcome: Result<String, &String>) -> Result<(), String> {
        if self.root == before {
            return Ok(());
        }
        let text = format!(
            "<system-reminder>The user moved this session with a local control. Not a request to act.\nPrevious directory: {}\nCurrent directory: {}\nFiles can differ; read them again before editing.\n</system-reminder>",
            before.display(),
            self.root.display()
        );
        self.history
            .append(
                &self.provider.name,
                json!({"role":"user","content":text}),
                "agent_worktree_notice",
            )
            .map_err(|e| {
                let outcome = outcome.unwrap_or_else(|e| e.clone());
                format!("{outcome} The move could not be added to the conversation: {e}")
            })
    }

    /// `/worktree` and `/cd`. None for every other prompt.
    pub(super) fn workspace_command(&mut self, prompt: &str, ui: &mut dyn Ui) -> Option<Result<(), String>> {
        let args = |name: &str| {
            prompt
                .trim()
                .strip_prefix(name)
                .filter(|s| s.is_empty() || s.starts_with(char::is_whitespace))
                .map(str::trim)
        };
        if let Some(args) = args("/worktree") {
            return Some(self.worktree_command(args, ui));
        }
        args("/cd").map(|path| self.directory_command(path, ui))
    }

    /// The user's own control, never a tool. The transition engine decides where it may lead.
    fn directory_command(&mut self, path: &str, ui: &mut dyn Ui) -> Result<(), String> {
        let before = self.root.clone();
        self.workspace_note = None;
        let result = self.change_directory(path, ui);
        self.sync_workspace();
        let note = self.workspace_note.take();
        if self.root != before {
            // Display only, as after a worktree call.
            let _ = ui.status(self.status());
        }
        let outcome = match &result {
            Ok(text) => Ok(text.clone()),
            Err(error) => Err(error),
        };
        self.record_move(&before, outcome)?;
        let text = result?;
        ui.local(&note.map_or_else(|| text.clone(), |note| format!("{text}\nNote: {note}")))
    }
}

fn message(result: &Value) -> String {
    let text = result.as_str().unwrap_or_default();
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| text.to_owned())
}

fn with_note(text: &str, note: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(mut result) if result["message"].is_string() => {
            result["message"] = json!(format!(
                "{}\nNote: {note}",
                result["message"].as_str().unwrap_or_default()
            ));
            result.to_string()
        }
        _ => format!("{text}\nNote: {note}"),
    }
}

mod editor;
#[cfg(test)]
mod tests;
