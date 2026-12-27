//! Request projections from https://github.com/Twigpine/openclaude WebSearchTool/providers @ 2fb88b8.
use super::*;
mod custom;
mod public;

pub(super) fn encode(text: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            write!(out, "%{b:02X}").unwrap();
        }
    }
    out
}

impl Query {
    pub(super) fn terms(&self, include: bool) -> String {
        let mut text = self.text.clone();
        if include && !self.allow.is_empty() {
            text.push_str(" site:");
            text.push_str(&self.allow.join(" OR site:"));
        }
        for host in &self.block {
            text.push_str(" -site:");
            text.push_str(host);
        }
        text
    }
}

fn gemini(cfg: &Config, q: &Query) -> Result<Request> {
    let mut req = Request::new("gemini", "", cfg);
    let key = cfg.key("gemini");
    let model = match cfg.get("WEB_GEMINI_MODEL") {
        "" => "gemini-3.1-flash-lite",
        s => s,
    };
    if !model.starts_with("gemini-") || !model.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)) {
        return Err("Invalid Gemini search model".into());
    }
    req.url = format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent");
    req.header("x-goog-api-key", key);
    req.post(json!({"contents":[{"role":"user","parts":[{"text":q.terms(true)}]}],"tools":[{"google_search":{}}]}));
    Ok(req)
}

pub(super) fn build(name: &'static str, cfg: &Config, q: &Query) -> Result<Request> {
    let encoded = encode(&q.text);
    let mut req = Request::new(name, "", cfg);
    let key = cfg.key(name);
    let count = cfg.number("EXA_NUM_RESULTS", 15, 50);
    match name {
        "custom" => return custom::build(cfg, q),
        "gemini" => return gemini(cfg, q),
        "exa" => {
            req.url = "https://api.exa.ai/search".into();
            req.header("x-api-key", key);
            let kind = cfg.get("EXA_SEARCH_TYPE").to_ascii_lowercase();
            let kind = match kind.as_str() {
                "instant" | "fast" | "deep-lite" | "deep" | "deep-reasoning" => kind.as_str(),
                _ => "auto",
            };
            let mut data = json!({"query":q.text,"numResults":count,"type":kind,"contents":{"highlights":true}});
            if !q.allow.is_empty() {
                data["includeDomains"] = json!(q.allow);
            }
            if !q.block.is_empty() {
                data["excludeDomains"] = json!(q.block);
            }
            req.post(data);
        }
        "exa-free" => {
            req.url = "https://mcp.exa.ai/mcp".into();
            req.header("accept", "application/json, text/event-stream");
            req.header("x-exa-source", "openclaude");
            let mut objective = format!("Find web pages that answer: {}", q.text);
            if !q.allow.is_empty() {
                objective.push_str(&format!(
                    " Only include results from these domains: {}.",
                    q.allow.join(", ")
                ));
            }
            if !q.block.is_empty() {
                objective.push_str(&format!(" Exclude results from these domains: {}.", q.block.join(", ")));
            }
            let query = if q.allow.is_empty() {
                q.text.clone()
            } else {
                q.terms(true)
            };
            req.post(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"web_search_exa","arguments":{"query":query,"objective":objective.chars().take(4096).collect::<String>(),"numResults":count}}}));
        }
        "ollama-local" | "ollama" => {
            if name == "ollama-local" {
                let base = cfg
                    .local_ollama()
                    .ok_or("Missing Ollama endpoint")?
                    .trim_end_matches('/');
                let base = base.strip_suffix("/v1").unwrap_or(base).trim_end_matches('/');
                req.url = format!("{base}/api/experimental/web_search");
                req.private = true;
            } else {
                req.url = "https://ollama.com/api/web_search".into();
            }
            req.post(json!({"query":q.text,"max_results":10}));
        }
        "firecrawl" => {
            let base = cfg.get("FIRECRAWL_API_URL").trim_end_matches('/');
            let base = if base.is_empty() {
                "https://api.firecrawl.dev"
            } else {
                base
            };
            req.private = base != "https://api.firecrawl.dev";
            req.url = format!("{base}/v2/search");
            if req.origin()? != "https://api.firecrawl.dev" && !key.is_empty() {
                return Err("Remove the cloud Firecrawl key before using a self-hosted search endpoint".into());
            }
            if req.origin()? == "https://api.firecrawl.dev" && key.is_empty() {
                return Err("Firecrawl cloud requires a key".into());
            }
            req.post(json!({"query":q.terms(false),"limit":15}));
        }
        "tavily" => {
            req.url = "https://api.tavily.com/search".into();
            req.post(json!({"query":q.text,"max_results":15,"include_answer":false}));
        }
        "you" => {
            req.url = format!("https://api.ydc-index.io/v1/search?query={encoded}&num_web_results=10");
            req.header("x-api-key", key);
        }
        "jina" => req.url = format!("https://s.jina.ai/?q={encoded}&count=10"),
        "brave" => {
            req.url = format!("https://api.search.brave.com/res/v1/web/search?q={encoded}&count=15");
            let token = if cfg.effective() == "gemini" {
                cfg.saved["keys"]["BRAVE_API_KEY"].as_str().unwrap_or_default()
            } else {
                key
            };
            req.header("x-subscription-token", token);
        }
        "bing" => {
            req.url = format!("https://api.bing.microsoft.com/v7.0/search?q={encoded}&count=15");
            req.header("ocp-apim-subscription-key", key);
        }
        "mojeek" => req.url = format!("https://www.mojeek.com/search?q={encoded}&fmt=json&t=10"),
        "linkup" => {
            req.url = "https://api.linkup.so/v1/search".into();
            req.post(json!({"q":q.text,"search_type":"standard","depth":"standard"}));
        }
        "anysearch" => {
            req.url = "https://api.anysearch.com/v1/search".into();
            req.post(json!({"query":q.text,"max_results":cfg.number("ANYSEARCH_MAX_RESULTS",10,10)}));
        }
        "keenable" => {
            req.url = "https://api.keenable.ai/v1/search".into();
            if key.is_empty() {
                req.url.push_str("/public");
            } else {
                req.header("x-api-key", key);
            }
            req.post(json!({"query":q.text,"max_results":10}));
        }
        "aimlapi" => {
            req.url = "https://tools.aimlapi.com/v1/tools/run".into();
            req.header("authorization", format!("Bearer {}", cfg.toolbox_key()?));
            let mut input = json!({"query":q.text,"max_results":10});
            if !q.allow.is_empty() {
                input["include_domains"] = json!(q.allow);
            }
            req.post(json!({"tool":"web/search","input":input,"max_cost_usd":0.025,"wait_ms":req.timeout.as_millis().min(30000)}));
        }
        "ddg" => {
            req.url = format!("https://html.duckduckgo.com/html/?q={}&kp=1", encode(&q.terms(true)));
            req.header("accept", "text/html");
        }
        _ => return Err("Unsupported search adapter".into()),
    }
    if matches!(
        name,
        "ollama" | "firecrawl" | "tavily" | "jina" | "mojeek" | "linkup" | "anysearch"
    ) && !key.is_empty()
    {
        req.header("authorization", format!("Bearer {key}"));
    }
    Ok(req)
}

