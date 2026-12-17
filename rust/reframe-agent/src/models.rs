// Adapted from OpenClaude (https://github.com/Twigpine/openclaude, 2fb88b8f9820f2cb2a3fc3389091feb118ca4e78): providerConfig.ts, modelOptions.ts, effort.ts, and integrations/models/gpt.ts.
use serde_json::{json, Value};

// The OpenClaude Codex compatibility picker uses these wire levels for the
// GPT-5 family except Spark. This is not a live account-entitlement list.
const CODEX_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];

struct Model {
    id: &'static str,
    wire: &'static str,
    default_effort: Option<&'static str>,
    efforts: &'static [&'static str],
    context: Option<u32>,
}

const fn model(
    id: &'static str,
    wire: &'static str,
    default_effort: Option<&'static str>,
    context: Option<u32>,
) -> Model {
    Model {
        id,
        wire,
        default_effort,
        efforts: CODEX_EFFORTS,
        context,
    }
}

const fn without_effort(id: &'static str, wire: &'static str) -> Model {
    Model {
        id,
        wire,
        default_effort: None,
        efforts: &[],
        context: None,
    }
}

const HIGH: Option<&str> = Some("high");
const MEDIUM: Option<&str> = Some("medium");
// OpenClaude documents these as conservative effective Codex input limits.
const CODEX_272K: Option<u32> = Some(272_000);

const MODELS: &[Model] = &[
    model("gpt-5.6-sol", "gpt-5.6-sol", HIGH, CODEX_272K),
    model("gpt-5.6-terra", "gpt-5.6-terra", MEDIUM, CODEX_272K),
    model("gpt-5.6-luna", "gpt-5.6-luna", MEDIUM, CODEX_272K),
    model("gpt-5.5", "gpt-5.5", HIGH, CODEX_272K),
    model("gpt-5.4", "gpt-5.4", HIGH, None),
    model("gpt-5.3-codex", "gpt-5.3-codex", HIGH, None),
    without_effort("gpt-5.3-codex-spark", "gpt-5.3-codex-spark"),
    model("gpt-5.2-codex", "gpt-5.2-codex", HIGH, None),
    model("gpt-5.1-codex-max", "gpt-5.1-codex-max", HIGH, None),
    model("gpt-5.1-codex-mini", "gpt-5.1-codex-mini", None, None),
    model("gpt-5.5-mini", "gpt-5.5-mini", MEDIUM, None),
    model("gpt-5.4-mini", "gpt-5.4-mini", MEDIUM, None),
    model("gpt-5.2", "gpt-5.2", MEDIUM, None),
    model("gpt-5.6", "gpt-5.6-sol", HIGH, CODEX_272K),
    model("codexplan", "gpt-5.6-sol", HIGH, CODEX_272K),
    without_effort("codexspark", "gpt-5.3-codex-spark"),
];

pub(crate) fn context(model: &str) -> Option<u32> {
    MODELS.iter().find(|row| row.wire == model)?.context
}

pub(crate) fn description() -> String {
    let mut text = String::from("Pinned Codex models (not live entitlements):");
    for row in MODELS {
        text.push('\n');
        text.push_str(row.id);
        if row.id != row.wire {
            text.push_str(" → ");
            text.push_str(row.wire);
        }
        if !row.efforts.is_empty() {
            text.push_str(" · ");
            text.push_str(&row.efforts.join("/"));
        }
    }
    text
}

pub fn catalog() -> Value {
    Value::Array(
        MODELS
            .iter()
            .map(|row| {
                json!({
                    "id": row.id,
                    "model": row.wire,
                    "efforts": row.efforts,
                    "context": row.context,
                })
            })
            .collect(),
    )
}

fn strip_context_tag(id: &str) -> &str {
    id.strip_suffix("[1m]").unwrap_or(id).trim()
}

