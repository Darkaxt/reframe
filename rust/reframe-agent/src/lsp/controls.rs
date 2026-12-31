//! Local command surfaces from OpenClaude 2fb88b8 src/commands/{lsp,diagnostics} and useLspPluginRecommendation.
use super::*;

fn candidates(cat: &Catalog, programs: &crate::process::Workspace, extensions: &[String]) -> Vec<Value> {
    let mut entries: Vec<_> = cat.entries.iter().collect();
    entries.sort_by_key(|e| !e.official);
    entries.into_iter().filter_map(|entry|{
        let (command,exts)=recommend::extract(&entry.manifest)?;
        if !exts.iter().any(|e|extensions.contains(e)) {return None;}
        let resolution=config::resolve(programs,&command);
        let installed=resolution.is_ok();
        let hint=match resolution {
            Ok((exe,args))=>format!("{} {}",exe.display(),args.join(" ")),
            Err(e)=>e,
        };
        Some(json!({"id":entry.id,"extensions":exts,"command":command,"installed":cat.installed(&entry.id),"description":safe(entry.manifest["description"].as_str().unwrap_or_default()),"binaryInstalled":installed,"resolution":hint}))
    }).collect()
}

fn notice(ui: &mut dyn Ui, text: &str, seconds: u64) -> Result<()> {
    ui.status(json!({"kind":"lsp_notice","text":safe(text),"seconds":seconds}))
}

impl Session {
    pub(super) fn language_notices(&self, ui: &mut dyn Ui) -> Result<()> {
        if !ui.interactive() {
            return Ok(());
        }
        let new = {
            let mut state = self.language.0.lock().unwrap();
            let mut errors = state.errors.clone();
            if let Some(reason) = state
                .unavailable
                .as_ref()
                .filter(|e| !e.starts_with("LSP not started") && !e.starts_with("LSP unavailable"))
            {
                errors.push(format!("Initialization failed: {reason}"));
            }
            for s in &state.servers {
                if let Some(e) = s.status().2 {
                    errors.push(format!("{}: {e}", s.spec.name));
                }
            }
            state.seen.retain(|e| errors.contains(e));
            errors
                .into_iter()
                .filter(|e| state.seen.insert(e.clone()))
                .collect::<Vec<_>>()
        };
        for error in new {
            notice(ui, &format!("LSP: {error} · /lsp status for details"), 8)?;
        }
        Ok(())
    }

    fn language_status(&self) -> String {
        let state = self.language.0.lock().unwrap();
        if let Some(error) = &state.unavailable {
            return error.clone();
        }
        let mut lines = vec!["LSP initialization: success".to_owned()];
        let mut servers: Vec<_> = state.servers.iter().collect();
        servers.sort_by_key(|s| &s.spec.name);
        if servers.is_empty() {
            lines.push("No LSP servers configured. Use /lsp recommend for suggestions.".into());
        } else {
            lines.push(format!(
                "{} language server(s). Configured servers start lazily on first use.",
                servers.len()
            ));
        }
        for s in servers {
            let (available, label, error) = s.status();
            let mut exts: Vec<_> = s.spec.languages.iter().map(|(k, _)| k.as_str()).collect();
            exts.sort();
            let d = &s.spec.display;
            lines.push(format!(
                "{} [{label}] {}\n  {} {} · stdio · {}",
                s.spec.name,
                if available { "" } else { "recovery exhausted" },
                d["executable"].as_str().unwrap_or_default(),
                d["arguments"],
                exts.join(", ")
            ));
            if d["requestedTransport"] == "socket" {
                lines.push("  socket declaration uses stdio".into());
            }
            if d["settingsUnused"] == true {
                lines.push("  settings accepted but not sent".into());
            }
            if let Some(e) = error {
                lines.push(format!("  Last error: {e}"));
            }
        }
        lines.extend(state.errors.iter().cloned());
        if !state.errors.is_empty() {
            lines.push("Correct the plugin or use /lsp configure <id>, then /reload-plugins".into());
        }
        safe(&lines.join("\n"))
    }

    fn plugin_changes_allowed(&self) -> bool {
        !self.history.plan.active && self.policy.mode_name() == "default" && self.lsp_permitted()
    }

