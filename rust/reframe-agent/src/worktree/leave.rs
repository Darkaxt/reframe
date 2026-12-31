//! Keeping or removing a worktree and closing uncertain transitions. Adapted
//! from OpenClaude src/tools/ExitWorktreeTool @ 2fb88b8.
use super::{
    counted, current_branch, describe_operation,
    directory::{self, Home},
    git::{self, RemovePlan},
    hooks, location, presence, receipt, retained, scoped, text, verify, visible_branch, Presence, Role, Session,
    Snapshot, Ui, NO_SESSION, RECOVER,
};
use serde_json::{json, Value};
use std::path::Path;
use uuid::Uuid;

/// Everything the user approved must still hold, not only the counts.
fn same_risk(a: &RemovePlan, b: &RemovePlan) -> bool {
    a.worktree_identity.same_object(&b.worktree_identity)
        && a.git_identity.same_object(&b.git_identity)
        && a.branch == b.branch
        && a.branch_tip == b.branch_tip
        && a.status_known == b.status_known
        && a.status_fingerprint == b.status_fingerprint
        && a.changed_paths == b.changed_paths
        && a.commits_ahead == b.commits_ahead
}

/// What removal would discard. None only when Git showed that nothing would be.
pub(super) fn risk(plan: &RemovePlan) -> Option<String> {
    let files = plan.changed_paths.len();
    let mut found = Vec::new();
    if files > plan.ignored_count {
        found.push(counted(
            files - plan.ignored_count,
            "uncommitted file",
            "uncommitted files",
        ));
    }
    if plan.ignored_count > 0 {
        found.push(counted(
            plan.ignored_count,
            "ignored file or folder",
            "ignored files or folders",
        ));
    }
    match plan.commits_ahead {
        None => found.push("an unknown number of commits".into()),
        Some(0) => {}
        Some(n) => found.push(counted(n, "commit", "commits")),
    }
    if found.is_empty() && plan.is_dirty_or_ahead {
        found.push("changes that could not be counted".into());
    }
    (!found.is_empty()).then(|| found.join(" and "))
}

impl Session {
    pub(super) fn exit_worktree(&mut self, remove: bool, discard: bool, ui: &mut dyn Ui) -> Result<Value, String> {
        let state = &self.history.worktree;
        let saved = state.saved().clone();
        // Not the current directory: it can move within the checkout.
        let entered = !saved.active.is_null() && state.lease().is_some();
        if entered && saved.operation.is_null() {
            return if remove {
                self.remove_worktree(saved.active, discard, ui)
            } else {
                self.keep_worktree(saved.active, "", ui)
            };
        }
        if saved.operation.is_null() && saved.active.is_null() && state.foreign().is_none() {
            return Err(NO_SESSION.into());
        }
        let reason = state
            .recovery()
            .or_else(|| describe_operation(&saved))
            .unwrap_or_default();
        if remove {
            return Err(format!(
                "Nothing was removed; ownership or state is uncertain. {reason}"
            ));
        }
        self.acknowledge_recovery(saved, &reason, ui)
    }

    /// Close an uncertain transition without touching the disk.
    fn acknowledge_recovery(&mut self, mut saved: Snapshot, reason: &str, ui: &mut dyn Ui) -> Result<Value, String> {
        let launch = self.history.launch_root().to_owned();
        let home = if saved.active.is_null() {
            // Nothing was entered, so the session is still where it was.
            Home {
                directory: directory::directory_value(&self.root, &launch).unwrap_or_default(),
                path: self.root.clone(),
                note: String::new(),
            }
        } else {
            self.home(&saved.active).unwrap_or(Home {
                path: launch,
                directory: Value::Null,
                note: String::new(),
            })
        };
        // An interrupted removal can have taken files, so it is not offered to other chats.
        let shared = if Role::of(&saved.active) == Ok(Role::Owner) && saved.operation.is_null() {
            self.share_kept(&mut saved.active)
        } else {
            String::new()
        };
        self.rebind_workspace(home.path.clone(), ui)?;
        let mut next = saved.clone();
        next.operation = Value::Null;
        next.active = Value::Null;
        next.directory = home.directory.clone();
        let gone = saved.operation["action"] == "remove" && presence(&saved.active) == Presence::Missing;
        if Role::of(&saved.active) == Ok(Role::Owner) && !gone {
            next.retain(saved.active.clone());
        }
        let reason = reason.replace(RECOVER, "");
        let message = format!(
            "Acknowledged. {} Nothing was deleted or repeated. The session is in {}.{}{shared}",
            reason.trim(),
            home.path.display(),
            home.note
        );
        next.receipt = receipt("keep", "acknowledged", &message, &saved.active);
        self.record_outcome(next, &message)?;
        self.history.worktree.set_recovery(None);
        self.release_worktree();
        let place = if saved.active.is_null() {
            &saved.operation["worktree_path"]
        } else {
            &saved.active["effective_root"]
        };
        Ok(json!({"action":"keep","originalCwd":home.path,"worktreePath":place,"message":message}))
    }

