//! Local-only /search controls adapted from OpenClaude src/commands/search @ 2fb88b8.
use super::*;
use route::{key_name, MODES};

const HELP:&str="/search — choose backend · /search status · /search MODE · /search test [query]\n/search key [MODE] · /search remove-key [MODE] (default exa). Never type keys on the command line.\n/search budget GEMINI_REQUESTS BRAVE_REQUESTS — monthly ceilings, zero disables. Gemini may cost money; configure provider spending controls first.\n/search grant — confirm a dedicated promotional-only Brave account for at most 24 hours. Custom search is configured through WEB_SEARCH_PROVIDER=custom.";
const CANCEL: &str = "Search settings unchanged.";
const WARN: &str = "Ignored inline text. If it was a key, rotate it and enter a new one in the hidden field.";

fn mode(s: &str) -> Option<&'static str> {
    match s.to_ascii_lowercase().as_str() {
        "builtin" | "built-in" => Some("native"),
        "duckduckgo" => Some("ddg"),
        s => MODES.iter().copied().find(|m| *m == s),
    }
}
fn keyed(name: &str) -> bool {
    !matches!(name, "auto" | "native" | "ddg" | "aimlapi")
}
fn label(c: &Config, name: &str) -> String {
    let self_hosted = name == "firecrawl" && c.firecrawl_base().is_ok_and(|(_, private)| private);
    let summary = match name {
        "firecrawl" if self_hosted => "Self-hosted, keyless only",
        "auto" => "Recommended: built-in, else configured providers and free fallbacks",
        "native" => "Current model provider only",
        "ddg" => "DuckDuckGo — keyless, rate limited",
        "gemini" => "Google grounding → confirmed free Brave → DuckDuckGo; Gemini charges may apply",
        "aimlapi" => "Toolbox web/search — billed per search, $0.025 requested cap; provider-owned key",
        "exa" => "Free tier when enabled without key; higher limits with a key",
        "keenable" | "anysearch" => "Anonymous or keyed",
        "ollama" => "Local first, then hosted with key",
        _ => "Search API",
    };
    let state = if self_hosted && !c.key(name).is_empty() {
        "unavailable: remove the cloud key first".to_owned()
    } else if keyed(name) && !c.key(name).is_empty() {
        "key set".to_owned()
    } else if c.ready(name) || name == "exa" && c.ready("exa-free") {
        "ready".into()
    } else if name == "native" {
        "unavailable".into()
    } else {
        format!("needs {}", key_name(name))
    };
    format!(
        "{}{} — {summary} ({state})",
        if name == c.effective() { "Current: " } else { "" },
        name
    )
}
fn status(c: &Config) -> String {
    let mut lines = vec![format!("Web search: {}", c.effective())];
    if c.mode != c.effective() {
        lines.push("Unknown WEB_SEARCH_PROVIDER; using auto".into());
    }
    let explicit = |key: &str| {
        c.saved["explicitOptions"]
            .as_array()
            .is_some_and(|keys| keys.iter().any(|k| k == key))
    };
    if c.env.contains_key("WEB_SEARCH_PROVIDER") {
        lines.push(format!(
            "{} overrides saved selection ({})",
            if explicit("WEB_SEARCH_PROVIDER") {
                "Explicit settings file"
            } else {
                "Environment"
            },
            c.saved["mode"].as_str().unwrap_or("auto")
        ));
    }
    match c.chain() {
        Ok(chain) => {
            lines.push(format!(
                "Searches go to: {}",
                chain
                    .iter()
                    .map(|&name| if name == "native" {
                        c.native.as_deref().unwrap_or("native")
                    } else {
                        name
                    })
                    .collect::<Vec<_>>()
                    .join(" → ")
            ));
            let preview = Query {
                text: "preview".into(),
                allow: vec![],
                block: vec![],
            };
            for &name in &chain {
                if name != "native" {
                    match adapters::build(name, c, &preview).and_then(|req| req.origin()) {
                        Ok(origin) => lines.push(format!("{name}: {origin}")),
                        Err(error) => lines.push(format!("{name} unavailable: {error}")),
                    }
                }
                if keyed(name) && !c.key(name).is_empty() {
                    let source = if name == "brave" && c.effective() == "gemini" {
                        "dedicated saved key required; external key ignored"
                    } else if explicit(&key_name(name)) {
                        "explicit settings key"
                    } else if c.env.contains_key(&key_name(name)) {
                        "external key"
                    } else {
                        "saved key"
                    };
                    lines.push(format!("{name}: {source}"));
                }
            }
            lines.push("Provider usage or charges may apply; check destinations before approving.".into());
            if chain.contains(&"exa-free") {
                lines.push("Exa free has per-second and daily limits. Use /search key exa for higher limits.".into());
            }
            if chain.contains(&"aimlapi") {
                lines.push(label(c, "aimlapi"));
            }
            if c.effective() == "gemini" {
                lines.push(label(c, "gemini"));
                for name in ["gemini", "brave"] {
                    lines.push(format!(
                        "{name} monthly request cap: {} (zero skips)",
                        c.saved["limits"][name].as_u64().unwrap_or_default()
                    ));
                }
                if c.saved["proof"].is_null() {
                    lines.push("Brave skipped without /search grant confirmation.".into());
                }
            }
        }
        Err(e) => {
            lines.push(e);
            if MODES.contains(&c.effective()) {
                lines.push(label(c, c.effective()));
            }
        }
    }
    lines.join("\n")
}
fn pick(ui: &mut dyn Ui, title: &str, items: Vec<String>) -> Result<Option<usize>> {
    let answer = ui.search_setup(json!({"title":title,"choices":items}))?;
    if answer.is_null() {
        return Ok(None);
    }
    index(&answer, None)
        .filter(|&n| n < items.len())
        .map(Some)
        .ok_or_else(|| "Invalid search selection".into())
}
fn settings(session: &Session, c: &Config, change: impl FnOnce(&mut Value) -> Result<String>) -> Result<String> {
    session.active()?;
    store::update(&store::directory()?, |state| {
        session.active()?;
        if ["keys", "mode", "limits", "proof"]
            .iter()
            .any(|k| state[*k] != c.saved[*k])
        {
            return Err("Search settings changed; reopen /search".into());
        }
        change(state)
    })
}
fn grant(session: &Session, c: &Config, ui: &mut dyn Ui) -> Result<String> {
    let warning="Confirm only after checking the provider dashboard: dedicated Search account, promotional funds only, no paid balance, auto-reload, postpay or other writers. Provider rejects requests at zero. Enter account reference, grant reference, remaining free requests, start and end UTC Unix seconds (space separated). No API keys.";
    let answer = ui.search_setup(json!({"title":"Confirm promo-only Brave grant","prompt":warning,"secret":false}))?;
    let Some(text) = answer.as_str() else {
        return Ok(CANCEL.into());
    };
    let parts: Vec<_> = text.split_whitespace().collect();
    let [account, grant, left, start, end] = parts.as_slice() else {
        return Err("Expected five grant fields".into());
    };
    let proof = json!({"account":account,"grant":grant,"remaining":left.parse::<u64>().ok(),"start":start.parse::<i64>().ok(),"end":end.parse::<i64>().ok(),"promo_only":true});
    settings(session, c, |state| {
        store::confirm(state, proof, time::OffsetDateTime::now_utc().unix_timestamp())?;
        Ok("Operator confirmation recorded, valid for at most 24 hours or until grant expiry. Reconfirm if funding or terms change.".into())
    })
}
fn test(session: &mut Session, c: &Config, query: &str, ui: &mut dyn Ui) -> Result<String> {
    if c.chain()?.first() == Some(&"native") {
        return Ok("Built-in search cannot run through /search test. No request sent.".into());
    }
    let query = if query.is_empty() {
        "latest stable Node.js release"
    } else {
        query
    };
    let reply = dispatch::approved_search(
        session,
        &json!({"query":query}),
        &uuid::Uuid::new_v4().to_string(),
        ui,
        false,
        c,
    )?;
    let output: Value =
        serde_json::from_str(reply.as_str().ok_or("Missing search response")?).map_err(|_| "Invalid search result")?;
    let hits = output["sources"].as_array().ok_or("Missing sources")?;
    let top = hits
        .first()
        .map_or_else(|| "No results".into(), |h| format!("{} — {}", h["title"], h["url"]));
    Ok(format!(
        "Search OK via {}: {} results in {:.1}s for {query:?}.\n{top}\n{}",
        output["provider"].as_str().unwrap_or_default(),
        hits.len(),
        output["durationSeconds"].as_f64().unwrap_or_default(),
        output["notes"]
    ))
}