    pub(crate) fn track_language_file(&self, file: &str) {
        let mut state = self.language.0.lock().unwrap();
        if !state.offered && state.tracked.len() < 5000 && !state.checked.contains(&file.to_lowercase()) {
            state.tracked.push(file.to_owned());
        }
    }

    // Recommendations never interrupt an edit, RPC, model turn or goal loop.
    pub(crate) fn language_idle(&self, ui: &mut dyn Ui) {
        let files = std::mem::take(&mut self.language.0.lock().unwrap().tracked);
        if files.is_empty() || !ui.interactive() || !self.plugin_changes_allowed() {
            return;
        }
        let Ok(cat) = self.catalog() else { return };
        for file in files {
            if self.active().is_err() || self.language.0.lock().unwrap().offered {
                break;
            }
            if let Err(e) = self.offer_for(&file, ui, &cat) {
                let _ = notice(ui, &e, 8);
            }
        }
    }

    fn offer_for(&self, file: &str, ui: &mut dyn Ui, cat: &Catalog) -> Result<()> {
        {
            let mut s = self.language.0.lock().unwrap();
            if s.offered || s.checked.len() >= 5000 || !s.checked.insert(file.to_lowercase()) {
                return Ok(());
            }
        }
        let Some((_, ext)) = file.rsplit_once('.') else {
            return Ok(());
        };
        let prefs = &cat.state["preferences"];
        if prefs["lspRecommendationDisabled"] == true
            || prefs["lspRecommendationIgnoredCount"].as_u64().unwrap_or(0) >= 5
        {
            return Ok(());
        }
        let ext = format!(".{}", ext.to_lowercase());
        let never = prefs["lspRecommendationNeverPlugins"].as_array();
        let Some(candidate) = candidates(
            cat,
            &self.workspace(&self.boundary(&self.root))?,
            std::slice::from_ref(&ext),
        )
        .into_iter()
        .find(|c| {
            c["installed"] == false && c["binaryInstalled"] == true && !never.is_some_and(|a| a.contains(&c["id"]))
        }) else {
            return Ok(());
        };
        self.language.0.lock().unwrap().offered = true;
        let start = Instant::now();
        let reply=ui.lsp_setup(json!({"kind":"recommend","title":"LSP Plugin Recommendation","plugin":candidate["id"],"description":candidate["description"],"extension":ext,"prompt":"Enable go-to-definition and error checking for these files?","choices":["Yes, install","No, not now","Never for this plugin","Disable all suggestions"],"timeout":30}))?;
        self.active()?;
        self.apply_offer(cat, ui, &candidate["id"], &reply, start.elapsed())
    }

    pub(super) fn apply_offer(
        &self,
        cat: &Catalog,
        ui: &mut dyn Ui,
        id: &Value,
        reply: &Value,
        elapsed: Duration,
    ) -> Result<()> {
        let never = cat.state["preferences"]["lspRecommendationNeverPlugins"].as_array();
        match reply.as_u64().filter(|_| elapsed < Duration::from_secs(30)) {
            Some(0) => {
                let current = self.catalog()?;
                if current.state != cat.state {
                    return Err("Plugins changed. Use /lsp recommend to review again.".into());
                }
                let result = self.install_language(&current, id.as_str().ok_or("Missing plugin ID")?, ui);
                let message = self.refresh_after(result);
                notice(ui, &message, 8)
            }
            Some(2) => cat.preferences(|p| {
                let mut ids = never.cloned().unwrap_or_default();
                ids.push(id.clone());
                p["lspRecommendationNeverPlugins"] = Value::Array(ids);
            }),
            Some(3) => cat.preferences(|p| p["lspRecommendationDisabled"] = json!(true)),
            _ if elapsed >= Duration::from_secs(28) => cat.preferences(|p| {
                p["lspRecommendationIgnoredCount"] = json!(p["lspRecommendationIgnoredCount"].as_u64().unwrap_or(0) + 1)
            }),
            _ => Ok(()),
        }
    }

    fn install_language(&self, cat: &Catalog, id: &str, ui: &mut dyn Ui) -> Result<String> {
        cat.install(id, &self.boundary(&self.root), ui, &self.cancel, |id| {
            self.retire_plugin(id)
        })
        .map(|message| format!("{message}. Language support only: plugin hooks and commands are not activated"))
    }