fn first<'a>(data: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|k| data[*k].as_str().filter(|v| !v.is_empty()))
        .unwrap_or_default()
}

fn hits(q: &Query, rows: Vec<&Value>) -> Evidence {
    let mut evidence = Evidence::default();
    for row in rows {
        let url = first(row, &["url", "link", "href"]);
        let title = first(row, &["title", "name"]);
        let pieces = row["highlights"]
            .as_array()
            .or_else(|| row["snippets"].as_array())
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(3)
            .collect::<Vec<_>>()
            .join(" … ");
        let desc = if pieces.is_empty() {
            first(row, &["description", "snippet", "content", "text", "summary", "desc"])
        } else {
            &pieces
        };
        evidence.hit(q, url, title, desc);
    }
    evidence
}

pub(super) fn decode(req: &Request, cfg: &Config, q: &Query, bytes: &[u8]) -> Result<Outcome> {
    if req.name == "ddg" {
        return public::duck(q, bytes).map(Outcome::Found);
    }
    if req.name == "exa-free" {
        return public::exa(q, bytes);
    }
    let data: Value = serde_json::from_slice(bytes).map_err(|_| "Invalid search response")?;
    if !data["error"].is_null() || data["success"] == false {
        return Err("Search service reported a failure".into());
    }
    if req.name == "gemini" {
        return Evidence::gemini(q, &data).map(Outcome::Found);
    }
    if req.name == "custom" {
        return Ok(Outcome::Found(hits(q, custom::rows(cfg, &data)?)));
    }
    let paths: &[&str] = match req.name {
        "brave" => &["/web/results"],
        "bing" => &["/webPages/value"],
        "you" => &["/results/web", "/results"],
        "firecrawl" => &["/data/web", "/web"],
        "jina" => &["/data", "/results"],
        "mojeek" => &["/response/results", "/results"],
        "aimlapi" => &["/output/results"],
        _ => &["/results"],
    };
    let rows = paths
        .iter()
        .find_map(|p| data.pointer(p).and_then(Value::as_array))
        .ok_or("Missing search results array")?;
    let evidence = hits(q, rows.iter().collect());
    if req.name == "ollama-local" && evidence.hits.is_empty() {
        return Ok(Outcome::Unavailable("No usable local Ollama results".into()));
    }
    Ok(Outcome::Found(evidence))
}

pub(super) use public::{cooldown, pace};
