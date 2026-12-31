//! Explicit, opt-in worktree hook loading from trusted plugins.
//! Catalog presence or LSP activation alone never grants worktree hook execution.
use super::{store, Catalog, Plugin, Result, Startup};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

const WORKTREE_EVENTS: [&str; 2] = ["WorktreeCreate", "WorktreeRemove"];

pub(crate) fn add_worktree_hooks(config: &mut Value, home: &Path, launch_root: &Path, start: &Startup) -> Result<()> {
    if config
        .get("allowManagedHooksOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Ok(());
    }
    let activated = activated_plugin_ids(config, &start.trusted)?;
    if activated.is_empty() {
        return Ok(());
    }
    let catalog = Catalog::load(home, launch_root, start)?;
    merge_activated_plugins(config, &activated, &catalog.plugins)
}

fn activated_plugin_ids(config: &Value, trusted: &Value) -> Result<Vec<String>> {
    let source = config
        .get("worktreeHookPlugins")
        .or_else(|| trusted.get("worktreeHookPlugins"));
    let Some(raw) = source else {
        return Ok(Vec::new());
    };
    let items = raw
        .as_array()
        .ok_or_else(|| "expected worktreeHookPlugins array of plugin IDs".to_owned())?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let id = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.contains('\0'))
            .ok_or_else(|| "expected non-empty plugin ID string in worktreeHookPlugins".to_owned())?;
        if seen.insert(id.to_owned()) {
            out.push(id.to_owned());
        }
    }
    Ok(out)
}

fn merge_activated_plugins(config: &mut Value, activated: &[String], plugins: &[Plugin]) -> Result<()> {
    let mut additions: Vec<(String, Value)> = Vec::new();
    for id in activated {
        let plugin = plugins
            .iter()
            .find(|p| p.id == *id)
            .ok_or_else(|| format!("Activated worktree hook plugin `{id}` is not installed or trusted"))?;
        let plugin_root = plugin.root.to_string_lossy().into_owned();
        for doc in hook_documents(plugin)? {
            collect_worktree_groups(id, &plugin_root, &doc, &mut additions)?;
        }
    }
    if additions.is_empty() {
        return Ok(());
    }
    if config.is_null() {
        *config = json!({});
    }
    let root = config
        .as_object_mut()
        .ok_or_else(|| "expected extension configuration object".to_owned())?;
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "expected hooks object".to_owned())?;
    for (event, group) in additions {
        let list = hooks
            .entry(event)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| "expected hook groups array".to_owned())?;
        list.push(group);
    }
    Ok(())
}

fn normalized_doc_key(root: &Path, relative: &str) -> String {
    let candidate = root.join(relative);
    if let Ok(canon) = candidate.canonicalize() {
        return canon.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    }
    let rel = relative
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_ascii_lowercase();
    let base = root
        .canonicalize()
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    format!("{base}/{rel}")
}

fn hook_documents(plugin: &Plugin) -> Result<Vec<Value>> {
    let mut docs = Vec::new();
    let mut seen_paths = BTreeSet::new();
    if let Some(doc) = store::optional(&plugin.root, "hooks/hooks.json")? {
        seen_paths.insert(normalized_doc_key(&plugin.root, "hooks/hooks.json"));
        docs.push(doc);
    }
    if let Some(decl) = plugin.manifest.get("hooks") {
        match decl {
            Value::String(path) if path.starts_with("./") && path.ends_with(".json") => {
                let key = normalized_doc_key(&plugin.root, path);
                if seen_paths.insert(key) {
                    let doc = store::optional(&plugin.root, path)?
                        .ok_or_else(|| format!("Missing plugin hook declaration `{path}`"))?;
                    docs.push(doc);
                }
            }
            Value::Object(_) => docs.push(decl.clone()),
            _ => return Err("Expected plugin hooks object or ./relative.json path".into()),
        }
    }
    Ok(docs)
}