    /// The session has already moved when this is built.
    fn exit_result(&self, action: &str, record: &Value, message: &str) -> Value {
        let mut result = json!({"action":action,"originalCwd":self.root,
            "worktreePath":record["effective_root"],"message":message});
        if record["backend"] == "git" {
            result["worktreeBranch"] = if action == "remove" {
                &record["branch"]
            } else {
                visible_branch(record)
            }
            .clone();
        }
        result
    }

    fn keep_worktree(&mut self, mut record: Value, warning: &str, ui: &mut dyn Ui) -> Result<Value, String> {
        let home = self.home(&record)?;
        let note = self.share_kept(&mut record);
        let manual = scoped::manual(&record, &self.worktree_settings, &self.cancel)
            .map(|line| format!(" For Git in your own terminal there, use: {line}"))
            .unwrap_or_default();
        // Move first: a failed save then reopens in the still active worktree.
        self.rebind_workspace(home.path.clone(), ui)?;
        let message = format!(
            "{warning}Exited worktree. Your work is preserved at {}. The session is now back in {}.{}{note}{manual}",
            location(&record),
            home.path.display(),
            home.note
        );
        let mut next = self.history.worktree.saved().clone();
        next.active = Value::Null;
        next.directory = home.directory;
        if Role::of(&record) == Ok(Role::Owner) {
            next.retain(record.clone());
        }
        next.receipt = receipt("keep", "retained", &message, &record);
        self.record_outcome(next, &message)?;
        self.release_worktree();
        Ok(self.exit_result("keep", &record, &message))
    }

    /// Save the removal intent and leave the checkout, so nothing of this
    /// session still uses it. On failure the session stays where it was.
    fn leave_for_removal(&mut self, record: &Value, home: &Home, ui: &mut dyn Ui) -> Result<(), String> {
        let before = self.history.worktree.saved().clone();
        let mut next = before.clone();
        next.operation = json!({"id":Uuid::new_v4().to_string(),"action":"remove","backend":record["backend"],
            "worktree_path":record["worktree_path"],"branch":record["branch"]});
        self.save_worktree(next)?;
        if let Err(e) = self.rebind_workspace(home.path.clone(), ui) {
            let message = format!("Could not leave the worktree: {e}. Nothing was removed.");
            self.record_outcome(before, &message)?;
            return Err(message);
        }
        Ok(())
    }

    fn removal_failed(&mut self, record: Value, home: &Home, reason: &str) -> String {
        let message = format!(
            "Worktree was not removed: {reason}. What is left is preserved at {}. The session is now back in {}.{} Enter it by name \"{}\" to inspect it; do not repeat the removal blindly.",
            location(&record),
            home.path.display(),
            home.note,
            text(&record, "slug")
        );
        let mut next = self.history.worktree.saved().clone();
        next.operation = Value::Null;
        next.active = Value::Null;
        next.directory = home.directory.clone();
        next.receipt = receipt("remove", "retained", &message, &record);
        next.retain(record);
        self.release_worktree();
        self.record_outcome(next, &message).err().unwrap_or(message)
    }

    fn removal_done(&mut self, record: &Value, home: &Home, message: &str) -> Result<Value, String> {
        let mut next = self.history.worktree.saved().clone();
        next.operation = Value::Null;
        next.active = Value::Null;
        next.directory = home.directory.clone();
        next.forget(record);
        next.receipt = receipt("remove", "removed", message, record);
        self.release_worktree();
        retained::forget(record);
        self.record_outcome(next, message)?;
        Ok(self.exit_result("remove", record, message))
    }

