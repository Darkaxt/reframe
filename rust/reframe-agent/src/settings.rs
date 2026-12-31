//! Local settings subset of OpenClaude 2fb88b8 src/utils/{envUtils,settings/settings}.ts.
//! Keep executable settings separate from model context and from Claude Code credentials.
use crate::{bounded, permissions::Policy};
use serde_json::{json, Value};
use std::{
    env,
    path::{Path, PathBuf},
};

pub fn home() -> Result<PathBuf, String> {
    match env::var_os("OPENCLAUDE_CONFIG_DIR").filter(|p| !p.is_empty()) {
        Some(p) if Path::new(&p).is_absolute() => Ok(p.into()),
        Some(_) => Err("OPENCLAUDE_CONFIG_DIR must be absolute".into()),
        None => Ok(PathBuf::from(env::var_os("USERPROFILE").ok_or("Missing USERPROFILE")?).join(".openclaude")),
    }
}

pub struct Snapshot {
    pub sources: Vec<PathBuf>,
    pub config: Value,
}

impl Snapshot {
    pub fn load(root: &Path, home: &Path, explicit: Option<&Path>) -> Result<Self, String> {
        let mut snapshot = Self {
            sources: vec![],
            config: json!({}),
        };
        let project = root.join(".openclaude");
        for path in [
            home.join("settings.json"),
            project.join("settings.json"),
            project.join("settings.local.json"),
        ] {
            match path.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()),
                Ok(_) => snapshot.add(&path, false)?,
            }
            // A checkout must not point the memory lookup at another directory.
            if path.parent() == Some(home) {
                snapshot.memory_directory(&path)?;
            }
        }
        if let Some(path) = explicit {
            snapshot.add(path, true)?;
            snapshot.memory_directory(path)?;
        }
        Policy::parse(&snapshot.config)?;
        Ok(snapshot)
    }

    fn memory_directory(&mut self, path: &Path) -> Result<(), String> {
        let layer: Value = serde_json::from_str(bounded(path)?.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("Invalid settings JSON in {} at line {}", path.display(), e.line()))?;
        if let Some(value) = layer.get("autoMemoryDirectory") {
            self.config["autoMemoryDirectory"] = json!(value.as_str().ok_or("Expected string autoMemoryDirectory")?);
        }
        Ok(())
    }

    fn add(&mut self, path: &Path, explicit: bool) -> Result<(), String> {
        let path = path.canonicalize().map_err(|e| e.to_string())?;
        if self.sources.contains(&path) && !explicit {
            return Ok(());
        }
        let raw = bounded(&path)?;
        let mut layer: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("Invalid settings JSON in {} at line {}", path.display(), e.line()))?;
        Policy::parse(&layer)?;
        if layer.get("disableAllHooks").is_some_and(|v| v != false) {
            return Err("Hook execution disabled in settings; cannot enable enforcement hooks".into());
        }
        if explicit {
            // Only project-independent, explicitly enabled settings may override routes.
            // Never install them into the process environment or render them in approval.
            self.config["searchSettings"] = crate::search::trusted_options(&layer["env"]);
            for k in [
                "pluginDirs",
                "worktreeHookPlugins",
                "allowManagedHooksOnly",
                "bare",
                "managedPlugins",
                "enabledPlugins",
                "strictKnownMarketplaces",
                "blockedMarketplaces",
                "officialGitFallback",
            ] {
                if let Some(value) = layer.get(k) {
                    self.config["pluginStartup"][k] = value.clone();
                }
            }
        }
        // OpenClaude reads this from managed policy only; a project cannot set it.
        if explicit && layer.get("allowManagedHooksOnly").is_some() {
            self.config["allowManagedHooksOnly"] = json!(layer["allowManagedHooksOnly"]
                .as_bool()
                .ok_or("Expected boolean allowManagedHooksOnly")?);
        }
        if explicit && layer.get("skipWebFetchPreflight").is_some() {
            self.config["skipWebFetchPreflight"] = json!(layer["skipWebFetchPreflight"]
                .as_bool()
                .ok_or("Expected boolean skipWebFetchPreflight")?);
        }
        if let Some(value) = layer.get("showClearContextOnPlanAccept") {
            self.config["showClearContextOnPlanAccept"] =
                json!(value.as_bool().ok_or("Expected boolean showClearContextOnPlanAccept")?);
        }
        // One opt-out in any source wins, as in OpenClaude memdir/paths.ts.
        for value in [layer.get("autoMemoryEnabled"), layer["memory"].get("autoWrite")] {
            if value.is_some_and(|v| v == false) {
                self.config["autoMemoryEnabled"] = json!(false);
            }
        }
        if let Some(value) = layer.get("plansDirectory") {
            self.config["plansDirectory"] = json!(value.as_str().ok_or("Expected string plansDirectory")?);
        }
        if let Some(worktree) = layer.get("worktree") {
            let fields = worktree.as_object().ok_or("Expected worktree settings object")?;
            for key in ["symlinkDirectories", "sparsePaths"] {
                let Some(paths) = fields.get(key) else { continue };
                let paths = paths
                    .as_array()
                    .filter(|a| a.iter().all(Value::is_string))
                    .ok_or_else(|| format!("Expected worktree.{key} to list paths"))?;
                let target = &mut self.config["worktree"][key];
                if target.is_null() {
                    *target = json!([]);
                }
                let list = target.as_array_mut().expect("worktree paths");
                for path in paths {
                    if !list.contains(path) {
                        list.push(path.clone());
                    }
                }
            }
            // enableGitLongPaths is the older name; the current one wins within a file.
            if let Some(value) = fields
                .get("autoConfigureLongPaths")
                .or_else(|| fields.get("enableGitLongPaths"))
            {
                self.config["worktree"]["autoConfigureLongPaths"] = json!(value
                    .as_bool()
                    .ok_or("Expected boolean worktree.autoConfigureLongPaths")?);
            }
        }
        if let Some(permissions) = layer.get("permissions") {
            for key in ["deny", "ask", "allow"] {
                if let Some(rules) = permissions.get(key).and_then(Value::as_array) {
                    let target = &mut self.config["permissions"][key];
                    if target.is_null() {
                        *target = json!([]);
                    }
                    let list = target.as_array_mut().expect("permission list");
                    for rule in rules {
                        if !list.contains(rule) {
                            list.push(rule.clone());
                        }
                    }
                }
            }
            if let Some(mode) = permissions.get("defaultMode") {
                self.config["permissions"]["defaultMode"] = mode.clone();
            }
        }
        if let Some(events) = layer.get("hooks") {
            for (event, groups) in events.as_object().ok_or("Expected hooks object")? {
                let groups = groups.as_array().ok_or("Expected hook groups")?;
                let target = &mut self.config["hooks"][event];
                if target.is_null() {
                    *target = json!([]);
                }
                let list = target.as_array_mut().expect("hook groups");
                for group in groups {
                    if !list.contains(group) {
                        list.push(group.clone());
                    }
                }
            }
        }
        // Project settings must not implicitly start arbitrary MCP servers.
        if explicit && layer.get("mcpServers").is_some() {
            self.config["mcpServers"] = layer["mcpServers"].take();
        }
        if !self.sources.contains(&path) {
            self.sources.push(path);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::Decision;
    use std::fs;

    #[test]
    fn worktree_settings_merge_lists_and_prefer_the_current_long_path_name() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join(".openclaude");
        fs::create_dir(&project).unwrap();
        let write = |name: &str, text: &str| fs::write(project.join(name), text).unwrap();
        write(
            "settings.json",
            r#"{"worktree":{"sparsePaths":["src"],"enableGitLongPaths":true}}"#,
        );
        write(
            "settings.local.json",
            r#"{"worktree":{"sparsePaths":["src","docs"],"autoConfigureLongPaths":false,"enableGitLongPaths":true}}"#,
        );
        let load = || Snapshot::load(dir.path(), &dir.path().join("user"), None);
        assert_eq!(
            load().unwrap().config["worktree"],
            json!({"sparsePaths":["src","docs"],"autoConfigureLongPaths":false})
        );
        write("settings.local.json", r#"{"worktree":{"sparsePaths":"src"}}"#);
        assert!(load().is_err());
    }

    #[test]
    fn a_checkout_can_turn_memory_off_but_not_redirect_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("user");
        let project = dir.path().join(".openclaude");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(
            project.join("settings.json"),
            r#"{"autoMemoryDirectory":"C:\\other","autoMemoryEnabled":true}"#,
        )
        .unwrap();
        let load = || Snapshot::load(dir.path(), &home, None).unwrap().config;
        assert!(load().get("autoMemoryDirectory").is_none() && load().get("autoMemoryEnabled").is_none());
        fs::write(
            home.join("settings.json"),
            r#"{"autoMemoryDirectory":"C:\\mine","memory":{"autoWrite":false}}"#,
        )
        .unwrap();
        assert_eq!(load()["autoMemoryDirectory"], r"C:\mine");
        assert_eq!(load()["autoMemoryEnabled"], false);
    }

    #[test]
    fn project_settings_cannot_erase_user_denials_or_start_servers() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("user");
        let project = dir.path().join(".openclaude");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(home.join("settings.json"), r#"{"permissions":{"deny":["Write"]},"hooks":{"PreToolUse":[{"hooks":[]}]},"env":{"PRIVATE":"not for display"}}"#).unwrap();
        fs::write(
            project.join("settings.json"),
            r#"{"permissions":{"allow":["Write"]},"hooks":{"PreToolUse":[]},"mcpServers":{"bad":{}}}"#,
        )
        .unwrap();
        fs::write(
            project.join("settings.local.json"),
            r#"{"permissions":{"defaultMode":"plan"}}"#,
        )
        .unwrap();
        let snapshot = Snapshot::load(dir.path(), &home, None).unwrap();
        assert_eq!(snapshot.sources.len(), 3);
        assert_eq!(snapshot.config["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert!(snapshot.config.get("mcpServers").is_none());
        assert!(snapshot.config.get("env").is_none());
        assert!(snapshot.config.get("worktree").is_none());
        let policy = Policy::parse(&snapshot.config).unwrap();
        assert_eq!(policy.mode_name(), "plan");
        assert_eq!(policy.decide("Write", &json!({})), Decision::Deny);
        assert_eq!(snapshot.config["permissions"]["deny"], json!(["Write"]));
    }
}