pub(crate) fn command(session: &mut Session, args: &str, ui: &mut dyn Ui) -> Result<String> {
    let mut words = args.split_whitespace();
    let sub = words.next().unwrap_or_default().to_ascii_lowercase();
    if matches!(sub.as_str(), "help" | "--help" | "-h") {
        return Ok(format!("{HELP}\nModes: {}", MODES.join(", ")));
    }
    let c = Config::load(session)?;
    if sub == "status" {
        return Ok(status(&c));
    }
    if !ui.interactive() {
        return Err("Search setup and tests require an interactive client".into());
    }
    match sub.as_str() {
        "test" => return test(session, &c, &words.collect::<Vec<_>>().join(" "), ui),
        "grant" => return grant(session, &c, ui),
        "budget" => {
            let limits = words
                .map(str::parse::<u64>)
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|_| "Expected two request limits")?;
            let [gemini, brave] = limits.as_slice() else {
                return Err("Expected two request limits".into());
            };
            if *brave > 1000 {
                return Err("Brave free limit cannot exceed 1000".into());
            }
            if pick(
                ui,
                "Gemini may incur charges. Confirm provider spending controls are in place.",
                vec![format!(
                    "Set monthly request limits: Gemini {gemini}, promotional Brave {brave}"
                )],
            )?
            .is_none()
            {
                return Ok(CANCEL.into());
            }
            return settings(session, &c, |s| {
                s["limits"] = json!({"gemini":gemini,"brave":brave});
                Ok("Search limits saved. Existing usage was not reset.".into())
            });
        }
        _ => {}
    }
    select(session, c, ui, &sub, words)
}

