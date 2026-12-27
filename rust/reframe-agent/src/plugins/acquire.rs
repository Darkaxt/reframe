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
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn retry(state: &Value, at: u64) -> bool {
    state["reason"] != "policy_blocked"
        && state["count"].as_u64().unwrap_or(0) < 10
        && state["next"].as_u64().unwrap_or(0) <= at
}
fn failure(state: &Value, reason: &str, at: u64) -> Value {
    let n = state["count"].as_u64().unwrap_or(0).saturating_add(1).min(10);
    json!({"reason":reason,"last":at,"count":n,"next":at+(3600u64<<n).min(7*86400)})
}

impl Catalog {
    pub fn startup_offer(&self) -> bool {
        !self.official_present
            && retry(&self.state["bootstrap"], now())
            && self.permits(&json!({"source":"github","repo":"anthropics/claude-plugins-official"}))
            && !std::env::var("OPENCLAUDE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL")
                .is_ok_and(|s| matches!(s.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"))
    }
    pub(super) fn permits(&self, source: &Value) -> bool {
        [&self.settings, &self.policy].iter().all(|layer| {
            let matches = |list: &Value| list.as_array().is_some_and(|a| a.iter().any(|e| e == source));
            !layer.get("blockedMarketplaces").is_some_and(matches)
                && layer.get("strictKnownMarketplaces").is_none_or(matches)
        })
    }

    pub fn bootstrap(&self, root: &Path, ui: &mut dyn Ui, cancel: &Arc<AtomicBool>) -> Result<String> {
        self.bootstrap_with(ui, cancel, |git, source, dest| {
            if !git {
                package::mirror(&self.home, dest, cancel).map_err(|_| "gcs_unavailable")
            } else if crate::process::resolve(root, "git").is_err() {
                Err("git_unavailable")
            } else {
                package::obtain(&self.home, root, root, source, dest, cancel).map_err(|_| "unknown")
            }
        })
    }

    fn bootstrap_with(
        &self,
        ui: &mut dyn Ui,
        cancel: &AtomicBool,
        mut acquire: impl FnMut(bool, &Value, &Path) -> std::result::Result<(), &'static str>,
    ) -> Result<String> {
        if self.official_present {
            return Ok("Official marketplace already installed".into());
        }
        let source = json!({"source":"github","repo":"anthropics/claude-plugins-official"});
        let previous = &self.state["bootstrap"];
        if !self.permits(&source)
            || std::env::var("OPENCLAUDE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL")
                .is_ok_and(|s| matches!(s.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"))
        {
            return Ok("Official marketplace disabled by policy".into());
        }
        if !retry(previous, now()) {
            return Ok(format!(
                "Official marketplace previously attempted: {}",
                previous["reason"].as_str().unwrap_or("unavailable")
            ));
        }
        let fallback = self.policy["officialGitFallback"] != false;
        if !ui.interactive() || !ui.approve("Install official language plugin catalog",&json!({"mirror":"downloads.claude.ai","gitFallback":fallback.then_some("https://github.com/anthropics/claude-plugins-official"),"scope":"user","action":"Download catalog only; no plugin or server launch"})) {return Ok("Official marketplace not requested".into());}
        let mut dir = package::cache(&self.home)?;
        let mut result = acquire(false, &source, dir.path());
        if result.is_err() && fallback && !cancel.load(Ordering::Acquire) {
            dir = package::cache(&self.home)?;
            result = acquire(true, &source, dir.path());
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Catalog acquisition cancelled".into());
        }
        let result = result.and_then(|_| {
            let data = object(dir.path(), ".claude-plugin/marketplace.json").map_err(|_| "unknown")?;
            if data["name"] != OFFICIAL || !data["plugins"].is_array() {
                return Err("unknown");
            }
            Ok(())
        });
        if let Err(reason) = result {
            store::update(&self.home, &self.state, |s| {
                s["bootstrap"] = failure(previous, reason, now())
            })
            .map_err(|_| "Failed to save marketplace retry information; check plugin settings permissions")?;
            return Err(format!(
                "Marketplace installation failed ({reason}); retry at eligible startup"
            ));
        }
        store::update(&self.home, &self.state, |s| {
            s["markets"][OFFICIAL] = json!({"installLocation":dir.path(),"source":source});
            s["bootstrap"] = Value::Null;
        })?;
        let _ = dir.keep();
        Ok("Official marketplace installed. Use /lsp recommend".into())
    }

    fn resolve<'a>(&'a self, id: &str, pending: &mut HashSet<String>, order: &mut Vec<&'a Entry>) -> Result<()> {
        let entry = self
            .entries
            .iter()
            .find(|e| e.id == id || e.id.split('@').next() == Some(id))
            .ok_or("Plugin not found in configured marketplaces")?;
        if order.iter().any(|e| e.id == entry.id) {
            return Ok(());
        }
        if pending.len() >= 32 || order.len() >= 64 || !pending.insert(entry.id.clone()) {
            return Err("Plugin dependency cycle or limit".into());
        }
        let (_, market) = identity(&entry.id)?;
        if self.policy["managedPlugins"][&entry.id] == false {
            return Err(format!("{} disabled by policy", entry.id));
        }
        for dep in deps(&entry.manifest)? {
            let qualified = if dep.contains('@') {
                dep.to_owned()
            } else {
                format!("{dep}@{market}")
            };
            if !self.plugins.iter().any(|p| p.id == qualified) {
                self.resolve(&qualified, pending, order)?;
            }
        }
        pending.remove(&entry.id);
        order.push(entry);
        Ok(())
    }

    pub fn install(&self, id: &str, root: &Path, ui: &mut dyn Ui, cancel: &Arc<AtomicBool>) -> Result<String> {
        let mut order = vec![];
        self.resolve(id, &mut HashSet::new(), &mut order)?;
        let selected = &order.last().unwrap().id;
        if self.state["installed"].get(selected).is_some() {
            return Ok(format!("{selected} already installed"));
        }
        let sources = order
            .iter()
            .map(|e| {
                let source = package::review(&e.manifest["source"])?;
                Ok(json!({"plugin":e.id,"source":source,"catalog":e.base}))
            })
            .collect::<Result<Vec<_>>>()?;
        if !ui.interactive() || !ui.approve("Install user language plugins",&json!({"packages":sources,"scope":"user","action":"Acquire and enable, not execute. No server binaries or scripts installed."})) {return Err("Plugin installation cancelled".into());}
        let mut staged = vec![];
        for e in &order {
            let dir = package::cache(&self.home)?;
            package::obtain(&self.home, root, &e.base, &e.manifest["source"], dir.path(), cancel)?;
            let plugin = self.open(dir.path(), Some(&e.id))?;
            if deps(&plugin.manifest)?.iter().any(|dep| {
                !order
                    .iter()
                    .any(|other| other.id == *dep || other.id.split('@').next() == Some(*dep))
                    && !self.plugins.iter().any(|p| p.id == *dep || p.name == *dep)
            }) {
                return Err("Package declares an unreviewed dependency".into());
            }
            let fields = options::fields(&plugin.manifest["userConfig"], &plugin.settings, &plugin.protected)?;
            let answers = if fields.is_empty() {
                None
            } else {
                let a = ui.lsp_setup(json!({"kind":"options","plugin":plugin.id,"fields":fields}))?;
                if a.is_null() {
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
        store::update(&self.home, &self.state, |state| {
            for (dir, plugin, values) in &staged {
                state["installed"][&plugin.id] =
                    json!({"scope":"user","installPath":dir.path(),"manifest":plugin.manifest,"ownedData":true});
                state["options"][&plugin.id] = values.clone();
            }
        })?;
        for (dir, _, _) in staged {
            let _ = dir.keep();
        }
        Ok(format!(
            "Successfully installed plugin: {selected} (scope: user, {} dependencies)",
            order.len() - 1
        ))
    }

    pub fn uninstall(&self, query: &str, ui: &mut dyn Ui, retire: impl FnOnce(&str)) -> Result<String> {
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
        let owned = self.state["installed"][id]["installPath"].as_str();
        store::update(&self.home, &self.state, |s| {
            s["installed"].as_object_mut().unwrap().remove(id);
            s["removed"][id] = json!(true);
            if last {
                s["options"].as_object_mut().unwrap().remove(id);
            }
        })?;
        retire(id);
        if last {
            if let Some(path) = owned {
                let cache = store::local(&self.home.join("plugins/reframe-cache"))?;
                let dir = Path::new(path);
                if dir.parent() == Some(&cache)
                    && dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("package-"))
                    && store::local(dir).as_deref() == Ok(dir)
                {
                    fs::remove_dir_all(dir).map_err(|_| "Uninstalled; owned cache cleanup failed")?;
                }
                let data = self.home.join("plugins/reframe-data").join(id);
                if self.state["installed"][id]["ownedData"] == true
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
mod tests {
    use super::*;
    #[test]
    fn catalog_refusal_no_fetch_and_approved_fallback_persists_once() {
        struct Prompt(bool);
        impl Ui for Prompt {
            fn delta(&mut self, _: &str) -> Result<()> {
                Ok(())
            }
            fn approve(&mut self, _: &str, _: &Value) -> bool {
                self.0
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let load = || Catalog::load(tmp.path(), tmp.path(), &Startup::default()).unwrap();
        let cancel = AtomicBool::new(false);
        let mut ui = Prompt(false);
        let cat = load();
        assert!(cat
            .bootstrap_with(&mut ui, &cancel, |_, _, _| panic!())
            .unwrap()
            .contains("not requested"));
        ui.0 = true;
        let mut calls = vec![];
        cat.bootstrap_with(&mut ui, &cancel, |git, _, dir| {
            calls.push(git);
            if !git {
                fs::write(dir.join("incomplete"), "partial").unwrap();
                return Err("gcs_unavailable");
            }
            assert!(!dir.join("incomplete").exists());
            fs::create_dir(dir.join(".claude-plugin")).unwrap();
            fs::write(
                dir.join(".claude-plugin/marketplace.json"),
                json!({"name":OFFICIAL,"plugins":[]}).to_string(),
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(calls, [false, true]);
        assert!(load()
            .bootstrap_with(&mut ui, &cancel, |_, _, _| panic!())
            .unwrap()
            .contains("already installed"));
    }

    #[test]
    fn bootstrap_retry_clock_obeys_incremented_count_and_cap() {
        let mut state = Value::Null;
        for n in 1..=10 {
            state = failure(&state, "gcs_unavailable", 10);
            let at = 10 + ((3600u64 << n).min(7 * 86400));
            assert!(!retry(&state, at - 1));
            assert_eq!(retry(&state, at), n < 10);
        }
        assert!(!retry(&json!({"reason":"policy_blocked"}), u64::MAX));
    }
}
