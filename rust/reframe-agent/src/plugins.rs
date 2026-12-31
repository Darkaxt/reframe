//! Native plugin catalog shared by language services and subsequent contributions.
//! Source: https://github.com/Twigpine/openclaude/tree/2fb88b8/src/utils/plugins
mod acquire;
mod deps;
mod engine;
pub(crate) mod options;
mod package;
mod store;
mod worktree_hooks;
use crate::Ui;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
pub(crate) use worktree_hooks::add_worktree_hooks;

type Result<T> = std::result::Result<T, String>;

#[derive(Default, Clone)]
pub(crate) struct Startup {
    pub dirs: Vec<PathBuf>,
    pub bare: bool,
    pub trusted: Value,
    pub settings_origin: Option<(PathBuf, Option<PathBuf>, Value)>,
}

pub(crate) struct Plugin {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    pub data: PathBuf,
    pub manifest: Value,
    pub settings: Value,
    pub protected: Value,
}
impl Plugin {
    pub fn declarations(&self) -> Vec<Result<Value>> {
        let mut maps = Vec::new();
        if let Some(result) = store::optional(&self.root, ".lsp.json").transpose() {
            maps.push(result);
        }
        if let Some(decl) = self.manifest.get("lspServers") {
            let items = decl
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(decl));
            for item in items.iter().take(128) {
                maps.push(match item.as_str() {
                    Some(path) if path.starts_with("./") && path.ends_with(".json") => {
                        store::optional(&self.root, path)
                            .and_then(|v| v.ok_or_else(|| "Missing plugin declaration".into()))
                    }
                    None if item.is_object() => Ok(item.clone()),
                    _ => Err("Expected an inline server map or ./relative.json".into()),
                });
            }
        }
        maps
    }
}

pub(crate) struct Entry {
    pub id: String,
    pub base: PathBuf,
    pub manifest: Value,
    pub official: bool,
}

pub(crate) struct Catalog {
    pub plugins: Vec<Plugin>,
    pub entries: Vec<Entry>,
    pub errors: Vec<String>,
    pub home: PathBuf,
    pub state: Value,
    root: PathBuf,
    start: Startup,
    registrations: Value,
    settings: Value,
    policy: Value,
    market_allowlists: HashMap<String, HashSet<String>>,
    official_present: bool,
}

pub(crate) fn sanitize_plugin_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
fn identity(id: &str) -> Result<(&str, &str)> {
    id.split_once('@')
        .filter(|(name, market)| token(name) && token(market))
        .ok_or_else(|| "Invalid plugin identity".into())
}

fn official(name: &str, source: &Value) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "claude-code-marketplace"
            | "claude-code-plugins"
            | "claude-plugins-official"
            | "anthropic-marketplace"
            | "anthropic-plugins"
            | "agent-skills"
            | "life-sciences"
            | "knowledge-work-plugins"
    ) && source["source"] == "github"
        && source["repo"]
            .as_str()
            .is_some_and(|s| s.starts_with("anthropics/") && !s.contains(".."))
}

fn object(root: &Path, path: &str) -> Result<Value> {
    Ok(store::optional(root, path)?.unwrap_or_else(|| json!({})))
}

