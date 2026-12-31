//! Language declarations from enabled plugins. OpenClaude 2fb88b8 utils/plugins/lspPluginIntegration.ts.
use super::{document, server::Spec};
use crate::{
    files,
    plugins::{options, Catalog, Plugin},
    process,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
type Result<T> = std::result::Result<T, String>;

pub(super) fn resolve(programs: &process::Workspace, command: &str) -> Result<(PathBuf, Vec<String>)> {
    if command.is_empty() || command.chars().any(char::is_control) || command.starts_with(['\\', '/']) {
        return Err("Invalid language server executable".into());
    }
    if let Ok(exe) = programs.find(command) {
        document::plain(&exe)?;
        return Ok((exe, Vec::new()));
    }
    if !command.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) {
        return Err("Expected an existing local executable or bare program name".into());
    }
    shim(command, programs.folders(), || programs.find("node"))
}

fn shim(
    command: &str,
    folders: Vec<PathBuf>,
    node: impl FnOnce() -> Result<PathBuf>,
) -> Result<(PathBuf, Vec<String>)> {
    for folder in folders {
        if !folder.join(format!("{command}.cmd")).is_file() {
            continue;
        }
        let package = match command {
            "typescript-language-server" => "typescript-language-server",
            "pyright-langserver" => "pyright",
            "vscode-json-language-server" | "vscode-html-language-server" | "vscode-css-language-server" => {
                "vscode-langservers-extracted"
            }
            "bash-language-server" => "bash-language-server",
            "vue-language-server" => "@vue/language-server",
            "yaml-language-server" => "yaml-language-server",
            _ => {
                return Err(
                    "Command shim present but unsupported; configure a direct .exe and literal arguments".into(),
                )
            }
        };
        let dir = files::existing(&folder, Path::new(&format!("node_modules/{package}")))?;
        let metadata = files::existing(&dir, Path::new("package.json"))?;
        let manifest: Value = serde_json::from_slice(&files::bytes(&metadata, 128 * 1024)?)
            .map_err(|_| "Invalid language-server package")?;
        if manifest["name"] != package {
            return Err("Unexpected language-server package".into());
        }
        let relative = manifest["bin"][command]
            .as_str()
            .or_else(|| manifest["bin"].as_str())
            .ok_or("Missing package entry point")?;
        let entry = files::existing(&dir, Path::new(relative))?;
        if !entry.is_file() || !matches!(entry.extension().and_then(|e| e.to_str()), Some("js" | "mjs" | "cjs")) {
            return Err("Unsupported package entry point".into());
        }
        let runtime = node().map_err(|_| "Package present but node.exe unavailable")?;
        return Ok((runtime, vec![document::plain(&entry)?.to_owned()]));
    }
    Err("Language server binary not installed".into())
}

fn integer(v: &Value, key: &str, default: u64) -> Result<u64> {
    v.get(key).map_or(Ok(default), |n| {
        n.as_u64().ok_or_else(|| format!("Expected nonnegative integer {key}"))
    })
}

fn languages(v: &Value) -> Result<Vec<(String, String)>> {
    let m = v["extensionToLanguage"]
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or("Missing extensionToLanguage")?;
    m.iter()
        .map(|(key, value)| {
            if !key.starts_with('.') || key.len() < 2 || key.chars().any(char::is_control) {
                return Err("Invalid file extension".into());
            }
            let lang = value.as_str().filter(|s| !s.is_empty()).ok_or("Empty language ID")?;
            Ok((key.to_lowercase(), lang.to_owned()))
        })
        .collect()
}

