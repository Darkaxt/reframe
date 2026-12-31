//! Creating, reusing and entering a worktree. Adapted from OpenClaude
//! src/tools/EnterWorktreeTool and src/utils/worktree.ts @ 2fb88b8.
use super::{
    current_branch, describe_operation, directory, file_identity, generated_name,
    git::{self, GitWorktreeConfig},
    git_line, hooks, location, plain, receipt, retained, scoped, text, verify, visible_branch, FileIdentity, Lease,
    Role, Session, Ui, MAX_RETAINED, RECOVER,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};
use uuid::Uuid;

impl Session {
    pub(super) fn enter_worktree(&mut self, name: Option<&str>, ui: &mut dyn Ui) -> Result<Value, String> {
        let saved = self.history.worktree.saved().clone();
        if !saved.operation.is_null() || !saved.active.is_null() && self.history.worktree.recovery().is_some() {
            let reason = self.history.worktree.recovery().or_else(|| describe_operation(&saved));
            return Err(format!(
                "An earlier worktree change needs attention first. {}",
                reason.unwrap_or_else(|| RECOVER.into())
            ));
        }
        if !saved.active.is_null() {
            return Err("Already in a worktree session".into());
        }
        // Prove that ownership can be recorded before anything is created.
        self.history.worktree.encode(&saved)?;
        let slug = git::validate_slug(name.map_or_else(generated_name, str::to_owned).as_str())?;
        let original = file_identity(&self.root)?;
        if let Some(record) = saved.retained.iter().find(|r| r["slug"] == slug.raw.as_str()).cloned() {
            return self.reenter_worktree(record, None, &original, ui);
        }
        // Another chat may have kept it. Only an explicit name can match.
        if name.is_some() {
            if let Some(kept) = retained::find(&self.repository_identity(&original), &slug.raw)? {
                let generation = kept["generation"].clone();
                let mut record = kept;
                record["conversation_id"] = json!(self.history.worktree.conversation());
                record["role"] = json!("consumer");
                return self.reenter_worktree(record, Some(generation), &original, ui);
            }
        }
        if saved.retained.len() >= MAX_RETAINED {
            return Err(format!(
                "This conversation already keeps {MAX_RETAINED} worktrees. Re-enter one by name and remove it first."
            ));
        }
        // OpenClaude prefers configured hooks even inside a Git repository.
        if self.extensions.has_worktree_create() {
            self.create_by_hook(slug, &original, ui)
        } else {
            self.create_by_git(slug, &original, ui)
        }
    }

    pub(super) fn approve_worktree(&mut self, tool: &str, view: &Value, ui: &mut dyn Ui) -> Result<(), String> {
        self.active()?;
        if !ui.approve(tool, view) {
            return Err("User rejected the worktree change; nothing changed".into());
        }
        self.active()
    }

    fn same_origin(&self, before: &FileIdentity) -> Result<(), String> {
        if file_identity(&self.root)?.same_object(before) {
            Ok(())
        } else {
            Err("Original directory was replaced during approval; nothing changed".into())
        }
    }

    /// The canonical repository root, or the original directory outside Git.
    fn repository_identity(&self, original: &FileIdentity) -> FileIdentity {
        git::resolve_main_repo(&self.root, &self.cancel).map_or_else(|_| original.clone(), |repo| repo.main_identity)
    }

    /// Where this visit started. Kept apart from the checkout's own baseline.
    fn stamp_original(&self, record: &mut Value, original: &FileIdentity) {
        let root = self.root.as_path();
        let launch = self.history.launch_root();
        record["original_cwd"] = json!(root);
        record["original_identity"] = original.to_value();
        record["launch_identity"] = file_identity(launch).map_or(Value::Null, |id| id.to_value());
        // Display only, so outside Git or with an unborn HEAD they stay empty.
        record["original_branch"] = json!(current_branch(root, &self.cancel).ok().flatten());
        record["original_head"] = json!(
            git_line(root, &["rev-parse", "--verify", "--quiet", "HEAD"], &self.cancel)
                .ok()
                .flatten()
        );
    }

