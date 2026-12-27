//! The environment a thread runs with and the provider part of its session settings (env.ts, providers.ts): the
//! proxy's routing for ChatGPT threads, Anthropic's for Claude threads, the tier aliases and the compaction window.

use serde_json::{json, Map, Value};

use super::{nonempty, str_of, win32_join, Env, PlanFs, PARENT_SESSION_MARKERS, ROUTING_ENV};

pub(super) fn claude_env(base: &Env, extra: &Env) -> Env {
    let mut env = Env::new();
    for (key, value) in base {
        if value.is_string() && !PARENT_SESSION_MARKERS.iter().any(|m| m.eq_ignore_ascii_case(key)) {
            env.insert(key.clone(), value.clone());
        }
    }
    for (key, value) in extra {
        env.insert(key.clone(), value.clone());
    }
    env
}

/// A Claude thread runs without the proxy's routing and without a compaction window from Reframe's own environment
/// (a CLAUDE_CODE_AUTO_COMPACT_WINDOW set for the ChatGPT threads), so Claude Code compacts it at its default for the
/// model. A ChatGPT thread's window comes from its session settings ([`provider_settings`]), which override the
/// environment.
pub(super) fn provider_env(mut env: Env, provider: Option<&str>) -> Env {
    if provider != Some("anthropic") {
        return env;
    }
    let keys: Vec<String> = env
        .keys()
        .filter(|k| {
            ROUTING_ENV.iter().any(|r| r.eq_ignore_ascii_case(k))
                || k.eq_ignore_ascii_case("CLAUDE_CODE_AUTO_COMPACT_WINDOW")
        })
        .cloned()
        .collect();
    for key in keys {
        env.shift_remove(&key);
    }
    env.insert("ANTHROPIC_BASE_URL".into(), json!("https://api.anthropic.com"));
    env
}

/// The Claude tier aliases a ChatGPT thread's Claude Code resolves (`opus`, `sonnet`, `haiku`: its subagents, its
/// background calls, the /model picker's custom entry), as the shell found the newest GPT models of each tier
/// (`tierModels`: `{"opus": "gpt-6.2-sol", ...}`, from models.json). Set here so they follow the proxy's model list
/// instead of the ones the user's settings.json was last written with; a tier the shell did not find is left to it.
pub(super) fn tier_env(tiers: Option<&Value>) -> Map<String, Value> {
    let mut env = Map::new();
    let tier = |name: &str| {
        tiers
            .and_then(|t| t.get(name))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
    };
    if let Some(top) = tier("opus") {
        env.insert("ANTHROPIC_DEFAULT_OPUS_MODEL".into(), json!(format!("{top}[1m]")));
        env.insert("ANTHROPIC_CUSTOM_MODEL_OPTION".into(), json!(format!("{top}[1m]")));
        env.insert("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME".into(), json!(model_label(top)));
    }
    if let Some(mid) = tier("sonnet") {
        env.insert("ANTHROPIC_DEFAULT_SONNET_MODEL".into(), json!(format!("{mid}[1m]")));
    }
    if let Some(light) = tier("haiku") {
        env.insert("ANTHROPIC_DEFAULT_HAIKU_MODEL".into(), json!(format!("{light}[1m]")));
        env.insert("ANTHROPIC_SMALL_FAST_MODEL".into(), json!(format!("{light}[1m]")));
    }
    env
}

/// "gpt-6.2-sol" as "GPT-6.2 Sol".
pub(super) fn model_label(id: &str) -> String {
    let mut parts = id.split('-');
    let head = parts.next().unwrap_or("").to_uppercase();
    let version = parts.next().unwrap_or("");
    let rest: Vec<String> = parts
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        })
        .collect();
    let base = if version.is_empty() {
        head
    } else {
        format!("{head}-{version}")
    };
    std::iter::once(base).chain(rest).collect::<Vec<_>>().join(" ")
}

/// Where a ChatGPT thread whose model the Codex catalog does not list compacts, as every thread did before 0.11.0-
/// claudegpt.229 (the model's own window is then left to Claude Code).
pub(super) const FALLBACK_CONTEXT_WINDOW: u64 = 272_000;

/// The proxy's model variants, in any order after the base model. The one list: ModelNames.cs `Variant` has the same
/// words, held to it by ModelNamesTests.
const MODEL_VARIANTS: [&str; 3] = ["-ultrafast", "-fast", "-daybreak"];

/// Whether the proxy runs `model`, by the ids it lists: any of them as -fast too, the other variants only where listed.
pub fn proxy_runs(listed: &[String], model: &str) -> bool {
    let (base, mut variants) = split_variants(model);
    let fast = variants.iter().position(|v| *v == "-fast");
    listed.iter().any(|id| id == model)
        || fast.is_some_and(|at| {
            variants.remove(at);
            listed.iter().any(|id| split_variants(id) == (base, variants.clone()))
        })
}

/// A model id without the variants it ends with, and those variants, the last first.
fn split_variants(model: &str) -> (&str, Vec<&'static str>) {
    let (mut base, mut found) = (model, Vec::new());
    while let Some((rest, variant)) = MODEL_VARIANTS.iter().find_map(|v| Some((base.strip_suffix(*v)?, *v))) {
        base = rest;
        found.push(variant);
    }
    (base, found)
}