    fn retire_plugin(&self, id: &str) {
        let servers = self.language.0.lock().unwrap().servers.clone();
        for server in servers.iter().filter(|s| s.spec.source == id) {
            server.retire();
        }
        self.language.0.lock().unwrap().servers.retain(|s| s.spec.source != id);
    }

    fn refresh_after(&self, result: Result<String>) -> String {
        let refresh = self.refresh_language(false);
        let message = match result {
            Ok(message) => message,
            Err(error) => return error,
        };
        if refresh.is_err() || !self.language.0.lock().unwrap().errors.is_empty() {
            return format!("{message}. Refresh reported errors; inspect /lsp status, then /reload-plugins");
        }
        format!(
            "{message}. {} LSP server(s) configured. Use /lsp restart to reinitialize.",
            self.language.0.lock().unwrap().servers.len()
        )
    }

    pub(crate) fn language_command(&mut self, prompt: &str, ui: &mut dyn Ui) -> Result<bool> {
        let (name, args) = prompt
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((prompt.trim(), ""));
        let service = Arc::downgrade(&self.language.0);
        let send = ui.language_notice();
        self.language.0.lock().unwrap().progress = ui.interactive().then(|| send.clone());
        self.language.0.lock().unwrap().notice = Some(Arc::new(move |message| {
            if let Some(owner) = service.upgrade() {
                let mut state = owner.lock().unwrap();
                if state.seen.insert(message.clone()) {
                    drop(state);
                    send(safe(&format!("LSP: {message} · /lsp status for details")));
                }
            }
        }));
        let local = matches!(name, "/lsp" | "/diagnostics" | "/reload-plugins");
        if !local && name.starts_with('/') {
            if self.language.occupied() {
                self.refresh_language_inventory();
            }
            return Ok(false);
        }
        if name == "/diagnostics" {
            let unavailable = match self.language.0.try_lock() {
                Err(_) => Some("LSP initialization pending".to_owned()),
                Ok(state) if state.refreshing => Some("LSP initialization pending".into()),
                Ok(state) if !state.initialized => {
                    Some("LSP not started. Use /lsp status in an interactive session.".to_owned())
                }
                Ok(_) => None,
            };
            if let Some(message) = unavailable {
                ui.local(&message)?;
                return Ok(true);
            }
        }
        let announce =
            ui.interactive() && name != "/diagnostics" && (local || !self.language.0.lock().unwrap().initialized);
        if announce {
            notice(ui, "LSP initialization pending", 8)?;
        }
        let cat = self.refresh_language(false);
        if announce {
            match &cat {
                Ok(_) => notice(ui, "LSP initialization: success", 8)?,
                Err(reason) => notice(ui, &format!("LSP initialization failed: {reason}"), 8)?,
            }
        }
        if name == "/diagnostics" {
            let text = match cat {
                Err(e) => e,
                Ok(_) => {
                    let queue = self.language.0.lock().unwrap().diagnostics.clone();
                    let candidates = queue.lock().unwrap().candidates();
                    let boundary = self.boundary(&self.root);
                    let at = self.place(&boundary);
                    let allowed = Allowed::new(at, &self.cancel, candidates.iter().map(String::as_str))
                        .map_err(|_| "Cannot inspect language diagnostics")?;
                    self.language_notices(ui)?;
                    let output = queue.lock().unwrap().snapshot(|f| allowed.path(f).is_some());
                    output + &self.diagnostic_origin(&boundary)
                }
            };
            ui.local(&text)?;
            return Ok(true);
        }
        if !local {
            if !ui.interactive() {
                return Ok(false);
            }
            let first = {
                let mut state = self.language.0.lock().unwrap();
                !std::mem::replace(&mut state.started, true)
            };
            if first && self.plugin_changes_allowed() {
                if let Ok(cat) = cat {
                    if cat.startup_offer() {
                        notice(
                            ui,
                            "Official language plugin catalog available. Use /lsp catalog to review installation.",
                            7,
                        )?;
                    }
                    for file in self.history.tracked_files() {
                        self.active()?;
                        self.track_language_file(file);
                    }
                }
            }
            self.language_notices(ui)?;
            return Ok(false);
        }
        self.language_action(name, args, cat, ui)
    }