    /// `kept` is the generation of another chat's Keep; without it the record
    /// is this conversation's own.
    fn reenter_worktree(
        &mut self,
        mut record: Value,
        kept: Option<Value>,
        original: &FileIdentity,
        ui: &mut dyn Ui,
    ) -> Result<Value, String> {
        let conversation = self.history.worktree.conversation().to_owned();
        if kept.is_none() {
            directory::verify_launch(&record, self.history.launch_root())
                .map_err(|e| format!("Original workspace: {e}; nothing changed"))?;
        }
        self.stamp_original(&mut record, original);
        let role = Role::of(&record)?;
        let refuse = |e: String| {
            format!(
                "Cannot return to the kept worktree {}: {e}. It was left untouched; choose another name for a new one.",
                location(&record)
            )
        };
        let check = |session: &Self| -> Result<(FileIdentity, Option<String>), String> {
            let identity = verify(&record, &conversation, &session.cancel)?;
            let branch = if record["backend"] == "git" {
                current_branch(&identity.canonical_path, &session.cancel)?
            } else {
                None
            };
            if kept.is_some() && branch.as_deref() != record["branch"].as_str() {
                return Err("its branch changed after it was kept".into());
            }
            Ok((identity, branch))
        };
        let check_receipt = |session: &Self| -> Result<(), String> {
            if let Some(generation) = &kept {
                let now = retained::find(&session.repository_identity(original), text(&record, "slug"))?;
                if now.is_none_or(|now| now["generation"] != *generation) {
                    return Err("The kept worktree receipt changed; nothing changed".into());
                }
            }
            Ok(())
        };
        // Reserve it before showing it, and hold that until the switch.
        let first = verify(&record, &conversation, &self.cancel).map_err(&refuse)?;
        let _lease = Lease::acquire(&first, &conversation, role).map_err(&refuse)?;
        check_receipt(self)?;
        let (before, branch) = check(self).map_err(&refuse)?;
        if !before.same_object(&first) {
            return Err("The checkout changed before approval; nothing changed".into());
        }
        let view = json!({
            "action": if kept.is_some() {
                "work in a worktree kept by another conversation; this one cannot remove it"
            } else {
                "return to a kept worktree"
            },
            "backend": record["backend"],
            "name": record["slug"],
            "worktreePath": record["effective_root"],
            "worktreeBranch": branch,
            "originalCwd": self.root,
            "setup": "None. No fetch, hook or file copy runs.",
        });
        self.approve_worktree("EnterWorktree", &view, ui)?;
        self.same_origin(original)?;
        check_receipt(self)?;
        let (identity, after) = check(self).map_err(&refuse)?;
        if !identity.same_object(&first) || after != branch {
            return Err("The kept worktree's checkout or branch changed during approval; nothing changed".into());
        }
        if record["backend"] == "git" {
            // `branch` in the durable owner record is the ref it made, not live HEAD.
            record["observed_branch"] = json!(branch);
        }
        self.switch_into(record, &identity, "Returned to", &[], ui)
    }

    fn base_record(&self, slug: &git::ValidatedSlug, checkout: &FileIdentity, original: &FileIdentity) -> Value {
        let mut record = json!({
            "conversation_id": self.history.worktree.conversation(),
            "role": "owner",
            "slug": slug.raw,
            "worktree_path": checkout.canonical_path,
            "worktree_identity": checkout.to_value(),
            "effective_root": plain(&checkout.canonical_path),
        });
        self.stamp_original(&mut record, original);
        record
    }

