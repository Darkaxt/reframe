//! WorktreeCreate and WorktreeRemove payloads and checks on the reported path.
//! Adapted from OpenClaude src/utils/hooks.ts @ 2fb88b8. The working directory
//! always comes from verified session state, never from tool input.
use super::{
    git::{file_identity, FileIdentity},
    plain,
};
use crate::{Session, Ui};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{Duration, SystemTime},
};

pub(super) struct Reported {
    pub identity: FileIdentity,
    /// The directory is older than the hook run, so this session did not make it.
    pub preexisting: bool,
}

/// One hook run, fixed before consent so that nothing can change after it.
pub(super) struct HookRun {
    event: &'static str,
    payload: Value,
    destinations: Vec<String>,
}

impl Session {
    pub(super) fn prepare_create_hook(&self, name: &str, creation_root: &Path) -> Result<HookRun, String> {
        self.prepare_worktree_hook("WorktreeCreate", json!({"name":name}), creation_root)
    }
    /// `original` is the directory the session returns to before the hook runs.
    pub(super) fn prepare_remove_hook(&self, worktree: &str, original: &Path) -> Result<HookRun, String> {
        self.prepare_worktree_hook("WorktreeRemove", json!({"worktree_path":worktree}), original)
    }
    fn prepare_worktree_hook(&self, event: &'static str, fields: Value, cwd: &Path) -> Result<HookRun, String> {
        let mut payload = self.hook_payload(fields);
        payload["cwd"] = json!(plain(cwd));
        payload["hook_event_name"] = json!(event);
        let mut destinations: Vec<String> = Vec::new();
        for url in self.extensions.worktree_http_destinations(event)? {
            if !destinations.contains(&url) {
                destinations.push(url);
            }
        }
        Ok(HookRun {
            event,
            payload,
            destinations,
        })
    }
    /// Ask before anything is recorded or changed. Local commands were approved
    /// with the configuration; data leaving the machine needs its own consent.
    pub(super) fn approve_hook_requests(&mut self, tool: &str, run: &HookRun, ui: &mut dyn Ui) -> Result<(), String> {
        for url in &run.destinations {
            let view = json!({
                "action": format!("send this request to the configured {} HTTP hook", run.event),
                "url": url,
                "payload": run.payload,
            });
            self.approve_worktree(tool, &view, ui)?;
        }
        Ok(())
    }
    pub(super) fn run_worktree_hook(&self, run: &HookRun) -> Result<String, String> {
        self.extensions
            .worktree_hook_approved(run.event, &run.payload, &self.cancel, |url, payload| {
                if run.destinations.iter().any(|d| d == url) && *payload == run.payload {
                    Ok(())
                } else {
                    Err("HTTP worktree hook request differs from the approved one; not sent".into())
                }
            })
    }
}

/// `outside` are directories the checkout must neither be nor contain.
pub(super) fn check_reported(raw: &str, outside: &[&Path], started: SystemTime) -> Result<Reported, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("WorktreeCreate hook reported no path".into());
    }
    if text.chars().any(|c| c.is_control() || crate::unsafe_plan_char(c)) {
        return Err("WorktreeCreate hook must print exactly one path and nothing else".into());
    }
    let path = Path::new(text);
    if !path.is_absolute() {
        return Err(format!("WorktreeCreate hook reported a relative path: {text}"));
    }
    let metadata = path
        .symlink_metadata()
        .map_err(|e| format!("WorktreeCreate hook reported {text}, which cannot be read: {e}"))?;
    let identity = file_identity(path)?;
    if identity.is_reparse_point {
        return Err(format!("WorktreeCreate hook reported a redirected path: {text}"));
    }
    if !metadata.is_dir() {
        return Err(format!(
            "WorktreeCreate hook reported something other than a directory: {text}"
        ));
    }
    for root in outside {
        let root = file_identity(root)?;
        if identity.same_object(&root) || root.canonical_path.starts_with(&identity.canonical_path) {
            return Err(format!(
                "WorktreeCreate hook reported the original workspace or a folder containing it: {text}"
            ));
        }
    }
    // Unknown age is not proof of creation. Allow for coarse file times.
    let preexisting = metadata
        .created()
        .map_or(true, |created| created + Duration::from_secs(2) < started);
    Ok(Reported { identity, preexisting })
}
