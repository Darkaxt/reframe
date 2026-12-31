//! What closing the client would leave behind, after OpenClaude
//! src/components/WorktreeExitDialog.tsx @ 2fb88b8. Information only: leaving
//! or removing goes through ExitWorktree, which inspects and asks again.
use super::{git, hooks, leave::risk, state::Role, verify, Session};
use serde_json::{json, Value};
use std::{path::Path, sync::atomic::AtomicBool};

impl Session {
    /// Call on an explicit foreground close only: it starts several Git
    /// processes. Runs no hook, saves nothing and grants nothing. `state` is
    /// "none", "clean", "changed" or "unknown"; counts are null when unknown.
    pub fn worktree_exit_summary(&self) -> Value {
        let status = self.worktree_status();
        let mut summary = json!({
            "active": status["state"] == "active",
            "state": "none",
            "canRemove": false,
            "discardRequired": false,
            "name": status["name"],
            "path": status["path"],
            "branch": status["branch"],
            "branchState": status["branchState"],
            "backend": status["backend"],
            "returnTo": status["originalCwd"],
            "files": null,
            "ignored": null,
            "commits": null,
            "backgroundCommands": 0,
            "reason": status["recovery"],
        });
        if status["state"] == "none" {
            return summary;
        }
        summary["state"] = json!("unknown");
        summary["discardRequired"] = json!(true);
        if status["state"] == "active" {
            self.inspect_for_exit(&mut summary);
        }
        summary
    }

    fn inspect_for_exit(&self, summary: &mut Value) {
        // Closing often follows a cancelled turn. Each Git call has its own time limit.
        let cancel = AtomicBool::new(false);
        let state = &self.history.worktree;
        let record = &state.saved().active;
        let mut blocked: Vec<String> = Vec::new();
        if Role::of(record) != Ok(Role::Owner) {
            blocked.push("Another conversation made this worktree, so this one can only keep it".into());
        } else if !self.owns_worktree(record) {
            blocked.push("This session does not hold the worktree".into());
        }
        let unfinished = !state.saved().operation.is_null();
        if unfinished {
            blocked.push("An earlier worktree change has no recorded outcome".into());
        }
        if let Err(e) = self.home(record) {
            blocked.push(e);
        }
        let jobs = self.jobs.running_in(Path::new(super::text(record, "effective_root")));
        summary["backgroundCommands"] = json!(jobs.len());
        if !jobs.is_empty() {
            blocked.push("Background commands still use the worktree".into());
        }
        if unfinished {
            // Any count could describe a checkout that is half gone.
        } else if record["backend"] == "git" {
            match git::prepare_remove(record, state.conversation(), &cancel) {
                Err(e) => blocked.push(e),
                Ok(plan) if !plan.status_known => {
                    blocked.push(plan.status_error.unwrap_or_else(|| "Git status is unknown".into()));
                }
                Ok(plan) => {
                    let dirty = risk(&plan).is_some();
                    summary["files"] = json!(plan.changed_paths.len().saturating_sub(plan.ignored_count));
                    summary["ignored"] = json!(plan.ignored_count);
                    summary["commits"] = json!(plan.commits_ahead);
                    summary["discardRequired"] = json!(dirty);
                    summary["state"] = json!(match plan.commits_ahead {
                        None => "unknown",
                        Some(_) if dirty => "changed",
                        Some(_) => "clean",
                    });
                    if plan.commits_ahead.is_none() {
                        summary["reason"] = json!("New commits could not be counted");
                    }
                }
            }
        } else {
            summary["reason"] = json!("Made by a hook, so files and commits cannot be counted");
            if let Err(e) = verify(record, state.conversation(), &cancel) {
                blocked.push(e);
            }
            if !hooks::may_remove(record) {
                blocked.push(hooks::KEEP_ONLY.into());
            } else {
                match self.remove_hook_known() {
                    Some(true) => {}
                    Some(false) => blocked.push("No WorktreeRemove hook is configured".into()),
                    None => blocked.push("The hooks are not loaded since this conversation was reopened, so removal cannot be offered here. To remove the worktree, send /worktree remove --discard; it loads the settings and asks first".into()),
                }
            }
        }
        if blocked.is_empty() {
            summary["canRemove"] = json!(true);
        } else {
            summary["reason"] = json!(blocked.join(". "));
        }
    }
}
