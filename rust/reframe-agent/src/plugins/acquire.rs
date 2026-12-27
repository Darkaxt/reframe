//! User-scoped plugin operations, from OpenClaude 2fb88b8 services/plugins/pluginOperations.ts.
use super::*;
use std::{
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

const OFFICIAL: &str = "claude-plugins-official";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BootstrapStatus {
    Installed,
    AlreadyInstalled,
    Refused,
    Cancelled,
    PolicyBlocked,
    Skipped,
    TransientFailure,
    RetryStateSaveFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BootstrapOutcome {
    pub status: BootstrapStatus,
    pub message: String,
    pub notice_secs: Option<u8>,
}

impl BootstrapOutcome {
    pub fn should_retry_lookup(&self) -> bool {
        matches!(
            self.status,
            BootstrapStatus::Installed | BootstrapStatus::AlreadyInstalled
        )
    }

    pub fn is_err(&self) -> bool {
        matches!(
            self.status,
            BootstrapStatus::Cancelled | BootstrapStatus::TransientFailure | BootstrapStatus::RetryStateSaveFailed
        )
    }

    pub fn into_result(self) -> Result<String> {
        if self.is_err() {
            Err(self.message)
        } else {
            Ok(self.message)
        }
    }

    fn new(status: BootstrapStatus, message: impl Into<String>, notice_secs: Option<u8>) -> Self {
        Self {
            status,
            message: message.into(),
            notice_secs,
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn official_autoinstall_disabled() -> bool {
    std::env::var("OPENCLAUDE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL")
        .is_ok_and(|s| matches!(s.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"))
}

fn retry(state: &Value, at: u64) -> bool {
    if state.is_null() {
        return true;
    }
    state["reason"] != "policy_blocked"
        && state["count"].as_u64().unwrap_or(0) < 10
        && state["next"].as_u64().unwrap_or(0) <= at
}

fn failure(state: &Value, reason: &str, at: u64) -> Value {
    let n = state["count"].as_u64().unwrap_or(0).saturating_add(1).min(10);
    json!({"reason":reason,"last":at,"count":n,"next":at+(3600u64<<n).min(7*86400)})
}

fn same_path(a: &Path, b: &str) -> bool {
    let norm = |s: &str| {
        s.trim_start_matches(r"\\?\")
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase()
    };
    if norm(&a.to_string_lossy()) == norm(b) {
        return true;
    }
    matches!(
        (store::local(a), store::local(Path::new(b))),
        (Ok(la), Ok(lb)) if norm(&la.to_string_lossy()) == norm(&lb.to_string_lossy())
    )
}

// Removal is recursive. Even disabled or shadowed external registrations still own their files.
fn path_referenced(catalog: &Catalog, installed: &Value, path: &Path) -> bool {
    let normalized = |p: &Path| {
        let local = store::local(p).unwrap_or_else(|_| p.to_owned());
        PathBuf::from(
            local
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .replace('\\', "/")
                .to_lowercase(),
        )
    };
    let parent = normalized(path);
    let inside = |p: &Path| normalized(p).starts_with(&parent);
    if catalog.start.dirs.iter().any(|dir| inside(&catalog.root.join(dir))) {
        return true;
    }
    for records in [&catalog.registrations["plugins"], installed] {
        if let Some(map) = records.as_object() {
            for data in map.values() {
                let rows = data
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(data));
                if rows
                    .iter()
                    .any(|row| row["installPath"].as_str().is_some_and(|p| inside(Path::new(p))))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn owned_cache_dir(home: &Path, path: &str) -> Result<Option<PathBuf>> {
    let cache_root = home.join("plugins/reframe-cache");
    match cache_root.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Cannot inspect plugin cache".into()),
        Ok(_) => {}
    }
    let cache = store::local(&cache_root)?;
    let dir = Path::new(path);
    match dir.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Cannot inspect owned cache".into()),
        Ok(_) => {}
    }
    let canonical = store::local(dir)?;
    if canonical.parent() == Some(cache.as_path())
        && canonical
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("package-"))
    {
        Ok(Some(canonical))
    } else {
        Ok(None)
    }
}

fn remove_owned_cache(home: &Path, path: &str) -> Result<()> {
    if let Some(dir) = owned_cache_dir(home, path)? {
        fs::remove_dir_all(dir).map_err(|_| "Owned cache cleanup failed")?;
    }
    Ok(())
}

fn record_pending_cleanup(home: &Path, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    if let Ok(current) = store::load(home) {
        let _ = store::update(home, &current, |state| {
            let list = state["pendingCleanup"].as_array().cloned().unwrap_or_default();
            let mut next = list;
            for path in paths {
                if !next.iter().any(|v| v.as_str() == Some(path.as_str())) {
                    next.push(json!(path));
                }
            }
            state["pendingCleanup"] = Value::Array(next);
        });
    }
}

impl Catalog {
    fn bootstrap_state(&self) -> Value {
        if self.state["bootstrap"].is_object() {
            return self.state["bootstrap"].clone();
        }
        if self.settings["officialMarketplaceAutoInstallAttempted"] == true {
            let reason = self.settings["officialMarketplaceAutoInstallFailReason"].clone();
            let count = self.settings["officialMarketplaceAutoInstallRetryCount"]
                .as_u64()
                .unwrap_or(0);
            let raw_next = self.settings["officialMarketplaceAutoInstallNextRetryTime"]
                .as_u64()
                .unwrap_or(0);
            let next = if raw_next > 10_000_000_000 {
                raw_next / 1000
            } else {
                raw_next
            };
            return json!({"reason": reason, "count": count, "next": next});
        }
        Value::Null
    }

    pub fn startup_offer(&self) -> bool {
        !self.official_present
            && retry(&self.bootstrap_state(), now())
            && self.permits(&json!({"source":"github","repo":"anthropics/claude-plugins-official"}))
            && !official_autoinstall_disabled()
    }

    pub(super) fn permits(&self, source: &Value) -> bool {
        [&self.settings, &self.policy].iter().all(|layer| {
            let matches = |list: &Value| list.as_array().is_some_and(|a| a.iter().any(|e| e == source));
            !layer.get("blockedMarketplaces").is_some_and(matches)
                && layer.get("strictKnownMarketplaces").is_none_or(matches)
        })
    }

    pub fn bootstrap(&self, root: &Path, ui: &mut dyn Ui, cancel: &Arc<AtomicBool>) -> BootstrapOutcome {
        self.bootstrap_with_clock(now(), ui, cancel, |git, source, dest| {
            if !git {
                package::mirror(&self.home, dest, cancel).map_err(|_| "gcs_unavailable")
            } else if crate::process::resolve(root, "git").is_err() {
                Err("git_unavailable")
            } else {
                package::obtain(&self.home, root, root, source, dest, cancel).map_err(|_| "unknown")
            }
        })
    }

    fn revalidate_bootstrap(&self, source: &Value, cancel: &AtomicBool) -> std::result::Result<Self, BootstrapOutcome> {
        if cancel.load(Ordering::Acquire) {
            return Err(BootstrapOutcome::new(
                BootstrapStatus::Cancelled,
                "Catalog acquisition cancelled",
                None,
            ));
        }
        let fresh = self
            .revalidate_snapshot()
            .map_err(|e| BootstrapOutcome::new(BootstrapStatus::Cancelled, e, None))?;
        if fresh.official_present {
            return Err(BootstrapOutcome::new(
                BootstrapStatus::AlreadyInstalled,
                "Official marketplace already installed",
                None,
            ));
        }
        if !fresh.permits(source) || official_autoinstall_disabled() {
            return Err(BootstrapOutcome::new(
                BootstrapStatus::PolicyBlocked,
                "Official marketplace disabled by policy",
                None,
            ));
        }
        Ok(fresh)
    }

    fn bootstrap_with_clock(
        &self,
        at: u64,
        ui: &mut dyn Ui,
        cancel: &AtomicBool,
        mut acquire: impl FnMut(bool, &Value, &Path) -> std::result::Result<(), &'static str>,
    ) -> BootstrapOutcome {
        if self.official_present {
            return BootstrapOutcome::new(
                BootstrapStatus::AlreadyInstalled,
                "Official marketplace already installed",
                None,
            );
        }
        let source = json!({"source":"github","repo":"anthropics/claude-plugins-official"});
        let previous = self.bootstrap_state();
        if !retry(&previous, at) {
            let reason = previous["reason"].as_str().unwrap_or("unavailable");
            let status = if reason == "policy_blocked" {
                BootstrapStatus::PolicyBlocked
            } else {
                BootstrapStatus::Skipped
            };
            return BootstrapOutcome::new(
                status,
                format!("Official marketplace previously attempted: {reason}"),
                None,
            );
        }
        if !self.permits(&source) || official_autoinstall_disabled() {
            return BootstrapOutcome::new(
                BootstrapStatus::PolicyBlocked,
                "Official marketplace disabled by policy",
                None,
            );
        }
        let fallback = self.policy["officialGitFallback"] != false;
        if !ui.interactive()
            || !ui.approve(
                "Install official language plugin catalog",
                &json!({
                    "mirror":"downloads.claude.ai",
                    "gitFallback":fallback.then_some("https://github.com/anthropics/claude-plugins-official"),
                    "scope":"user",
                    "action":"Download catalog only; no plugin or server launch"
                }),
            )
        {
            return BootstrapOutcome::new(BootstrapStatus::Refused, "Official marketplace not requested", None);
        }
        if let Err(outcome) = self.revalidate_bootstrap(&source, cancel) {
            return outcome;
        }
        let mut dir = match package::cache(&self.home) {
            Ok(d) => d,
            Err(e) => return BootstrapOutcome::new(BootstrapStatus::TransientFailure, e, Some(8)),
        };
        let mut result = acquire(false, &source, dir.path());
        if result.is_err() && fallback {
            let fresh_fallback = match self.revalidate_bootstrap(&source, cancel) {
                Ok(f) => f,
                Err(outcome) => return outcome,
            };
            if fresh_fallback.policy["officialGitFallback"] != false {
                dir = match package::cache(&self.home) {
                    Ok(d) => d,
                    Err(e) => return BootstrapOutcome::new(BootstrapStatus::TransientFailure, e, Some(8)),
                };
                result = acquire(true, &source, dir.path());
            }
        }
        if cancel.load(Ordering::Acquire) {
            return BootstrapOutcome::new(BootstrapStatus::Cancelled, "Catalog acquisition cancelled", None);
        }
        let result = result.and_then(|_| {
            let data = object(dir.path(), ".claude-plugin/marketplace.json").map_err(|_| "unknown")?;
            if data["name"] != OFFICIAL || !data["plugins"].is_array() {
                return Err("unknown");
            }
            Ok(())
        });
        // Both a successful install and a retry record commit the reviewed snapshot.
        if let Err(outcome) = self.revalidate_bootstrap(&source, cancel) {
            return outcome;
        }
        if cancel.load(Ordering::Acquire) {
            return BootstrapOutcome::new(BootstrapStatus::Cancelled, "Catalog acquisition cancelled", None);
        }
        if let Err(reason) = result {
            if store::update(&self.home, &self.state, |s| {
                s["bootstrap"] = failure(&previous, reason, at)
            })
            .is_err()
            {
                return BootstrapOutcome::new(
                    BootstrapStatus::RetryStateSaveFailed,
                    "Failed to save marketplace retry information; check plugin settings permissions",
                    Some(10),
                );
            }
            return BootstrapOutcome::new(
                BootstrapStatus::TransientFailure,
                format!("Marketplace installation failed ({reason}); retry at eligible startup"),
                Some(8),
            );
        }
        if store::update(&self.home, &self.state, |s| {
            s["markets"][OFFICIAL] = json!({"installLocation":dir.path(),"source":source});
            s["bootstrap"] = Value::Null;
        })
        .is_err()
        {
            return BootstrapOutcome::new(
                BootstrapStatus::RetryStateSaveFailed,
                "Failed to save marketplace retry information; check plugin settings permissions",
                Some(10),
            );
        }
        let _ = dir.keep();
        BootstrapOutcome::new(
            BootstrapStatus::Installed,
            "Official marketplace installed. Use /lsp recommend",
            Some(7),
        )
    }

    pub fn install(
        &self,
        id: &str,
        root: &Path,
        ui: &mut dyn Ui,
        cancel: &Arc<AtomicBool>,
        retire: impl FnMut(&str),
    ) -> Result<String> {
        self.install_with(id, ui, cancel, retire, |e, dest| {
            package::obtain(&self.home, root, &e.base, &e.manifest["source"], dest, cancel)
        })
    }

    fn install_with(
        &self,
        id: &str,
        ui: &mut dyn Ui,
        cancel: &AtomicBool,
        mut retire: impl FnMut(&str),
        mut fetch: impl FnMut(&Entry, &Path) -> Result<()>,
    ) -> Result<String> {
        let already_enabled: HashSet<String> = self.plugins.iter().map(|p| p.id.clone()).collect();
        let order = deps::resolve_closure(
            id,
            &self.entries,
            &self.market_allowlists,
            &already_enabled,
            &self.policy,
        )?;
        let selected = &order.last().unwrap().id;
        let sources = order
            .iter()
            .map(|e| {
                let source = package::review(&e.manifest["source"])?;
                Ok(json!({"plugin":e.id,"source":source,"catalog":e.base}))
            })
            .collect::<Result<Vec<_>>>()?;
        if !ui.interactive()
            || !ui.approve(
                "Install user language plugins",
                &json!({
                    "packages":sources,
                    "scope":"user",
                    "action":"Acquire and enable, not execute. No server binaries or scripts installed."
                }),
            )
        {
            return Err("Plugin installation cancelled".into());
        }

        let mut staged = vec![];
        for (idx, e) in order.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Err("Plugin installation cancelled".into());
            }
            self.revalidate_reviewed_order(id, &order)?;
            let dir = package::cache(&self.home)?;
            fetch(e, dir.path())?;
            if cancel.load(Ordering::Acquire) {
                return Err("Plugin installation cancelled".into());
            }
            let plugin = self.open(dir.path(), Some(&e.id))?;
            for raw_dep in deps::deps(&plugin.manifest)? {
                let qualified = deps::qualify(&raw_dep, &plugin.id);
                let in_prior_order = order[..idx].iter().any(|other| other.id == qualified);
                let in_already_enabled =
                    already_enabled.contains(&qualified) && !order[idx..].iter().any(|other| other.id == qualified);
                if !in_prior_order && !in_already_enabled {
                    return Err("Package declares an unreviewed dependency".into());
                }
            }
            let fields = options::fields(&plugin.manifest["userConfig"], &plugin.settings, &plugin.protected)?;
            let answers = if fields.is_empty() {
                None
            } else {
                let a = ui.lsp_setup(json!({"kind":"options","plugin":plugin.id,"fields":fields}))?;
                if cancel.load(Ordering::Acquire) || a.is_null() {
                    return Err("Plugin installation cancelled".into());
                }
                Some(a)
            };
            let values = options::values(
                &plugin.manifest["userConfig"],
                &plugin.settings,
                &plugin.protected,
                answers.as_ref(),
            )?;
            staged.push((dir, plugin, values));
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Plugin installation cancelled".into());
        }
        let fresh = self.revalidate_reviewed_order(id, &order)?;
        if cancel.load(Ordering::Acquire) {
            return Err("Plugin installation cancelled".into());
        }

        let old_caches: Vec<(String, String)> = staged
            .iter()
            .filter_map(|(dir, plugin, _)| {
                fresh.state["installed"][&plugin.id]["installPath"]
                    .as_str()
                    .filter(|old| !same_path(dir.path(), old))
                    .map(|old| (plugin.id.clone(), old.to_owned()))
            })
            .collect();

        let mut after_installed = fresh.state["installed"].clone();
        store::update(&self.home, &self.state, |state| {
            for (dir, plugin, values) in &staged {
                let record =
                    json!({"scope":"user","installPath":dir.path(),"manifest":plugin.manifest,"ownedData":true});
                state["installed"][&plugin.id] = record.clone();
                state["removed"].as_object_mut().map(|m| m.remove(&plugin.id));
                state["options"][&plugin.id] = values.clone();
                after_installed[&plugin.id] = record;
            }
        })?;
        for (dir, _, _) in staged {
            let _ = dir.keep();
        }
        let mut failed_cleanups = Vec::new();
        for (plugin_id, old) in old_caches {
            if path_referenced(&fresh, &after_installed, Path::new(&old)) {
                continue;
            }
            match owned_cache_dir(&self.home, &old) {
                Ok(None) => {}
                Ok(Some(canonical)) => {
                    retire(&plugin_id);
                    if fs::remove_dir_all(canonical).is_err() {
                        failed_cleanups.push(old);
                    }
                }
                Err(_) => failed_cleanups.push(old),
            }
        }
        if !failed_cleanups.is_empty() {
            record_pending_cleanup(&self.home, &failed_cleanups);
            return Err(format!(
                "Installed {selected}, but failed to remove superseded cache ({} item(s))",
                failed_cleanups.len()
            ));
        }
        Ok(format!(
            "Successfully installed plugin: {selected} (scope: user, {} dependencies)",
            order.len() - 1
        ))
    }

    fn revalidate_reviewed_order(&self, root_query: &str, order: &[&Entry]) -> Result<Self> {
        let fresh = self.revalidate_snapshot()?;
        for e in order {
            if fresh.policy["managedPlugins"][&e.id] == false {
                return Err(format!("{} disabled by policy; reload and review again", e.id));
            }
        }
        let fresh_enabled: HashSet<String> = fresh.plugins.iter().map(|p| p.id.clone()).collect();
        let fresh_order = deps::resolve_closure(
            root_query,
            &fresh.entries,
            &fresh.market_allowlists,
            &fresh_enabled,
            &fresh.policy,
        )
        .map_err(|_| "Reviewed catalog entry changed; reload and review again")?;
        if fresh_order.len() != order.len()
            || !fresh_order
                .iter()
                .zip(order)
                .all(|(cur, prev)| cur.id == prev.id && cur.base == prev.base && cur.manifest == prev.manifest)
        {
            return Err("Reviewed catalog entry changed; reload and review again".into());
        }
        Ok(fresh)
    }

    pub fn uninstall(
        &self,
        query: &str,
        ui: &mut dyn Ui,
        cancel: &AtomicBool,
        retire: impl FnOnce(&str),
    ) -> Result<String> {
        let id = [&self.state["installed"], &self.registrations["plugins"]]
            .into_iter()
            .filter_map(Value::as_object)
            .flat_map(|m| m.keys())
            .find(|id| (query == *id || id.split('@').next() == Some(query)) && self.installed(id))
            .ok_or("Plugin is not installed")?;
        identity(id)?;
        let records = self.records(id);
        if !records.iter().any(|r| r["scope"].as_str().unwrap_or("user") == "user") {
            return Err("Not installed at user scope. Change the owning scope or disable the shared project plugin in local settings.".into());
        }
        let last = records.iter().all(|r| r["scope"].as_str().unwrap_or("user") == "user");
        if self.policy["managedPlugins"].get(id).is_some() {
            return Err("Plugin is managed by policy".into());
        }
        if !ui.interactive()
            || !ui.approve(
                "Uninstall user language plugin",
                &json!({"plugin":id,"scope":"user","removeOwnedCacheOptionsAndData":last}),
            )
        {
            return Err("Plugin removal cancelled".into());
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Plugin removal cancelled".into());
        }
        let fresh = self.revalidate_snapshot()?;
        let fresh_records = fresh.records(id);
        let fresh_last = fresh_records
            .iter()
            .all(|r| r["scope"].as_str().unwrap_or("user") == "user");
        if !fresh_records
            .iter()
            .any(|r| r["scope"].as_str().unwrap_or("user") == "user")
            || fresh_last != last
            || fresh.policy["managedPlugins"].get(id).is_some()
        {
            return Err("Plugin scope or policy changed; reload and review again".into());
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Plugin removal cancelled".into());
        }
        let owned = self.state["installed"][id]["installPath"].as_str();
        let mut after_installed = fresh.state["installed"].clone();
        store::update(&self.home, &self.state, |s| {
            s["installed"].as_object_mut().unwrap().remove(id);
            s["removed"][id] = json!(true);
            after_installed.as_object_mut().unwrap().remove(id);
            if last {
                s["options"].as_object_mut().unwrap().remove(id);
            }
        })?;
        retire(id);
        if last {
            if let Some(path) = owned {
                if !path_referenced(&fresh, &after_installed, Path::new(path))
                    && remove_owned_cache(&self.home, path).is_err()
                {
                    record_pending_cleanup(&self.home, &[path.to_owned()]);
                    return Err("Uninstalled; owned cache cleanup failed".into());
                }
                let data = self.home.join("plugins/reframe-data").join(id);
                if self.state["installed"][id]["ownedData"] == true
                    && !path_referenced(&fresh, &after_installed, &data)
                    && data
                        .try_exists()
                        .map_err(|_| "Uninstalled; cannot inspect owned plugin data")?
                {
                    let dir = store::local(&data)?;
                    fs::remove_dir_all(dir).map_err(|_| "Uninstalled; data cleanup failed")?;
                }
            }
        }
        Ok(format!("Successfully uninstalled plugin: {id} (scope: user)"))
    }
}

#[cfg(test)]
#[path = "acquire_tests.rs"]
mod tests;