    fn language_action(&mut self, name: &str, args: &str, cat: Result<Catalog>, ui: &mut dyn Ui) -> Result<bool> {
        if !ui.interactive() {
            return Err("/lsp requires an interactive client; use /diagnostics for a snapshot".into());
        }
        let (verb, arg) = args.trim().split_once(char::is_whitespace).unwrap_or((args.trim(), ""));
        let verb = if name == "/reload-plugins" {
            "restart".into()
        } else {
            verb.to_ascii_lowercase()
        };
        let arg = arg.trim();
        let boundary = self.boundary(&self.root);
        let result = match verb.as_str() {
            "status" => self.language_status(),
            "clear" => {
                self.language.close();
                "LSP servers stopped and all session diagnostics cleared.".into()
            }
            "restart" => {
                notice(ui,"LSP restart in progress: stopping existing servers and refreshing plugins",8)?;
                self.refresh_language(true)?;
                let n = self.language.0.lock().unwrap().servers.len();
                if n == 0 {
                    format!("No LSP servers to restart (0 configured).\n{}", self.language_status())
                } else {
                    format!("Reinitialized {n} LSP server(s).\n{}", self.language_status())
                }
            }
            "recommend" => {
                let exts = recommend::scope(self.place(&boundary), arg, &self.cancel)?;
                let cat = cat?;
                let mut rows = candidates(&cat, &self.workspace(&boundary)?, &exts);
                let mut note = String::new();
                if rows.is_empty() && self.plugin_changes_allowed() {
                    let outcome=cat.bootstrap(&boundary,ui,&self.cancel);
                    if let Some(seconds)=outcome.notice_secs {notice(ui,&outcome.message,seconds.into())?;}
                    if outcome.should_retry_lookup(){rows=candidates(&self.refresh_language(false)?,&self.workspace(&boundary)?,&exts);}
                    note=outcome.message;
                }
                format!("{}\n{note}", recommend::render(&exts, &rows))
            }
            "install" | "uninstall" | "configure" if arg.is_empty() => format!("Usage: /lsp {verb} <plugin-id>"),
            "install" | "uninstall" | "configure" | "catalog" => {
                if !self.plugin_changes_allowed() {
                    return Err("Current permissions forbid plugin changes".into());
                }
                let cat = cat?;
                let result = match verb.as_str() {
                    "install" => self.install_language(&cat, arg, ui),
                    "uninstall" => cat.uninstall(arg, ui, &self.cancel, |id| self.retire_plugin(id)),
                    "configure" => cat.configure(arg, ui, &self.cancel),
                    _ => {
                        let outcome=cat.bootstrap(&boundary,ui,&self.cancel);
                        if let Some(seconds)=outcome.notice_secs {notice(ui,&outcome.message,seconds.into())?;}
                        if !outcome.should_retry_lookup(){return ui.local(&safe(&outcome.message)).map(|_|true);}
                        outcome.into_result()
                    },
                };
                self.refresh_after(result)
            }
            "query" => {
                self.language_selection(ui.interactive(),crate::inventory::Surface::Wrapper).ok_or("No eligible language server for this query")?;
                let input: Value = serde_json::from_str(arg).map_err(|_| "Usage: /lsp query <JSON tool input>")?;
                let response = self.lsp_invoke(&input, &uuid::Uuid::new_v4().to_string(), ui)?;
                format!("{}\n{}\n{}",response["heading"].as_str().unwrap_or_default(),response["summary"].as_str().unwrap_or_default(),response["result"].as_str().unwrap_or_default())
            }
            _ => format!(
                "{}{}\n  /lsp configure <plugin-id>\n  /lsp clear (stop servers and clear all session diagnostics)\n  /lsp catalog\n  /lsp query <JSON tool input>\n  /diagnostics",
                if matches!(verb.as_str(), "" | "help") {
                    ""
                } else {
                    "Unknown /lsp command.\n"
                },
                recommend::HELP
            ),
        };
        ui.local(&safe(&result))?;
        Ok(true)
    }
}