fn select(
    session: &Session,
    c: Config,
    ui: &mut dyn Ui,
    sub: &str,
    mut words: std::str::SplitWhitespace<'_>,
) -> Result<String> {
    let key_only = matches!(sub, "key" | "remove-key");
    let mut exposed = false;
    let selected = if sub.is_empty() {
        let Some(i) = pick(ui, "Web search provider", MODES.iter().map(|n| label(&c, n)).collect())? else {
            return Ok(CANCEL.into());
        };
        MODES[i]
    } else if key_only {
        match mode(words.next().unwrap_or("exa")) {
            Some(m) => m,
            None if sub == "key" => {
                exposed = true;
                "exa"
            }
            None => return Err("Unknown search backend".into()),
        }
    } else {
        mode(sub).ok_or_else(|| format!("Unknown search backend. {HELP}"))?
    };
    exposed |= words.next().is_some();
    if exposed && (!keyed(selected) || sub == "remove-key") {
        return Ok(WARN.into());
    }
    if key_only && !keyed(selected) {
        return Err(if selected == "aimlapi" {
            "Configure this shared key with the model provider"
        } else {
            "This backend takes no key"
        }
        .into());
    }
    let var = key_name(selected);
    if sub == "remove-key" {
        if c.saved["keys"][&var].is_null() {
            return Ok(format!(
                "No saved {var}. {}",
                if c.env.contains_key(&var) {
                    "The external environment still supplies it."
                } else {
                    ""
                }
            ));
        }
        return settings(session, &c, |s| {
            s["keys"].as_object_mut().unwrap().remove(&var);
            if selected == "brave" {
                s["proof"] = Value::Null;
            }
            let note = if c.env.contains_key(&var) {
                "External key still active."
            } else if selected == c.effective() {
                let after = Config {
                    saved: s.clone(),
                    env: c.env.clone(),
                    mode: c.mode.clone(),
                    native: c.native.clone(),
                };
                if after.chain().is_ok() {
                    "Selection unchanged and available without the saved key."
                } else {
                    "Selection unchanged but unavailable. Add a key or use /search auto."
                }
            } else {
                ""
            };
            Ok(format!("Removed saved {var}. {note}"))
        });
    }
    if selected == "aimlapi" && !c.ready(selected) {
        return Err("Configure the AI/ML API provider first; search settings unchanged".into());
    }
    let self_hosted = selected == "firecrawl" && c.firecrawl_base()?.1;
    if self_hosted && (key_only || exposed || !c.key(selected).is_empty()) {
        let warning = if exposed { WARN } else { "" };
        return Err(format!(
            "{warning} Self-hosted Firecrawl is keyless only. Remove any cloud key first. {CANCEL}"
        ));
    }
    let optional = match selected {
        "exa" => c.ready("exa-free"),
        "ollama" => c.local_ollama().is_some(),
        "firecrawl" => self_hosted,
        "anysearch" | "keenable" | "gemini" => true,
        _ => false,
    };
    let mut enter = key_only || exposed || keyed(selected) && !optional && c.key(selected).is_empty();
    if sub.is_empty() && keyed(selected) && !self_hosted && !enter {
        let choices = if !c.key(selected).is_empty() {
            ["Keep key", "Replace key"]
        } else {
            ["Use without key", "Add key"]
        };
        let Some(i) = pick(ui, selected, choices.into_iter().map(str::to_owned).collect())? else {
            return Ok(CANCEL.into());
        };
        enter = i == 1;
    }
    let mut key = None;
    if enter {
        let warning = if exposed { WARN } else { "" };
        let hint = if selected == "exa" {
            " https://dashboard.exa.ai/api-keys"
        } else {
            ""
        };
        let response=ui.search_setup(json!({"title":format!("{selected} API key"),"secret":true,"prompt":format!("{warning} Enter {var}. Stored locally with Windows DPAPI. Enter saves; Esc cancels.{hint}")}))?;
        let Some(secret) = response.as_str().map(str::trim).filter(|v| !v.is_empty()) else {
            return Ok(CANCEL.into());
        };
        if secret.len() > 4096 || secret.chars().any(char::is_control) {
            return Err("Invalid key format".into());
        }
        key = Some(secret.to_owned());
    }
    let saved = settings(session, &c, |s| {
        let mut message = String::new();
        if let Some(value) = key {
            s["keys"][&var] = json!(value);
            if selected == "brave" {
                s["proof"] = Value::Null;
            }
            message = format!("Saved {var}. ");
            if c.env.contains_key(&var) {
                message.push_str("External configuration takes precedence. ");
            }
        }
        if !key_only {
            s["mode"] = json!(selected);
            message.push_str(&format!("Saved selection: {selected}."));
        }
        Ok(message)
    })?;
    Ok(format!("{saved}\n{}", status(&Config::load(session)?)))
}