    fn create_by_git(
        &mut self,
        slug: git::ValidatedSlug,
        original: &FileIdentity,
        ui: &mut dyn Ui,
    ) -> Result<Value, String> {
        let mut config = GitWorktreeConfig::from_settings_value(&self.worktree_settings);
        // Only planned here; it runs after the approval below names it.
        config.allow_network_fetch = true;
        let plan = git::prepare_create(&self.root, &slug.raw, None, &config, &self.cancel).map_err(|e| {
            format!("Cannot create a worktree: {e}. Outside Git, configure WorktreeCreate and WorktreeRemove hooks.")
        })?;
        let view = json!({
            "action": "create a Git worktree and work in it",
            "name": slug.raw,
            "worktreePath": plan.destination,
            "worktreeBranch": plan.branch,
            "base": plan.base_ref,
            "baseCommit": plan.base_commit,
            "network": if plan.network_fetch_required {
                "Fetches the base from origin without prompting; uses local HEAD if that fails"
            } else {
                "None"
            },
            "basedOnLocalHead": plan.local_fallback_used,
            "repository": plan.repo.main_root,
            "originalCwd": self.root,
            "setup": plan.setup_effects,
            "sparsePaths": config.sparse_paths,
        });
        self.approve_worktree("EnterWorktree", &view, ui)?;
        self.same_origin(original)?;
        let repo = git::resolve_main_repo(&self.root, &self.cancel)?;
        if !repo.main_identity.same_object(&plan.repo.main_identity)
            || !repo.common_git_identity.same_object(&plan.repo.common_git_identity)
        {
            return Err("Repository was replaced during approval; nothing changed".into());
        }
        let mut next = self.history.worktree.saved().clone();
        next.operation = json!({"id":Uuid::new_v4().to_string(),"action":"enter","backend":"git","slug":slug.raw,
            "worktree_path":plan.destination,"branch":plan.branch,"base_ref":plan.base_ref,"base_commit":plan.base_commit,
            "main_root":repo.main_root,"main_identity":repo.main_identity.to_value()});
        self.save_worktree(next.clone())?;
        let made = match git::execute_create(&plan, &config, &self.cancel) {
            Ok(made) => made,
            Err(e) => {
                let state = describe_operation(&next).unwrap_or_default();
                let message = format!("Worktree creation failed: {e}. {state} The session did not move.");
                next.operation = Value::Null;
                next.receipt = receipt("enter", "failed", &message, &Value::Null);
                self.record_outcome(next, &message)?;
                return Err(message);
            }
        };
        let mut record = self.base_record(&slug, &made.worktree_identity, original);
        for (key, value) in [
            ("backend", json!("git")),
            ("main_root", json!(plan.repo.main_root)),
            ("main_identity", plan.repo.main_identity.to_value()),
            ("common_git_dir", json!(plan.repo.common_git_dir)),
            ("common_git_identity", plan.repo.common_git_identity.to_value()),
            ("git_dir", json!(made.git_dir)),
            ("git_identity", made.git_identity.to_value()),
            ("branch", json!(made.branch)),
            ("original_head_commit", json!(made.head_commit)),
            ("base_ref", json!(made.base_ref)),
            ("scoped_git", made.scoped_git.to_value()),
        ] {
            record[key] = value;
        }
        if let Some(failure) = made.partial_failure {
            let reason = format!("{}: {}. {}", failure.stage, failure.message, failure.recovery_hint);
            return Err(self.keep_unentered(record, &reason));
        }
        let mut notes = made.setup.warnings;
        if made.local_fallback_used {
            notes.insert(0, "Based on local HEAD, not on the default branch at origin.".into());
        }
        let identity = made.worktree_identity;
        self.switch_into(record, &identity, "Created worktree at", &notes, ui)
    }