    fn remove_worktree(&mut self, record: Value, discard: bool, ui: &mut dyn Ui) -> Result<Value, String> {
        if !self.owns_worktree(&record) {
            return Err(format!(
                "This conversation does not own the worktree {} and cannot remove it, also with discard_changes. Use action: \"keep\" to leave it.",
                location(&record)
            ));
        }
        // The whole checkout, not only the current directory in it.
        let jobs = self.jobs.running_in(Path::new(text(&record, "effective_root")));
        if !jobs.is_empty() {
            return Err(format!(
                "Refusing to remove the worktree: background commands still use it ({}). Nothing changed. Wait for them to finish, ask the user before stopping any, or use action: \"keep\".",
                jobs.join(", ")
            ));
        }
        let home = self.home(&record)?;
        if record["backend"] == "git" {
            self.remove_by_git(record, home, discard, ui)
        } else {
            self.remove_by_hook(record, home, discard, ui)
        }
    }

    fn remove_by_git(&mut self, record: Value, home: Home, discard: bool, ui: &mut dyn Ui) -> Result<Value, String> {
        let place = location(&record);
        let conversation = self.history.worktree.conversation().to_owned();
        let plan = git::prepare_remove(&record, &conversation, &self.cancel).map_err(|e| {
            format!("Refusing to remove {place}: {e}. Use action: \"keep\" to leave without deleting anything.")
        })?;
        if !plan.status_known {
            return Err(format!(
                "Could not verify worktree state at {place}: {}. Refusing to remove it, also with discard_changes. Use action: \"keep\" to preserve the worktree.",
                plan.status_error.as_deref().unwrap_or("unknown status")
            ));
        }
        let files = plan.changed_paths.len();
        let found = risk(&plan);
        let dirty = found.is_some();
        let risk = found.unwrap_or_default();
        if dirty && !discard {
            return Err(format!(
                "Worktree {place} has {risk}. Removing will discard this work permanently. Confirm with the user, then re-invoke with discard_changes: true, or use action: \"keep\" to preserve the worktree."
            ));
        }
        let view = json!({
            "action": "permanently delete this worktree and its branch",
            "worktreePath": record["effective_root"],
            "worktreeBranch": plan.branch,
            "branchTip": plan.branch_tip,
            "willDiscard": if dirty { risk.as_str() } else { "Nothing; no changes or new commits found" },
            "changedPaths": plan.changed_paths.iter().take(100).collect::<Vec<_>>(),
            "changedPathsTotal": files,
            "returnTo": home.path,
        });
        self.approve_worktree("ExitWorktree", &view, ui)?;
        self.same_home(&record, &home)?;
        let current = git::prepare_remove(&record, &conversation, &self.cancel)
            .map_err(|e| format!("Refusing to remove {place}: {e}. Nothing was removed."))?;
        if !same_risk(&plan, &current) {
            return Err("Worktree changed during approval. Nothing was removed; review it and ask again.".into());
        }
        self.active()?;
        self.leave_for_removal(&record, &home, ui)?;
        let outcome = git::execute_remove(&plan, dirty && discard, &self.cancel);
        // The disk decides, not the exit status: Git can fail after deleting.
        if presence(&record) != Presence::Missing {
            let reason = match outcome {
                Err(e) => e,
                Ok(done) => done.partial_failure.map_or_else(
                    || "the checkout still exists".into(),
                    |f| format!("{}. {}", f.message, f.recovery_hint),
                ),
            };
            return Err(self.removal_failed(record, &home, &reason));
        }
        let mut message = format!("Exited and removed worktree at {}.", text(&record, "effective_root"));
        if dirty {
            message.push_str(&format!(" Discarded {risk}."));
        }
        match &outcome {
            Ok(done) => {
                if done.branch_deleted {
                    message.push_str(&format!(" Deleted branch {}.", text(&record, "branch")));
                } else if let Some(branch) = &done.retained_branch {
                    message.push_str(&format!(" Branch {branch} was not deleted."));
                }
                if let Some(failure) = &done.partial_failure {
                    message.push_str(&format!(" {}. {}", failure.message, failure.recovery_hint));
                }
                for warning in &done.warnings {
                    message.push_str(&format!(" {warning}."));
                }
            }
            Err(e) => message.push_str(&format!(
                " A later step failed: {e}. Check whether branch {} still exists.",
                text(&record, "branch")
            )),
        }
        message.push_str(&format!(
            " The session is now back in {}.{}",
            home.path.display(),
            home.note
        ));
        let mut result = self.removal_done(&record, &home, &message)?;
        result["discardedFiles"] = json!(files);
        if let Some(commits) = plan.commits_ahead {
            result["discardedCommits"] = json!(commits);
        }
        Ok(result)
    }

