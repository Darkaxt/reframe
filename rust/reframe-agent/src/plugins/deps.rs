//! Shared marketplace-qualified dependency graph for install, repair, and activation.
//! Source: https://github.com/Twigpine/openclaude/tree/2fb88b8/src/utils/plugins/dependencyResolver.ts
use super::{identity, token, Entry, Plugin, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const INLINE_MARKETPLACE: &str = "inline";

/// Parse a dependency reference from a plugin manifest (`DependencyRefSchema`).
/// Accepts `"name"`, `"name@market"`, `"name@^1.0.0"`, `"name@market@^1.0.0"`,
/// or `{"name": "...", "marketplace": "..."}`.
pub(super) fn parse_dep_ref(value: &Value) -> Result<String> {
    if let Some(raw) = value.as_str() {
        let stripped = match raw.rsplit_once("@^") {
            Some((prefix, suffix)) if !suffix.contains('@') => prefix,
            _ => raw,
        };
        if let Some((name, market)) = stripped.split_once('@') {
            if token(name) && token(market) {
                return Ok(format!("{name}@{market}"));
            }
        } else if token(stripped) {
            return Ok(stripped.to_owned());
        }
        return Err("Invalid plugin dependency".into());
    }
    if let Some(obj) = value.as_object() {
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| token(s))
            .ok_or_else(|| "Invalid plugin dependency".to_string())?;
        return match obj.get("marketplace") {
            None | Some(Value::Null) => Ok(name.to_owned()),
            Some(v) => {
                let market = v
                    .as_str()
                    .filter(|s| token(s))
                    .ok_or_else(|| "Invalid plugin dependency".to_string())?;
                Ok(format!("{name}@{market}"))
            }
        };
    }
    Err("Invalid plugin dependency".into())
}

pub(super) fn deps(manifest: &Value) -> Result<Vec<String>> {
    let Some(list) = manifest.get("dependencies") else {
        return Ok(Vec::new());
    };
    list.as_array()
        .ok_or("Invalid plugin dependencies")?
        .iter()
        .map(parse_dep_ref)
        .collect()
}

/// Qualify a dependency reference against its declaring plugin's marketplace.
/// Bare deps from `@inline` plugins remain bare and match by name only.
pub(super) fn qualify(dep: &str, declaring_id: &str) -> String {
    if dep.contains('@') {
        return dep.to_owned();
    }
    match declaring_id.split_once('@') {
        Some((_, mkt)) if !mkt.is_empty() && mkt != INLINE_MARKETPLACE => format!("{dep}@{mkt}"),
        _ => dep.to_owned(),
    }
}