    fn create_by_hook(
        &mut self,
        slug: git::ValidatedSlug,
        original: &FileIdentity,
        ui: &mut dyn Ui,
    ) -> Result<Value, String> {
        // Not a Git fallback: only locates the root the hook is told about.
        let main = self.repository_identity(original);
        let view = json!({
            "action": "run the configured WorktreeCreate hooks and work in the directory they report",
            "name": slug.raw,
            "hookCwd": plain(&main.canonical_path),
            "originalCwd": self.root,
            "risk": "The hook decides the location and effects. Changes made there cannot be counted later.",
        });
        let run = self.prepare_create_hook(&slug.raw, &main.canonical_path)?;
        self.approve_worktree("EnterWorktree", &view, ui)?;
        self.approve_hook_requests("EnterWorktree", &run, ui)?;
        self.same_origin(original)?;
        if !self.repository_identity(original).same_object(&main) {
            return Err("Repository was replaced during approval; nothing changed".into());
        }
        self.active()?;
        let mut next = self.history.worktree.saved().clone();
        next.operation = json!({"id":Uuid::new_v4().to_string(),"action":"enter","backend":"hook","slug":slug.raw,"worktree_path":null});
        self.save_worktree(next.clone())?;
        let started = SystemTime::now();
        let launch = self.history.launch_root().to_owned();
        let reported = self.run_worktree_hook(&run).and_then(|raw| {
            let reported = hooks::check_reported(&raw, &[&launch, &self.root, &main.canonical_path], started)?;
            // One directory under two names would leave its owner ambiguous.
            let known = next.retained.iter().any(|r| {
                FileIdentity::from_value(&r["worktree_identity"]).is_ok_and(|id| id.same_object(&reported.identity))
            });
            if known {
                return Err(
                    "WorktreeCreate hook reported a worktree this session already keeps under another name".into(),
                );
            }
            Ok(reported)
        });
        let reported = match reported {
            Ok(reported) => reported,
            Err(e) => {
                let message = format!("{e}. The session did not move and Git was not used instead. Anything the hook created is preserved and not owned by this session.");
                next.operation = Value::Null;
                next.receipt = receipt("enter", "failed", &message, &Value::Null);
                self.record_outcome(next, &message)?;
                return Err(message);
            }
        };
        let mut record = self.base_record(&slug, &reported.identity, original);
        record["backend"] = json!("hook");
        record["hook_created_during_run"] = json!(reported.created_during_hook);
        record["main_root"] = json!(main.canonical_path);
        record["main_identity"] = main.to_value();
        let notes: Vec<String> = (!reported.created_during_hook)
            .then(|| format!("{}; this session will not remove it.", hooks::KEEP_ONLY))
            .into_iter()
            .collect();
        let verb = if reported.created_during_hook {
            "Created worktree at"
        } else {
            "Entered worktree at"
        };
        self.switch_into(record, &reported.identity, verb, &notes, ui)
    }

    /// Record a checkout that exists but was not entered. Returns the error text.
    fn keep_unentered(&mut self, record: Value, reason: &str) -> String {
        let message = format!(
            "Did not enter the worktree: {reason}. It is preserved at {}. The session stays in {}. Enter it by name \"{}\" after checking it.",
            location(&record),
            self.root.display(),
            text(&record, "slug")
        );
        let shown = record.clone();
        let mut next = self.history.worktree.saved().clone();
        next.operation = Value::Null;
        next.active = Value::Null;
        next.directory = directory::origin(&record, self.history.launch_root());
        if Role::of(&record) == Ok(Role::Owner) {
            next.retain(record);
        }
        next.receipt = receipt("enter", "retained", &message, &shown);
        self.history.worktree.set_lease(None);
        self.record_outcome(next, &message).err().unwrap_or(message)
    }

    fn switch_into(
        &mut self,
        record: Value,
        identity: &FileIdentity,
        verb: &str,
        notes: &[String],
        ui: &mut dyn Ui,
    ) -> Result<Value, String> {
        let lease = match self
            .active()
            .and_then(|_| Lease::acquire(identity, self.history.worktree.conversation(), Role::of(&record)?))
        {
            Ok(lease) => lease,
            Err(e) => return Err(self.keep_unentered(record, &e)),
        };
        let mut message = format!(
            "{verb} {}. The session is now working in the worktree. Use ExitWorktree to leave it.",
            location(&record)
        );
        for note in notes {
            message.push_str("\nNote: ");
            message.push_str(note);
        }
        let mut next = self.history.worktree.saved().clone();
        next.operation = Value::Null;
        next.forget(&record);
        next.active = record.clone();
        next.directory = Value::Null;
        next.receipt = receipt("enter", "entered", &message, &record);
        self.record_outcome(next, &message)?;
        self.history.worktree.set_lease(Some(lease));
        self.history.worktree.set_recovery(None);
        self.history.worktree.set_notice(None);
        self.history
            .worktree
            .set_manual(scoped::manual(&record, &self.worktree_settings, &self.cancel));
        let root = PathBuf::from(text(&record, "effective_root"));
        if let Err(e) = self.rebind_workspace(root, ui) {
            return Err(self.keep_unentered(record, &format!("switching failed: {e}")));
        }
        let mut result = json!({"worktreePath":record["effective_root"],"message":message});
        if record["backend"] == "git" {
            result["worktreeBranch"] = visible_branch(&record).clone();
        }
        Ok(result)
    }
}