    fn remove_by_hook(&mut self, record: Value, home: Home, discard: bool, ui: &mut dyn Ui) -> Result<Value, String> {
        let place = location(&record);
        let conversation = self.history.worktree.conversation().to_owned();
        verify(&record, &conversation, &self.cancel)
            .map_err(|e| format!("Refusing to remove {place}: {e}. Use action: \"keep\" to leave it."))?;
        if !hooks::may_remove(&record) {
            return Err(format!(
                "Refusing to remove {place}: {}. Use action: \"keep\" to leave it.",
                hooks::KEEP_ONLY
            ));
        }
        if !self.extensions.has_worktree_remove() {
            return self.keep_worktree(
                record,
                "Warning: no WorktreeRemove hook is configured, so nothing was removed. ",
                ui,
            );
        }
        if !discard {
            return Err(format!("Could not verify worktree state at {place}: it was made by a hook and has no baseline. Refusing to remove without explicit confirmation. Confirm with the user, then re-invoke with discard_changes: true, or use action: \"keep\" to preserve the worktree."));
        }
        let view = json!({
            "action": "run the configured WorktreeRemove hooks to permanently delete this worktree",
            "worktreePath": record["effective_root"],
            "willDiscard": "Unknown. Files and commits there cannot be counted.",
            "returnTo": home.path,
        });
        let run = self.prepare_remove_hook(text(&record, "effective_root"), &home.path)?;
        self.approve_worktree("ExitWorktree", &view, ui)?;
        self.approve_hook_requests("ExitWorktree", &run, ui)?;
        self.same_home(&record, &home)?;
        verify(&record, &conversation, &self.cancel)
            .map_err(|e| format!("Refusing to remove {place}: {e}. Nothing was removed."))?;
        self.active()?;
        self.leave_for_removal(&record, &home, ui)?;
        // Leaving can take a while. Check both ends once more before deleting.
        let outcome = self
            .same_home(&record, &home)
            .and_then(|_| verify(&record, &conversation, &self.cancel))
            .and_then(|_| self.run_worktree_hook(&run));
        if presence(&record) != Presence::Missing {
            let reason = outcome
                .err()
                .unwrap_or_else(|| "the WorktreeRemove hook finished, but the checkout still exists".into());
            return Err(self.removal_failed(record, &home, &reason));
        }
        let trouble = outcome
            .err()
            .map(|e| format!(" The checkout is gone, but its removal reported a failure: {e}."))
            .unwrap_or_default();
        let message = format!(
            "Exited and removed worktree at {place}. Discarded files and commits are unknown.{trouble} The session is now back in {}.{}",
            home.path.display(),
            home.note
        );
        self.removal_done(&record, &home, &message)
    }

    /// Let later chats find a kept checkout. Returns a note when they cannot.
    fn share_kept(&self, record: &mut Value) -> String {
        let saved = verify(record, self.history.worktree.conversation(), &self.cancel).and_then(|checkout| {
            let branch = if record["backend"] == "git" {
                current_branch(&checkout.canonical_path, &self.cancel)?
            } else {
                None
            };
            if record["backend"] == "git" {
                record["observed_branch"] = json!(branch);
            }
            retained::save(record, branch.as_deref())
        });
        saved
            .err()
            .map(|e| format!(" Other chats cannot open it by name: {e}."))
            .unwrap_or_default()
    }

    fn same_home(&self, record: &Value, approved: &Home) -> Result<(), String> {
        if self.home(record)? == *approved {
            Ok(())
        } else {
            Err("The directory to return to changed. Nothing was removed; ask again.".into())
        }
    }

    fn release_worktree(&self) {
        self.history.worktree.set_lease(None);
        self.history.worktree.set_manual(None);
    }
}