impl Catalog {
    pub fn load(home: &Path, root: &Path, start: &Startup) -> Result<Self> {
        let state = store::load(home)?;
        let settings = object(home, "settings.json")?;
        let mut registrations = object(home, "plugins/installed_plugins.json")?;
        if registrations["plugins"].is_null() {
            registrations = json!({"version":2,"plugins":{}});
        }
        let mut cat = Self {
            plugins: vec![],
            entries: vec![],
            errors: vec![],
            home: home.to_owned(),
            state,
            root: root.to_owned(),
            start: start.clone(),
            registrations,
            settings,
            policy: start.trusted.clone(),
            market_allowlists: HashMap::new(),
            official_present: false,
        };
        let mut markets = object(home, "plugins/known_marketplaces.json")?;
        for (name, value) in cat.state["markets"].as_object().unwrap() {
            markets[name] = value.clone();
        }
        for (name, value) in markets.as_object().unwrap().iter().take(64) {
            if let Err(e) = cat.market(name, value) {
                cat.errors.push(format!("Marketplace: {e}"));
            }
        }
        let project = object(root, ".openclaude/settings.json")?;
        let local = object(root, ".openclaude/settings.local.json")?;
        let mut ids = Vec::new();
        for map in [&cat.registrations["plugins"], &cat.state["installed"]] {
            for id in map.as_object().ok_or("Invalid plugin registry")?.keys() {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
        let locked = cat.policy["managedPlugins"].as_object();
        let mut installed = Vec::<(Plugin, bool)>::new();
        for id in ids.iter().take(256) {
            let Ok((name, market)) = identity(id) else {
                cat.errors.push("Invalid plugin identity".into());
                continue;
            };
            if !cat.permits(&markets[market]["source"]) {
                cat.errors.push(format!("{id}: marketplace not allowed"));
                continue;
            }
            let mut enabled = cat.settings["enabledPlugins"][id].as_bool().unwrap_or(false);
            let mut best = None;
            for record in cat.records(id) {
                let scope = record["scope"].as_str().unwrap_or("user");
                let rank = match scope {
                    "managed" => 4,
                    "user" => 1,
                    "project" | "local" if record["projectPath"].as_str().is_some_and(|p| same_root(root, p)) => {
                        if scope == "local" {
                            3
                        } else {
                            2
                        }
                    }
                    _ => continue,
                };
                if best.is_none_or(|(old, _)| rank >= old) {
                    best = Some((rank, record));
                }
            }
            let Some((_, record)) = best else { continue };
            if cat.state["installed"].get(id).is_some() {
                enabled = true;
            }
            for layer in [&project, &local, &cat.policy] {
                if let Some(v) = layer["enabledPlugins"][id].as_bool() {
                    enabled = v;
                }
            }
            if let Some(v) = locked.and_then(|m| m.get(id)).and_then(Value::as_bool) {
                enabled = v;
            }
            let Some(path) = record["installPath"].as_str() else {
                cat.errors.push(format!("{id}: missing installPath"));
                continue;
            };
            let plugin = match cat.open(Path::new(path), Some(id)) {
                Ok(p) => p,
                Err(e) => {
                    cat.errors.push(format!("{id}: {e}"));
                    continue;
                }
            };
            if let Some((prev, prev_enabled)) = installed.iter_mut().find(|(p, _)| p.name == name) {
                if *prev_enabled && enabled {
                    cat.errors.push(format!("Duplicate plugin {name}; using {id}"));
                }
                if !*prev_enabled || enabled {
                    (*prev, *prev_enabled) = (plugin, enabled);
                }
            } else {
                installed.push((plugin, enabled));
            }
        }
        for path in &start.dirs {
            let path = if path.is_absolute() {
                path.clone()
            } else {
                root.join(path)
            };
            match cat.open(&path, None) {
                Ok(p) if locked.is_some_and(|m| m.keys().any(|id| id.split('@').next() == Some(&p.name))) => {
                    cat.errors.push(format!("{} locked by managed settings", p.name))
                }
                Ok(p) => {
                    if let Some(previous) = cat.plugins.iter_mut().find(|old| old.name == p.name) {
                        cat.errors
                            .push(format!("Duplicate inline plugin {}; using last directory", p.name));
                        *previous = p;
                    } else {
                        cat.plugins.push(p);
                    }
                }
                Err(e) => cat.errors.push(format!("Inline plugin: {e}")),
            }
        }
        let inline: HashSet<_> = cat.plugins.iter().map(|p| p.name.clone()).collect();
        cat.plugins.extend(
            installed
                .into_iter()
                .filter(|(p, on)| *on && !inline.contains(&p.name))
                .map(|(p, _)| p),
        );
        cat.resolve_dependencies();
        Ok(cat)
    }

    fn records<'a>(&'a self, id: &str) -> Vec<&'a Value> {
        let mut out = vec![];
        if let Some(data) = self.registrations["plugins"].get(id) {
            for row in data
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(data))
            {
                if self.state["removed"][id] == true && row["scope"].as_str().unwrap_or("user") == "user" {
                    continue;
                }
                out.push(row);
            }
        }
        if let Some(v) = self.state["installed"].get(id) {
            out.push(v);
        }
        out
    }

    pub fn installed(&self, id: &str) -> bool {
        !self.records(id).is_empty()
    }

    fn resolve_dependencies(&mut self) {
        deps::verify_and_demote(&mut self.plugins, &mut self.errors);
    }

    pub(super) fn revalidate_snapshot(&self) -> Result<Self> {
        if let Some((home, explicit, expected)) = self.start.settings_origin.as_ref() {
            let current = crate::settings::Snapshot::load(&self.root, home, explicit.as_deref())
                .map_err(|_| "Cannot revalidate language server settings")?;
            if &current.config != expected {
                return Err("Plugin settings or policy changed; reload and review again".into());
            }
        }
        let fresh = Self::load(&self.home, &self.root, &self.start)?;
        let plugins_same = self.plugins.len() == fresh.plugins.len()
            && self.plugins.iter().zip(&fresh.plugins).all(|(a, b)| {
                a.id == b.id
                    && a.name == b.name
                    && a.root == b.root
                    && a.data == b.data
                    && a.manifest == b.manifest
                    && a.settings == b.settings
                    && a.protected == b.protected
            });
        if fresh.state != self.state
            || fresh.settings != self.settings
            || fresh.registrations != self.registrations
            || fresh.policy != self.policy
            || fresh.market_allowlists != self.market_allowlists
            || !plugins_same
        {
            return Err("Plugin settings or catalog changed; reload and review again".into());
        }
        Ok(fresh)
    }

    fn market(&mut self, name: &str, value: &Value) -> Result<()> {
        if !self.permits(&value["source"]) {
            return Err("Marketplace blocked by policy".into());
        }
        if !token(name) {
            return Err("Invalid marketplace name".into());
        }
        let path = store::local(Path::new(
            value["installLocation"].as_str().ok_or("Missing marketplace path")?,
        ))?;
        let (base, file) = if path.is_file() {
            (
                path.parent().ok_or("Invalid catalog path")?,
                path.file_name()
                    .and_then(|s| s.to_str())
                    .ok_or("Invalid catalog file")?,
            )
        } else {
            (path.as_path(), ".claude-plugin/marketplace.json")
        };
        let data = object(base, file)?;
        if data["name"] != name {
            return Err("Marketplace identity mismatch".into());
        }
        let entries = data["plugins"].as_array().ok_or("Missing marketplace plugins")?;
        let official = official(name, &value["source"]);
        if name == "claude-plugins-official" {
            if !official || value["source"]["repo"] != "anthropics/claude-plugins-official" {
                return Err("Untrusted official marketplace origin".into());
            }
            self.official_present = true;
        }
        if let Some(allow) = data
            .get("allowCrossMarketplaceDependenciesOn")
            .and_then(Value::as_array)
        {
            let set: HashSet<String> = allow
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| token(s))
                .map(str::to_owned)
                .collect();
            if !set.is_empty() {
                self.market_allowlists.insert(name.to_owned(), set);
            }
        }
        for entry in entries {
            if self.entries.len() >= 4096 {
                return Err("Catalog limit exceeded".into());
            }
            if let Some(plugin) = entry["name"].as_str().filter(|s| token(s)) {
                self.entries.push(Entry {
                    id: format!("{plugin}@{name}"),
                    base: base.to_owned(),
                    manifest: entry.clone(),
                    official,
                });
            }
        }
        Ok(())
    }

    fn open(&self, path: &Path, installed: Option<&str>) -> Result<Plugin> {
        let root = store::local(path)?;
        if !root.is_dir() {
            return Err("Plugin is not a directory".into());
        }
        let manifest = match store::optional(&root, ".claude-plugin/plugin.json")? {
            Some(v) => v,
            None => match installed {
                Some(id) => self
                    .entries
                    .iter()
                    .find(|e| e.id == id)
                    .map(|e| e.manifest.clone())
                    .or_else(|| self.state["installed"][id].get("manifest").cloned())
                    .unwrap_or_else(|| json!({"name":id.split('@').next()})),
                None => json!({"name":root.file_name().and_then(|s|s.to_str())}),
            },
        };
        let name = manifest["name"]
            .as_str()
            .filter(|n| token(n))
            .ok_or("Invalid plugin name")?
            .to_owned();
        let id = installed.map(str::to_owned).unwrap_or_else(|| format!("{name}@inline"));
        if identity(&id)?.0 != name {
            return Err("Plugin identity mismatch".into());
        }
        engine::check(&manifest)?;
        let data = if self.state["installed"][&id]["ownedData"] == true {
            self.home.join("plugins/reframe-data").join(&id)
        } else {
            self.home.join("plugins/data").join(sanitize_plugin_id(&id))
        };
        Ok(Plugin {
            settings: self.settings["pluginConfigs"][&id]["options"].clone(),
            protected: self.state["options"][&id].clone(),
            id,
            name,
            root,
            data,
            manifest,
        })
    }

    pub fn configure(&self, id: &str, ui: &mut dyn Ui, cancel: &AtomicBool) -> Result<String> {
        let p = self
            .plugins
            .iter()
            .find(|p| p.id == id || p.name == id)
            .ok_or("No matching enabled plugin")?;
        let schema = &p.manifest["userConfig"];
        let fields = options::fields(schema, &p.settings, &p.protected)?;
        if fields.is_empty() {
            return Ok("No plugin options available".into());
        }
        let answers = ui.lsp_setup(json!({"kind":"options","plugin":p.id,"fields":fields}))?;
        if cancel.load(Ordering::Acquire) {
            return Err("Plugin configuration cancelled".into());
        }
        if answers.is_null() {
            return Ok("Plugin options unchanged".into());
        }
        let fresh = self.revalidate_snapshot()?;
        if !fresh.plugins.iter().any(|cur| cur.id == p.id) {
            return Err("Plugin is no longer enabled; reload and review again".into());
        }
        let saved = options::values(schema, &p.settings, &p.protected, Some(&answers))?;
        if cancel.load(Ordering::Acquire) {
            return Err("Plugin configuration cancelled".into());
        }
        store::update(&self.home, &self.state, |s| s["options"][&p.id] = saved)?;
        Ok(format!("Saved options for {}", p.id))
    }

    pub fn preferences(&self, change: impl FnOnce(&mut Value)) -> Result<()> {
        store::update(&self.home, &self.state, |s| change(&mut s["preferences"]))
    }
}

fn same_root(root: &Path, path: &str) -> bool {
    root.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/")
        .to_lowercase()
        == path.trim_start_matches(r"\\?\").replace('\\', "/").to_lowercase()
}