/// Load-time fixed-point check: demote plugins with invalid or unsatisfied dependencies.
pub(super) fn verify_and_demote(plugins: &mut Vec<Plugin>, errors: &mut Vec<String>) {
    let mut enabled: HashSet<String> = plugins.iter().map(|p| p.id.clone()).collect();
    let mut enabled_by_name: HashMap<String, usize> = HashMap::new();
    for p in plugins.iter() {
        *enabled_by_name.entry(p.name.clone()).or_insert(0) += 1;
    }
    loop {
        let mut changed = false;
        for p in plugins.iter() {
            if !enabled.contains(&p.id) {
                continue;
            }
            let list = match deps(&p.manifest) {
                Ok(list) => list,
                Err(_) => {
                    demote_one(p, &mut enabled, &mut enabled_by_name);
                    errors.push(format!("{}: missing or invalid dependency", p.id));
                    changed = true;
                    continue;
                }
            };
            let unsatisfied = list.into_iter().find_map(|raw| {
                let q = qualify(&raw, &p.id);
                let ok = if q.contains('@') {
                    enabled.contains(&q)
                } else {
                    enabled_by_name.get(&q).copied().unwrap_or(0) > 0
                };
                (!ok).then_some(q)
            });
            if let Some(missing) = unsatisfied {
                demote_one(p, &mut enabled, &mut enabled_by_name);
                errors.push(format!("{}: missing or invalid dependency {missing}", p.id));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    plugins.retain(|p| enabled.contains(&p.id));
}

fn demote_one(p: &Plugin, enabled: &mut HashSet<String>, enabled_by_name: &mut HashMap<String, usize>) {
    enabled.remove(&p.id);
    if let Some(count) = enabled_by_name.get_mut(&p.name) {
        if *count <= 1 {
            enabled_by_name.remove(&p.name);
        } else {
            *count -= 1;
        }
    }
}

/// Install/repair DFS walk returning the ordered closure to acquire/materialize.
/// Already-enabled dependencies are skipped; the requested root is never skipped.
/// Cross-marketplace dependencies require the root marketplace's allowlist unless already enabled.
pub(super) fn resolve_closure<'a>(
    root_query: &str,
    entries: &'a [Entry],
    market_allowlists: &HashMap<String, HashSet<String>>,
    already_enabled: &HashSet<String>,
    policy: &Value,
) -> Result<Vec<&'a Entry>> {
    let root = entries
        .iter()
        .find(|e| e.id == root_query || e.id.split('@').next() == Some(root_query))
        .ok_or("Plugin not found in configured marketplaces")?;
    let (_, root_market) = identity(&root.id)?;
    let allowed_cross = market_allowlists.get(root_market);
    let mut pending = HashSet::new();
    let mut visited = HashSet::new();
    let mut order = Vec::new();
    walk(
        root,
        &root.id,
        root_market,
        allowed_cross,
        entries,
        already_enabled,
        policy,
        &mut pending,
        &mut visited,
        &mut order,
    )?;
    Ok(order)
}

#[allow(clippy::too_many_arguments)]
fn walk<'a>(
    entry: &'a Entry,
    root_id: &str,
    root_market: &str,
    allowed_cross: Option<&HashSet<String>>,
    entries: &'a [Entry],
    already_enabled: &HashSet<String>,
    policy: &Value,
    pending: &mut HashSet<String>,
    visited: &mut HashSet<String>,
    order: &mut Vec<&'a Entry>,
) -> Result<()> {
    if policy["managedPlugins"][&entry.id] == false {
        return Err(format!("{} disabled by policy", entry.id));
    }
    if pending.contains(&entry.id) {
        return Err("Plugin dependency cycle or limit".into());
    }
    if entry.id != root_id && already_enabled.contains(&entry.id) {
        return Ok(());
    }
    if visited.contains(&entry.id) {
        return Ok(());
    }
    if pending.len() >= 32 || order.len() >= 64 || !pending.insert(entry.id.clone()) {
        return Err("Plugin dependency cycle or limit".into());
    }
    for raw_dep in deps(&entry.manifest)? {
        let qualified = qualify(&raw_dep, &entry.id);
        if pending.contains(&qualified) {
            return Err("Plugin dependency cycle or limit".into());
        }
        if qualified != root_id && already_enabled.contains(&qualified) {
            continue;
        }
        let (_, dep_market) = identity(&qualified)?;
        if dep_market != root_market && !allowed_cross.is_some_and(|set| set.contains(dep_market)) {
            return Err(format!(
                "Cross-marketplace dependency {qualified} (required by {}) is not allowed by {root_market}",
                entry.id
            ));
        }
        let dep_entry = entries
            .iter()
            .find(|e| e.id == qualified)
            .ok_or_else(|| format!("Dependency {qualified} not found in configured marketplaces"))?;
        walk(
            dep_entry,
            root_id,
            root_market,
            allowed_cross,
            entries,
            already_enabled,
            policy,
            pending,
            visited,
            order,
        )?;
    }
    pending.remove(&entry.id);
    visited.insert(entry.id.clone());
    order.push(entry);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_string_object_and_versioned_dependency_refs() {
        assert_eq!(parse_dep_ref(&json!("base")).unwrap(), "base");
        assert_eq!(parse_dep_ref(&json!("base@market-a")).unwrap(), "base@market-a");
        assert_eq!(parse_dep_ref(&json!("base@^1.2.3")).unwrap(), "base");
        assert_eq!(parse_dep_ref(&json!("base@market-a@^1.2.3")).unwrap(), "base@market-a");
        assert_eq!(parse_dep_ref(&json!({"name": "base"})).unwrap(), "base");
        assert_eq!(
            parse_dep_ref(&json!({"name": "base", "marketplace": "market-b"})).unwrap(),
            "base@market-b"
        );
        assert!(parse_dep_ref(&json!({"marketplace": "market-b"})).is_err());
        assert!(parse_dep_ref(&json!("../escape")).is_err());
    }

    #[test]
    fn qualify_inherits_market_except_inline() {
        assert_eq!(qualify("base", "app@market-a"), "base@market-a");
        assert_eq!(qualify("base@market-b", "app@market-a"), "base@market-b");
        assert_eq!(qualify("base", "app@inline"), "base");
        assert_eq!(qualify("base@market-b", "app@inline"), "base@market-b");
    }

    #[test]
    fn enabled_root_cycle_cannot_shortcut() {
        let entries = vec![
            Entry {
                id: "a@m".into(),
                base: std::path::PathBuf::from("C:/mkt"),
                manifest: json!({"name": "a", "dependencies": ["b"]}),
                official: false,
            },
            Entry {
                id: "b@m".into(),
                base: std::path::PathBuf::from("C:/mkt"),
                manifest: json!({"name": "b", "dependencies": ["a"]}),
                official: false,
            },
            Entry {
                id: "self@m".into(),
                base: std::path::PathBuf::from("C:/mkt"),
                manifest: json!({"name": "self", "dependencies": ["self"]}),
                official: false,
            },
        ];
        let mut enabled = HashSet::new();
        enabled.insert("a@m".into());
        enabled.insert("self@m".into());
        let allow = HashMap::new();
        let policy = json!({});
        assert!(resolve_closure("a@m", &entries, &allow, &enabled, &policy).is_err());
        assert!(resolve_closure("self@m", &entries, &allow, &enabled, &policy).is_err());
    }
}
