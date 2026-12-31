//! The exact working directory, kept apart from the checkout and the launch
//! directory. Adapted from OpenClaude src/commands/cd/cd.ts @ 2fb88b8, but it
//! stays inside the current workspace and loads no settings. A project changed
//! by a worktree made at startup belongs to #420 and is not modelled here.
use super::{
    file_identity, plain, presence, receipt, text, FileIdentity, History, Presence, Session, Snapshot, State, Ui,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Where a worktree session goes when it ends.
#[derive(Clone, PartialEq)]
pub(super) struct Home {
    pub path: PathBuf,
    /// For `Snapshot::directory`.
    pub directory: Value,
    pub note: String,
}

/// Null means the base itself: the checkout, or the launch directory without one.
pub(super) fn directory_value(path: &Path, base: &Path) -> Result<Value, String> {
    if path == base {
        return Ok(Value::Null);
    }
    Ok(json!({"path":path,"identity":file_identity(path)?.to_value()}))
}

/// The directory the visit in `record` started from, without looking at it.
pub(super) fn origin(record: &Value, launch: &Path) -> Value {
    if record["original_cwd"] == json!(launch) {
        Value::Null
    } else {
        json!({"path":record["original_cwd"],"identity":record["original_identity"]})
    }
}

/// The saved directory, if it is still that very object and still inside `base`.
fn verified(path: &Value, identity: &Value, base: &Path) -> Result<PathBuf, String> {
    let path = PathBuf::from(path.as_str().ok_or("it was not recorded")?);
    let saved = FileIdentity::from_value(identity)?;
    let now = file_identity(&path).map_err(|e| format!("{} is unavailable: {e}", path.display()))?;
    if !path.is_dir() || !now.same_object(&saved) {
        return Err(format!("{} was replaced", path.display()));
    }
    if !now.canonical_path.starts_with(file_identity(base)?.canonical_path) {
        return Err(format!("{} is now outside the workspace", path.display()));
    }
    Ok(path)
}

/// The launch directory must still be the one this record was written in.
pub(super) fn verify_launch(record: &Value, launch: &Path) -> Result<(), String> {
    verified(&json!(launch), &record["launch_identity"], launch).map(|_| ())
}

/// Working directory for a reopened session. A lost one is reported, not fatal.
pub(super) fn resume(state: &State, base: PathBuf) -> PathBuf {
    let saved = &state.saved().directory;
    if saved.is_null() {
        return base;
    }
    verified(&saved["path"], &saved["identity"], &base).unwrap_or_else(|e| {
        state.set_notice(Some(format!(
            "The last working directory cannot be used: {e}. The session works in {}.",
            base.display()
        )));
        base
    })
}

/// `target` spelled below `base`. Links are resolved first, so none can lead out.
fn inside(target: &Path, base: &Path, saved: &Snapshot) -> Result<PathBuf, String> {
    let real = target
        .canonicalize()
        .map_err(|e| format!("Directory not found: {}: {e}", plain(target).display()))?;
    if !real.is_dir() {
        return Err(format!("Not a directory: {}", plain(&real).display()));
    }
    let root = base.canonicalize().map_err(|e| e.to_string())?;
    let below = real.strip_prefix(&root).map_err(|_| {
        format!(
            "{} is outside {}. Only directories inside it can be used here.",
            plain(&real).display(),
            base.display()
        )
    })?;
    let mut parts = below.components().map(|c| c.as_os_str());
    let managed = parts.next().is_some_and(|p| p.eq_ignore_ascii_case(".openclaude"))
        && parts.next().is_some_and(|p| p.eq_ignore_ascii_case("worktrees"));
    if managed
        || saved
            .retained
            .iter()
            .any(|r| real.starts_with(text(r, "worktree_path")))
    {
        return Err("That is a worktree location. Use /worktree enter to work in a worktree.".into());
    }
    if below.as_os_str().is_empty() {
        Ok(base.to_owned())
    } else {
        Ok(base.join(below))
    }
}

/// Refuse a checkout or launch directory that is no longer there before moving in it.
fn base_of(history: &History) -> Result<PathBuf, String> {
    let active = &history.worktree.saved().active;
    if active.is_null() {
        return Ok(history.launch_root().to_owned());
    }
    if presence(active) != Presence::Same {
        return Err("Worktree directory is missing or was replaced; nothing changed".into());
    }
    Ok(PathBuf::from(text(active, "effective_root")))
}

impl Session {
    /// The user's own `/cd <path>`, never a model tool. An empty path reports.
    pub(crate) fn change_directory(&mut self, path: &str, ui: &mut dyn Ui) -> Result<String, String> {
        self.active()?;
        let path = path.trim().trim_matches('"');
        if path.is_empty() {
            return Ok(format!("Current working directory: {}", self.root.display()));
        }
        if !ui.interactive() || !ui.interviews_allowed() {
            return Err("Changing the directory requires an interactive main session".into());
        }
        let state = &self.history.worktree;
        if state.unreadable() {
            return Err("Worktree state was written by another version; nothing changed".into());
        }
        let before = state.saved().clone();
        if state.recovery().is_some() || !before.operation.is_null() {
            return Err("An earlier worktree change needs attention first. Use /worktree to see it.".into());
        }
        let base = base_of(&self.history)?;
        let target = inside(&self.root.join(path), &base, &before)?;
        let message = format!("Changed working directory to {}", target.display());
        if target == self.root {
            return Ok(message);
        }
        let mut next = before.clone();
        next.directory = directory_value(&target, &base)?;
        next.receipt = receipt("cd", "moved", &message, &Value::Null);
        self.save_worktree(next)?;
        if let Err(e) = self.rebind_workspace(target, ui) {
            let failed = format!(
                "Could not change the directory: {e}. The session stays in {}.",
                self.root.display()
            );
            self.record_outcome(before, &failed)?;
            return Err(failed);
        }
        self.history.worktree.set_notice(None);
        Ok(message)
    }

    /// Verified directory to return to. A lost subdirectory must not trap the
    /// session, so the launch directory replaces it when that one is unchanged.
    pub(super) fn home(&self, record: &Value) -> Result<Home, String> {
        let launch = self.history.launch_root();
        let lost = match verified(&record["original_cwd"], &record["original_identity"], launch) {
            Ok(path) => {
                return Ok(Home {
                    path,
                    directory: origin(record, launch),
                    note: String::new(),
                })
            }
            Err(e) => e,
        };
        verify_launch(record, launch)
            .map_err(|_| format!("Original directory: {lost}; staying in the worktree, nothing removed"))?;
        Ok(Home {
            path: launch.to_owned(),
            directory: Value::Null,
            note: format!(" The directory this visit started from cannot be used: {lost}."),
        })
    }
}