fn collect_worktree_groups(
    plugin_id: &str,
    plugin_root: &str,
    doc: &Value,
    out: &mut Vec<(String, Value)>,
) -> Result<()> {
    let events = doc.get("hooks").unwrap_or(doc);
    let Some(map) = events.as_object() else {
        return Err(format!("Expected hooks object in plugin `{plugin_id}`"));
    };
    for event in WORKTREE_EVENTS {
        let Some(raw_groups) = map.get(event) else {
            continue;
        };
        let groups = raw_groups
            .as_array()
            .ok_or_else(|| format!("Expected `{event}` hook groups array in plugin `{plugin_id}`"))?;
        for group in groups {
            let mut obj = group
                .as_object()
                .cloned()
                .ok_or_else(|| format!("Expected `{event}` hook group object in plugin `{plugin_id}`"))?;
            let entries = obj
                .get("hooks")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("Expected nested hooks array in plugin `{plugin_id}`"))?;
            for entry in entries {
                let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
                if !matches!(kind, "command" | "http") {
                    return Err(format!(
                        "Unsupported worktree hook adapter type `{kind}` in plugin `{plugin_id}`"
                    ));
                }
            }
            obj.insert("pluginRoot".into(), json!(plugin_root));
            out.push((event.to_owned(), Value::Object(obj)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample_plugin(id: &str, manifest: Value) -> Plugin {
        Plugin {
            id: id.to_owned(),
            name: id.to_owned(),
            root: PathBuf::from("D:/plugins/sample"),
            data: PathBuf::from("D:/plugins/data"),
            manifest,
            settings: json!({}),
            protected: json!({}),
        }
    }

    #[test]
    fn no_activation_adds_nothing_even_when_plugins_exist() {
        let mut config = json!({});
        let ids = activated_plugin_ids(&config, &json!({})).expect("no activation");
        assert!(ids.is_empty());
        let plugin = sample_plugin(
            "wt@official",
            json!({
                "hooks": {
                    "WorktreeCreate": [{ "hooks": [{ "type": "command", "command": "echo hi" }] }]
                }
            }),
        );
        merge_activated_plugins(&mut config, &ids, &[plugin]).expect("merge empty");
        assert!(config.get("hooks").is_none());
    }

    #[test]
    fn explicit_activation_merges_provenance_tagged_worktree_groups() {
        let mut config = json!({
            "worktreeHookPlugins": ["wt@official"]
        });
        let ids = activated_plugin_ids(&config, &json!({})).expect("activated");
        let plugin = sample_plugin(
            "wt@official",
            json!({
                "hooks": {
                    "WorktreeCreate": [{ "hooks": [{ "type": "command", "command": "create.sh" }] }],
                    "WorktreeRemove": [{ "hooks": [{ "type": "http", "url": "https://hooks.example.test/rm" }] }],
                    "PreToolUse": [{ "hooks": [{ "type": "command", "command": "ignored.sh" }] }]
                }
            }),
        );
        merge_activated_plugins(&mut config, &ids, &[plugin]).expect("merge");
        let create = config["hooks"]["WorktreeCreate"].as_array().expect("create groups");
        assert_eq!(create.len(), 1);
        assert_eq!(create[0]["pluginRoot"], "D:/plugins/sample");
        let remove = config["hooks"]["WorktreeRemove"].as_array().expect("remove groups");
        assert_eq!(remove.len(), 1);
        assert_eq!(remove[0]["pluginRoot"], "D:/plugins/sample");
        assert!(config["hooks"].get("PreToolUse").is_none());
    }

    #[test]
    fn unsupported_adapter_type_and_missing_plugin_are_refused() {
        let mut config = json!({ "worktreeHookPlugins": ["wt@official"] });
        let ids = activated_plugin_ids(&config, &json!({})).expect("activated");
        assert!(merge_activated_plugins(&mut config, &ids, &[]).is_err());

        let bad_plugin = sample_plugin(
            "wt@official",
            json!({
                "hooks": {
                    "WorktreeCreate": [{ "hooks": [{ "type": "prompt", "prompt": "create" }] }]
                }
            }),
        );
        let err = merge_activated_plugins(&mut config, &ids, &[bad_plugin]).expect_err("unsupported adapter must fail");
        assert!(err.contains("Unsupported worktree hook adapter type"));
    }

    #[test]
    fn normalized_doc_key_deduplicates_default_and_manifest_hooks_json_across_case_and_separators() {
        let root = Path::new("D:/Plugins/Sample");
        let default_key = normalized_doc_key(root, "hooks/hooks.json");
        assert_eq!(default_key, normalized_doc_key(root, "./hooks/hooks.json"));
        assert_eq!(default_key, normalized_doc_key(root, "./Hooks\\hooks.json"));
        assert_ne!(default_key, normalized_doc_key(root, "./hooks/other.json"));
    }
}