/// The Codex catalog slug a ChatGPT thread's model runs on: Claude Code's `[1m]` tag and the proxy's variants
/// stripped, a tier alias (`opus`, `sonnet`, `haiku`) resolved through `tierModels` as Claude Code resolves it.
fn catalog_slug(model: &str, tiers: Option<&Value>) -> String {
    let model = model.trim().to_ascii_lowercase();
    let mut model = model.strip_suffix("[1m]").unwrap_or(&model).to_owned();
    if let Some(tier) = tiers.and_then(|t| t.get(&model)).and_then(Value::as_str) {
        model = tier.trim().to_ascii_lowercase();
    }
    split_variants(&model).0.to_owned()
}

/// A ChatGPT thread's context window: its model's `context_window` in the Codex model catalog
/// (`<CODEX_HOME or USERPROFILE/.codex>/models_cache.json`), the same limit the proxy's Codex backend enforces, so the
/// thread compacts where its model's window ends rather than at one window for every model. None when the catalog
/// does not list the model or cannot be read.
pub(super) fn codex_context_window(fs: &dyn PlanFs, env: &Env, model: &str, tiers: Option<&Value>) -> Option<u64> {
    let model = catalog_slug(model, tiers);
    let var = |name: &str| {
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .and_then(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    };
    let home = match var("CODEX_HOME") {
        Some(home) => home.to_owned(),
        None => win32_join(&[var("USERPROFILE")?, ".codex"]),
    };
    let catalog: Value = serde_json::from_str(&fs.read_file(&win32_join(&[&home, "models_cache.json"]))?).ok()?;
    catalog
        .get("models")?
        .as_array()?
        .iter()
        .find(|m| str_of(m, "slug").is_some_and(|slug| slug.eq_ignore_ascii_case(&model)))?
        .get("context_window")?
        .as_u64()
        .filter(|w| *w > 0)
}

/// The models a Claude thread's `opus` and `sonnet` stand for (its /model, subagents and skills too). The adopted
/// client (2.1.336) still resolves them to the 5.5 models and knows no later ones; Claude Code 2.1.354 moves them to
/// 5.6, so these can go once such a client is adopted. `[1m]` keeps the 1M-token window an unknown id would not get.
const CLAUDE_TIERS: [(&str, &str); 2] = [
    ("ANTHROPIC_DEFAULT_OPUS_MODEL", "claude-opus-5-6[1m]"),
    ("ANTHROPIC_DEFAULT_SONNET_MODEL", "claude-sonnet-5-6[1m]"),
];

/// The session settings for the thread's provider. A ChatGPT thread gets its model's catalog window (`window`) as
/// both the window Claude Code assumes for the model (CLAUDE_CODE_MAX_CONTEXT_TOKENS) and where it compacts
/// (CLAUDE_CODE_AUTO_COMPACT_WINDOW); without one it compacts at [`FALLBACK_CONTEXT_WINDOW`]. The window is the
/// whole session's, its subagents' too (Claude Code has no per-model form of it). A Claude thread is left to Claude
/// Code's own default for its model, with its tier aliases on [`CLAUDE_TIERS`].
pub(super) fn provider_settings(
    provider: Option<&str>,
    tiers: Option<&Value>,
    window: Option<u64>,
) -> Map<String, Value> {
    let mut out = Map::new();
    if provider != Some("anthropic") {
        let mut env = tier_env(tiers);
        if let Some(window) = window {
            env.insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), json!(window.to_string()));
        }
        let compact = window.unwrap_or(FALLBACK_CONTEXT_WINDOW).to_string();
        env.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), json!(compact));
        out.insert("env".into(), Value::Object(env));
        return out;
    }
    let env: Map<String, Value> = ROUTING_ENV
        .iter()
        .map(|k| {
            let v = if *k == "ANTHROPIC_BASE_URL" {
                "https://api.anthropic.com"
            } else {
                CLAUDE_TIERS
                    .iter()
                    .find(|(key, _)| key == k)
                    .map_or("", |(_, model)| model)
            };
            ((*k).to_owned(), json!(v))
        })
        .collect();
    out.insert("env".into(), Value::Object(env));
    out.insert("apiKeyHelper".into(), json!(""));
    out.insert("model".into(), json!("sonnet"));
    out
}

/// Claude Code offers its agent a task list only when started with its tools for one; the chat view shows the list.
pub(super) fn with_task_list(mut settings: Map<String, Value>, input: &Value) -> Map<String, Value> {
    if input.get("taskList").and_then(Value::as_bool) == Some(true) {
        let env = settings.entry("env").or_insert_with(|| json!({}));
        env["CLAUDE_CODE_ENABLE_TODO_TOOLS"] = json!("1");
    }
    settings
}

/// A ChatGPT thread's catalog window, and a warning for the shell's log when its model is named but the catalog does
/// not list it (it then compacts at [`FALLBACK_CONTEXT_WINDOW`]). Claude and Gemini threads: none.
pub(super) fn thread_window(
    fs: &dyn PlanFs,
    env: &Env,
    provider: Option<&str>,
    session: &Value,
    tiers: Option<&Value>,
) -> (Option<u64>, Option<String>) {
    if provider == Some("anthropic") || provider == Some("gemini") {
        return (None, None);
    }
    let Some(model) = session.get("launch").and_then(|l| nonempty(l, "model")) else {
        return (None, None);
    };
    match codex_context_window(fs, env, model, tiers) {
        Some(window) => (Some(window), None),
        None => (
            None,
            Some(format!(
                "the Codex model catalog does not list {model}: it compacts at {FALLBACK_CONTEXT_WINDOW} tokens"
            )),
        ),
    }
}