fn validate(v: &Value) -> Result<()> {
    const FIELDS: &[&str] = &[
        "command",
        "args",
        "extensionToLanguage",
        "transport",
        "env",
        "initializationOptions",
        "settings",
        "workspaceFolder",
        "startupTimeout",
        "shutdownTimeout",
        "restartOnCrash",
        "maxRestarts",
    ];
    if v.as_object()
        .is_none_or(|o| o.keys().any(|k| !FIELDS.contains(&k.as_str())))
    {
        return Err("Invalid language server field".into());
    }
    let command = v["command"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Expected a command")?;
    if command.contains(' ') && !Path::new(command).is_absolute() {
        return Err("Use the args array for command arguments".into());
    }
    if v.get("args").is_some_and(|a| {
        a.as_array()
            .is_none_or(|list| list.iter().any(|s| s.as_str().is_none_or(str::is_empty)))
    }) {
        return Err("Invalid language server arguments".into());
    }
    if v.get("transport").is_some_and(|t| t != "stdio" && t != "socket")
        || v.get("workspaceFolder").is_some_and(|w| !w.is_string())
    {
        return Err("Invalid transport or workspace".into());
    }
    if v.get("env").is_some_and(|env| {
        env.as_object().is_none_or(|o| {
            o.iter()
                .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || !v.is_string())
        })
    }) {
        return Err("Invalid server environment".into());
    }
    if v.get("restartOnCrash").is_some() || v.get("shutdownTimeout").is_some() {
        return Err("restartOnCrash and shutdownTimeout are unsupported".into());
    }
    if integer(v, "startupTimeout", 30000)? == 0 {
        return Err("startupTimeout must be positive".into());
    }
    integer(v, "maxRestarts", 3)?;
    languages(v)?;
    Ok(())
}

fn spec(
    root: &Path,
    programs: &process::Workspace,
    plugin: &Plugin,
    name: &str,
    v: &Value,
    warnings: &mut Vec<String>,
) -> Result<Spec> {
    if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
        return Err("Invalid server name".into());
    }
    let schema = &plugin.manifest["userConfig"];
    let values = if schema.is_null() {
        Value::Null
    } else {
        options::values(schema, &plugin.settings, &plugin.protected, None)?
    };
    let dir = document::plain(&plugin.root)?;
    let data = document::plain(&plugin.data)?;
    let mut missing = Vec::new();
    // A cached declaration is not permission to read arbitrary credentials from the host.
    let environment = |key: &str| match key.to_ascii_uppercase().as_str() {
        "SYSTEMROOT" | "WINDIR" | "USERPROFILE" | "LOCALAPPDATA" | "APPDATA" | "PROGRAMFILES" | "PROGRAMDATA"
        | "TEMP" | "TMP" | "JAVA_HOME" | "GOROOT" | "CARGO_HOME" | "RUSTUP_HOME" | "DOTNET_ROOT" => {
            std::env::var(key).ok()
        }
        _ => None,
    };
    let mut expand = |s: &str| options::expand(s, dir, data, &values, environment, &mut missing);
    let raw = v["command"].as_str().unwrap();
    let folder = v["workspaceFolder"].as_str().unwrap_or(".");
    if schema.as_object().is_some_and(|fields| {
        fields.iter().any(|(key, spec)| {
            let marker = format!("${{user_config.{key}}}");
            spec["sensitive"] == true && (raw.contains(&marker) || folder.contains(&marker))
        })
    }) {
        return Err("Sensitive options cannot be used in a displayed path".into());
    }
    let command = expand(raw)?;
    let (exe, mut args) = resolve(programs, &command)?;
    let mut shown = args.clone();
    for arg in v["args"].as_array().into_iter().flatten() {
        let template = arg.as_str().unwrap();
        args.push(expand(template)?);
        shown.push(if template.contains("${") {
            "[substitution]".to_owned()
        } else {
            template.to_owned()
        });
    }
    let cwd = document::resolve(
        root,
        &expand(v["workspaceFolder"].as_str().filter(|s| !s.is_empty()).unwrap_or("."))?,
    )?;
    if !cwd.is_dir() {
        return Err("Invalid language server directory".into());
    }
    let mut env = vec![
        ("CLAUDE_PLUGIN_ROOT".to_owned(), dir.to_owned()),
        ("CLAUDE_PLUGIN_DATA".to_owned(), data.to_owned()),
    ];
    for (key, value) in v["env"].as_object().into_iter().flatten() {
        if env.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)) {
            return Err("Duplicate or reserved server environment name".into());
        }
        env.push((key.clone(), expand(value.as_str().unwrap())?));
    }
    if !missing.is_empty() {
        warnings.push(format!("Missing environment names: {}", missing.join(", ")));
    }
    let scoped = format!("plugin:{}:{name}", plugin.name);
    let display = json!({"server":scoped,"source":plugin.id,"plugin":dir,"executable":document::plain(&exe)?,"arguments":shown,"workspace":document::plain(&cwd)?,"environmentNames":env.iter().map(|(k,_)|k).collect::<Vec<_>>(),"transport":"stdio","requestedTransport":v["transport"],"settingsUnused":v.get("settings").is_some(),"trust":"Runs as your user, not sandboxed. The indexer may read the project and run project code."});
    Ok(Spec {
        name: scoped,
        source: plugin.id.clone(),
        root: root.to_owned(),
        programs: programs.clone(),
        cwd,
        exe,
        args,
        env,
        languages: languages(v)?,
        options: if v["initializationOptions"].is_null() {
            json!({})
        } else {
            v["initializationOptions"].clone()
        },
        timeout: Duration::from_millis(integer(v, "startupTimeout", 30000)?),
        restarts: integer(v, "maxRestarts", 3)?,
        display,
    })
}