pub fn resolve(id: &str, effort: Option<&str>) -> Result<(String, Option<String>), String> {
    let normalized = id.trim().to_ascii_lowercase();
    let (base, query_effort) = match strip_context_tag(&normalized).split_once('?') {
        None => (strip_context_tag(&normalized), None),
        Some((base, query)) => {
            let level = query
                .strip_prefix("reasoning=")
                .filter(|value| !value.is_empty() && !value.contains(['&', '?', '=']))
                .ok_or_else(|| format!("unsupported Codex model query: {id}"))?;
            (strip_context_tag(base.trim()), Some(level))
        }
    };
    // A pinned picker is not an entitlement list. Preserve explicit newer base IDs
    // (including the independently verified gpt-6.2-sol) without guessing defaults.
    let row = MODELS.iter().find(|row| row.id == base);
    if row.is_none()
        && !(base
            .strip_prefix("gpt-")
            .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
            && base.bytes().all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c))
            && !["-fast", "-ultrafast", "-daybreak", "-low", "-medium", "-high", "-xhigh"]
                .iter()
                .any(|suffix| base.ends_with(suffix)))
    {
        return Err("Expected a direct GPT base ID or Codex alias".into());
    }
    let explicit = effort.or(query_effort).map(|level| level.trim().to_ascii_lowercase());
    let level = match explicit.as_deref() {
        Some("max" | "ultracode") => Some("xhigh"),
        Some(level) => Some(level),
        None => row.and_then(|m| m.default_effort),
    };
    if level.is_some_and(|v| !row.map_or(CODEX_EFFORTS, |m| m.efforts).contains(&v)) {
        return Err(format!("Unsupported reasoning effort for {base}"));
    }
    Ok((row.map_or(base, |m| m.wire).into(), level.map(str::to_owned)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_pinned_aliases_and_defaults() {
        assert_eq!(
            resolve(" CODEXPLAN ", None).unwrap(),
            ("gpt-5.6-sol".into(), Some("high".into()))
        );
        assert_eq!(
            resolve("gpt-5.6", None).unwrap(),
            ("gpt-5.6-sol".into(), Some("high".into()))
        );
        assert_eq!(
            resolve("gpt-5.6-terra", None).unwrap(),
            ("gpt-5.6-terra".into(), Some("medium".into()))
        );
        assert_eq!(
            resolve("codexspark", None).unwrap(),
            ("gpt-5.3-codex-spark".into(), None)
        );
    }

    #[test]
    fn explicit_effort_overrides_query_and_alias_default() {
        assert_eq!(
            resolve("codexplan?reasoning=medium[1M]", None).unwrap().1.as_deref(),
            Some("medium")
        );
        assert_eq!(
            resolve("codexplan[1m]?reasoning=medium", Some(" MAX "))
                .unwrap()
                .1
                .as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            resolve("gpt-5.4", Some("ultracode")).unwrap().1.as_deref(),
            Some("xhigh")
        );
    }

    #[test]
    fn rejects_proxy_variants_and_unsupported_efforts() {
        for model in [
            "gpt-5.6-sol-fast",
            "gpt-5.6-sol-daybreak",
            "gpt-5.6-sol-high",
            "gpt-unknown",
            "gpt-5.6?thinking=enabled",
        ] {
            assert!(resolve(model, None).is_err(), "accepted {model}");
        }
        assert!(resolve("codexspark", Some("high")).is_err());
        assert!(resolve("gpt-5.6", Some("bogus")).is_err());
    }

    #[test]
    fn catalog_matches_resolver_and_exposes_only_known_contexts() {
        let catalog = catalog();
        let rows = catalog.as_array().unwrap();
        let mut ids = std::collections::BTreeSet::new();
        for row in rows {
            let id = row["id"].as_str().unwrap();
            assert!(ids.insert(id));
            assert_eq!(resolve(id, None).unwrap().0.as_str(), row["model"].as_str().unwrap());
            for effort in row["efforts"].as_array().unwrap() {
                let effort = effort.as_str().unwrap();
                assert_eq!(resolve(id, Some(effort)).unwrap().1.as_deref(), Some(effort));
            }
        }
        let plan = rows.iter().find(|row| row["id"] == "codexplan").unwrap();
        assert_eq!(plan["context"], 272_000);
        let spark = rows.iter().find(|row| row["id"] == "codexspark").unwrap();
        assert_eq!(spark["efforts"], json!([]));
        assert!(spark["context"].is_null());
    }
}
