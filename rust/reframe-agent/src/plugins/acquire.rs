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

fn remove_owned_cache(home: &Path, path: &str) -> Result<()> {
    let cache = store::local(&home.join("plugins/reframe-cache"))?;
    let dir = Path::new(path);
    if dir.parent() == Some(&cache)
        && dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("package-"))
        && store::local(dir).as_deref() == Ok(dir)
    {
        fs::remove_dir_all(dir).map_err(|_| "Owned cache cleanup failed")?;
    }
    Ok(())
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
            let save = store::update(&self.home, &self.state, |s| {
                s["bootstrap"] = json!({"reason":"policy_blocked","last":at,"count":0,"next":0});
            });
            if save.is_err() {
                return BootstrapOutcome::new(
                    BootstrapStatus::RetryStateSaveFailed,
                    "Failed to save marketplace retry information; check plugin settings permissions",
                    Some(10),
                );
            }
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
        if cancel.load(Ordering::Acquire) {
            return BootstrapOutcome::new(BootstrapStatus::Cancelled, "Catalog acquisition cancelled", None);
        }
        let fresh = match self.revalidate_snapshot() {
            Ok(f) => f,
            Err(e) => return BootstrapOutcome::new(BootstrapStatus::Cancelled, e, None),
        };
        if fresh.official_present {
            return BootstrapOutcome::new(
                BootstrapStatus::AlreadyInstalled,
                "Official marketplace already installed",
                None,
            );
        }
        if !fresh.permits(&source) || official_autoinstall_disabled() {
            return BootstrapOutcome::new(
                BootstrapStatus::PolicyBlocked,
                "Official marketplace disabled by policy",
                None,
            );
        }
        let mut dir = match package::cache(&self.home) {
            Ok(d) => d,
            Err(e) => return BootstrapOutcome::new(BootstrapStatus::TransientFailure, e, Some(8)),
        };
        let mut result = acquire(false, &source, dir.path());
        if result.is_err() && fallback && !cancel.load(Ordering::Acquire) {
            dir = match package::cache(&self.home) {
                Ok(d) => d,
                Err(e) => return BootstrapOutcome::new(BootstrapStatus::TransientFailure, e, Some(8)),
            };
            result = acquire(true, &source, dir.path());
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
        if let Err(e) = self.revalidate_snapshot() {
            return BootstrapOutcome::new(BootstrapStatus::Cancelled, e, None);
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

    pub fn install(&self, id: &str, root: &Path, ui: &mut dyn Ui, cancel: &Arc<AtomicBool>) -> Result<String> {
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
        if cancel.load(Ordering::Acquire) {
            return Err("Plugin installation cancelled".into());
        }
        self.revalidate_reviewed_order(&order)?;

        let mut staged = vec![];
        for e in &order {
            let dir = package::cache(&self.home)?;
            package::obtain(&self.home, root, &e.base, &e.manifest["source"], dir.path(), cancel)?;
            let plugin = self.open(dir.path(), Some(&e.id))?;
            for raw_dep in deps::deps(&plugin.manifest)? {
                let qualified = deps::qualify(&raw_dep, &plugin.id);
                if !order.iter().any(|other| other.id == qualified) && !already_enabled.contains(&qualified) {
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
        self.revalidate_reviewed_order(&order)?;

        let old_caches: Vec<String> = staged
            .iter()
            .filter_map(|(dir, plugin, _)| {
                self.state["installed"][&plugin.id]["installPath"]
                    .as_str()
                    .filter(|old| Path::new(old) != dir.path())
                    .map(str::to_owned)
            })
            .collect();

        store::update(&self.home, &self.state, |state| {
            for (dir, plugin, values) in &staged {
                state["installed"][&plugin.id] =
                    json!({"scope":"user","installPath":dir.path(),"manifest":plugin.manifest,"ownedData":true});
                state["removed"].as_object_mut().map(|m| m.remove(&plugin.id));
                state["options"][&plugin.id] = values.clone();
            }
        })?;
        for (dir, _, _) in staged {
            let _ = dir.keep();
        }
        for old in old_caches {
            let _ = remove_owned_cache(&self.home, &old);
        }
        Ok(format!(
            "Successfully installed plugin: {selected} (scope: user, {} dependencies)",
            order.len() - 1
        ))
    }

    fn revalidate_reviewed_order(&self, order: &[&Entry]) -> Result<()> {
        let fresh = self.revalidate_snapshot()?;
        for e in order {
            if fresh.policy["managedPlugins"][&e.id] == false {
                return Err(format!("{} disabled by policy; reload and review again", e.id));
            }
            let same = fresh
                .entries
                .iter()
                .any(|cur| cur.id == e.id && cur.base == e.base && cur.manifest["source"] == e.manifest["source"]);
            if !same {
                return Err("Reviewed catalog entry changed; reload and review again".into());
            }
        }
        Ok(())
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
                remove_owned_cache(&self.home, path).map_err(|_| "Uninstalled; owned cache cleanup failed")?;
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

    struct Prompt(bool);
    impl Ui for Prompt {
        fn delta(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            self.0
        }
    }

    fn write_json(path: &Path, value: &Value) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, value.to_string()).unwrap();
    }

    #[test]
    fn catalog_refusal_no_fetch_and_approved_fallback_persists_once() {
        let tmp = tempfile::tempdir().unwrap();
        let load = || Catalog::load(tmp.path(), tmp.path(), &Startup::default()).unwrap();
        let cancel = AtomicBool::new(false);
        let mut ui = Prompt(false);
        let cat = load();
        let refused = cat.bootstrap_with_clock(100, &mut ui, &cancel, |_, _, _| panic!());
        assert_eq!(refused.status, BootstrapStatus::Refused);
        assert!(!refused.should_retry_lookup());
        assert!(!tmp.path().join("plugins/reframe.dpapi").exists());

        ui.0 = true;
        let mut calls = vec![];
        let installed = cat.bootstrap_with_clock(100, &mut ui, &cancel, |git, _, dir| {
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
        });
        assert_eq!(installed.status, BootstrapStatus::Installed);
        assert_eq!(installed.notice_secs, Some(7));
        assert!(installed.should_retry_lookup());
        assert_eq!(calls, [false, true]);

        let again = load().bootstrap_with_clock(200, &mut ui, &cancel, |_, _, _| panic!());
        assert_eq!(again.status, BootstrapStatus::AlreadyInstalled);
        assert!(again.should_retry_lookup());
    }

    #[test]
    fn bootstrap_persists_policy_block_and_reports_transient_and_save_failures() {
        let tmp = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let mut ui = Prompt(true);

        // Policy-blocked persists reason=policy_blocked and suppresses future startup offers.
        let blocked_start = Startup {
            trusted: json!({"blockedMarketplaces":[{"source":"github","repo":"anthropics/claude-plugins-official"}]}),
            ..Default::default()
        };
        let cat = Catalog::load(tmp.path(), tmp.path(), &blocked_start).unwrap();
        let out = cat.bootstrap_with_clock(500, &mut ui, &cancel, |_, _, _| panic!());
        assert_eq!(out.status, BootstrapStatus::PolicyBlocked);
        let reloaded = Catalog::load(tmp.path(), tmp.path(), &Startup::default()).unwrap();
        assert_eq!(reloaded.state["bootstrap"]["reason"], "policy_blocked");
        assert!(!reloaded.startup_offer());

        // Transient failure reports 8s notice and respects backoff clock; legacy state is retried.
        let tmp2 = tempfile::tempdir().unwrap();
        write_json(
            &tmp2.path().join("settings.json"),
            &json!({"officialMarketplaceAutoInstallAttempted": true}),
        );
        let cat2 = Catalog::load(tmp2.path(), tmp2.path(), &Startup::default()).unwrap();
        assert!(cat2.startup_offer());
        let fail = cat2.bootstrap_with_clock(1000, &mut ui, &cancel, |_, _, _| Err("gcs_unavailable"));
        assert_eq!(fail.status, BootstrapStatus::TransientFailure);
        assert_eq!(fail.notice_secs, Some(8));
        let cat2_reloaded = Catalog::load(tmp2.path(), tmp2.path(), &Startup::default()).unwrap();
        let skipped = cat2_reloaded.bootstrap_with_clock(1001, &mut ui, &cancel, |_, _, _| panic!());
        assert_eq!(skipped.status, BootstrapStatus::Skipped);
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

    #[test]
    fn qualified_dependency_graph_distinguishes_two_markets_and_enforces_allowlist() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mkt_a = home.join("mkt-a");
        let mkt_b = home.join("mkt-b");
        write_json(
            &mkt_a.join(".claude-plugin/marketplace.json"),
            &json!({
                "name": "market-a",
                "plugins": [
                    {"name": "app", "source": "./app", "dependencies": ["base@^1.0.0"]},
                    {"name": "cross", "source": "./cross", "dependencies": [{"name": "base", "marketplace": "market-b"}]},
                    {"name": "base", "source": "./base"}
                ]
            }),
        );
        write_json(
            &mkt_a.join("app/.claude-plugin/plugin.json"),
            &json!({"name":"app","dependencies":["base@^1.0.0"]}),
        );
        write_json(
            &mkt_a.join("cross/.claude-plugin/plugin.json"),
            &json!({"name":"cross","dependencies":[{"name":"base","marketplace":"market-b"}]}),
        );
        write_json(&mkt_a.join("base/.claude-plugin/plugin.json"), &json!({"name":"base"}));

        write_json(
            &mkt_b.join(".claude-plugin/marketplace.json"),
            &json!({"name": "market-b", "plugins": [{"name": "base", "source": "./base"}]}),
        );
        write_json(&mkt_b.join("base/.claude-plugin/plugin.json"), &json!({"name":"base"}));

        write_json(
            &home.join("plugins/known_marketplaces.json"),
            &json!({
                "market-a": {"installLocation": mkt_a, "source": {"source":"url","url":"https://example.com/a"}},
                "market-b": {"installLocation": mkt_b, "source": {"source":"url","url":"https://example.com/b"}}
            }),
        );
        // Enable app@market-a and base@market-b (NOT base@market-a): app@market-a must be demoted!
        write_json(
            &home.join("plugins/installed_plugins.json"),
            &json!({
                "version": 2,
                "plugins": {
                    "app@market-a": [{"scope": "user", "installPath": mkt_a.join("app")}],
                    "base@market-b": [{"scope": "user", "installPath": mkt_b.join("base")}]
                }
            }),
        );
        write_json(
            &home.join("settings.json"),
            &json!({"enabledPlugins": {"app@market-a": true, "base@market-b": true}}),
        );

        let cat = Catalog::load(home, home, &Startup::default()).unwrap();
        assert!(!cat.plugins.iter().any(|p| p.id == "app@market-a"));
        assert!(cat.plugins.iter().any(|p| p.id == "base@market-b"));
        // Imported data path uses sanitized plugin ID (#757).
        let base_b = cat.plugins.iter().find(|p| p.id == "base@market-b").unwrap();
        assert_eq!(base_b.data, home.join("plugins/data/base-market-b"));

        // Cross-market install of cross@market-a succeeds when base@market-b is already enabled (already-enabled exception).
        let mut ui = Prompt(true);
        let cancel = Arc::new(AtomicBool::new(false));
        assert!(cat.install("cross@market-a", home, &mut ui, &cancel).is_ok());

        // Without base@market-b enabled and without allowCrossMarketplaceDependenciesOn, cross-market auto-install is blocked.
        write_json(&home.join("settings.json"), &json!({"enabledPlugins": {}}));
        let cat2 = Catalog::load(home, home, &Startup::default()).unwrap();
        assert!(cat2.install("cross@market-a", home, &mut ui, &cancel).is_err());
    }

    #[test]
    fn install_repairs_missing_cache_folder_and_revalidates_on_concurrent_change() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mkt = home.join("mkt");
        write_json(
            &mkt.join(".claude-plugin/marketplace.json"),
            &json!({"name":"m","plugins":[{"name":"demo","source":"./demo"}]}),
        );
        write_json(&mkt.join("demo/.claude-plugin/plugin.json"), &json!({"name":"demo"}));
        write_json(
            &home.join("plugins/known_marketplaces.json"),
            &json!({"m":{"installLocation":mkt,"source":{"source":"url","url":"https://example.com/m"}}}),
        );

        let mut ui = Prompt(true);
        let cancel = Arc::new(AtomicBool::new(false));
        let cat = Catalog::load(home, home, &Startup::default()).unwrap();
        cat.install("demo@m", home, &mut ui, &cancel).unwrap();

        // Remove only the synthetic cache folder; reinstall must repair instead of short-circuiting (#753).
        let loaded = Catalog::load(home, home, &Startup::default()).unwrap();
        let old_path = loaded.state["installed"]["demo@m"]["installPath"]
            .as_str()
            .unwrap()
            .to_owned();
        fs::remove_dir_all(&old_path).unwrap();
        let broken = Catalog::load(home, home, &Startup::default()).unwrap();
        assert!(broken.plugins.is_empty());
        broken.install("demo@m", home, &mut ui, &cancel).unwrap();
        let repaired = Catalog::load(home, home, &Startup::default()).unwrap();
        assert!(repaired.plugins.iter().any(|p| p.id == "demo@m"));

        // Settings change during approval callback must abort with review-again (#761).
        struct MutatingApprove {
            settings_path: PathBuf,
        }
        impl Ui for MutatingApprove {
            fn delta(&mut self, _: &str) -> Result<()> {
                Ok(())
            }
            fn approve(&mut self, _: &str, _: &Value) -> bool {
                fs::write(&self.settings_path, r#"{"enabledPlugins":{"other@m":true}}"#).unwrap();
                true
            }
        }
        let mut mut_ui = MutatingApprove {
            settings_path: home.join("settings.json"),
        };
        let err = repaired.install("demo@m", home, &mut mut_ui, &cancel).unwrap_err();
        assert!(err.contains("review again"));

        // Second scope added during uninstall approval must abort without stale commit or cleanup (#761).
        struct AddScopeOnUninstall {
            reg_path: PathBuf,
            install_path: String,
        }
        impl Ui for AddScopeOnUninstall {
            fn delta(&mut self, _: &str) -> Result<()> {
                Ok(())
            }
            fn approve(&mut self, _: &str, _: &Value) -> bool {
                write_json(
                    &self.reg_path,
                    &json!({"version":2,"plugins":{"demo@m":[{"scope":"project","projectPath":"C:/other","installPath":self.install_path}]}}),
                );
                true
            }
        }
        let fresh_after = Catalog::load(home, home, &Startup::default()).unwrap();
        let cur_path = fresh_after.state["installed"]["demo@m"]["installPath"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut scope_ui = AddScopeOnUninstall {
            reg_path: home.join("plugins/installed_plugins.json"),
            install_path: cur_path.clone(),
        };
        let uerr = fresh_after
            .uninstall("demo@m", &mut scope_ui, &cancel, |_| panic!())
            .unwrap_err();
        assert!(uerr.contains("review again"));
        assert!(Path::new(&cur_path).exists());
    }
}