// Discovery is read-only. Create only the approved source's data directory, one checked component at a time.
pub(super) fn provision(home: &Path, data: &Path) -> Result<()> {
    let home = Path::new(document::plain(home)?);
    let rel = data
        .strip_prefix(home)
        .map_err(|_| "Plugin data outside configuration home")?;
    if rel.components().count() != 3 || !(rel.starts_with("plugins/data") || rel.starts_with("plugins/reframe-data")) {
        return Err("Invalid plugin data directory".into());
    }
    let base = home.ancestors().last().ok_or("Missing local drive")?;
    let mut path = base.to_owned();
    for component in data
        .strip_prefix(base)
        .map_err(|_| "Invalid plugin drive")?
        .components()
    {
        let std::path::Component::Normal(name) = component else {
            return Err("Invalid plugin path".into());
        };
        if !files::normal_component(name) {
            return Err("Invalid plugin path component".into());
        }
        path.push(name);
        if path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            match std::fs::create_dir(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err("Cannot create plugin data directory".into()),
            }
        }
        if !files::existing(base, &path)?.is_dir() {
            return Err("Invalid plugin data directory".into());
        }
    }
    Ok(())
}

pub(super) fn collect(root: &Path, programs: &process::Workspace, cat: &Catalog) -> (Vec<Spec>, Vec<String>) {
    let mut specs = Vec::<Spec>::new();
    let mut errors = cat.errors.clone();
    for plugin in &cat.plugins {
        let mut declarations = serde_json::Map::new();
        for map in plugin.declarations() {
            match map {
                Ok(Value::Object(m)) => {
                    for (name, value) in m {
                        match validate(&value) {
                            Ok(()) => {
                                declarations.insert(name, value);
                            }
                            Err(e) => errors.push(format!("{}: {e}", plugin.id)),
                        }
                    }
                }
                Err(e) => errors.push(format!("{}: {e}", plugin.id)),
                _ => errors.push(format!("{}: invalid server map", plugin.id)),
            }
        }
        for (name, value) in declarations {
            if specs.len() + errors.len() >= 256 {
                errors.push("Language server catalog limit reached".into());
                return (specs, errors);
            }
            match spec(root, programs, plugin, &name, &value, &mut errors) {
                Ok(s) => {
                    if let Some(old) = specs.iter_mut().find(|old| old.name == s.name) {
                        *old = s;
                    } else {
                        specs.push(s);
                    }
                }
                Err(e) => errors.push(format!("{}: {e}", plugin.id)),
            }
        }
    }
    (specs, errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn npm_shim_requires_known_package_entry_and_runtime_without_execution() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("with spaces");
        let pkg = bin.join("node_modules/pyright");
        fs::create_dir_all(&pkg).unwrap();
        for name in ["other.cmd", "pyright-langserver.cmd"] {
            fs::write(bin.join(name), "not a script").unwrap();
        }
        assert!(shim("other", vec![bin.clone()], || panic!()).is_err());
        let resolve = |node| shim("pyright-langserver", vec![bin.clone()], || node);
        assert!(resolve(Ok(bin.join("node.exe"))).is_err());
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"pyright","bin":{"pyright-langserver":"./entry file.js"}}"#,
        )
        .unwrap();
        fs::write(pkg.join("entry file.js"), "not executable").unwrap();
        assert!(resolve(Err("missing".into())).unwrap_err().contains("node.exe"));
        let runtime = bin.join("node.exe");
        let (exe, args) = resolve(Ok(runtime.clone())).unwrap();
        assert_eq!(exe, runtime);
        assert_eq!(args.len(), 1);
        assert!(args[0].ends_with("entry file.js"));
    }
}
