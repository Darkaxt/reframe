//! Native plugin catalog shared by language services and subsequent contributions.
//! Source: https://github.com/Twigpine/openclaude/tree/2fb88b8/src/utils/plugins
mod acquire;
mod engine;
pub(crate) mod options;
mod package;
mod store;
use crate::Ui;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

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
    registrations: Value,
    settings: Value,
    policy: Value,
    official_present: bool,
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

fn deps(manifest: &Value) -> Result<Vec<&str>> {
    let Some(list) = manifest.get("dependencies") else {
        return Ok(Vec::new());
    };
    list.as_array()
        .ok_or("Invalid plugin dependencies")?
        .iter()
        .map(|d| {
            d.as_str()
                .or_else(|| d["name"].as_str())
                .ok_or_else(|| "Invalid plugin dependency".into())
        })
        .collect()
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
            registrations,
            settings,
            policy: start.trusted.clone(),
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
        loop {
            let ids: HashSet<_> = self
                .plugins
                .iter()
                .flat_map(|p| [p.id.clone(), p.name.clone()])
                .collect();
            let previous = self.plugins.len();
            self.plugins.retain(|p| {
                let active = deps(&p.manifest).is_ok_and(|list| list.iter().all(|dep| ids.contains(*dep)));
                if !active {
                    self.errors.push(format!("{}: missing or invalid dependency", p.id));
                }
                active
            });
            if self.plugins.len() == previous {
                break;
            }
        }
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
            self.home.join("plugins/data").join(&id)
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

    pub fn configure(&self, id: &str, ui: &mut dyn Ui) -> Result<String> {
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
        if answers.is_null() {
            return Ok("Plugin options unchanged".into());
        }
        let saved = options::values(schema, &p.settings, &p.protected, Some(&answers))?;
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
