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

fn exa_num_results(cfg: &Config) -> u64 {
    let raw = cfg.get("EXA_NUM_RESULTS").trim();
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) || raw.bytes().all(|b| b == b'0') {
        return 15;
    }
    raw.parse::<u64>().map_or(50, |n| n.min(50))
}

pub(super) fn cap_excerpt(raw: &str, max_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let prefix: String = flat.chars().take(max_chars.saturating_sub(2)).collect();
    let trimmed = match prefix.rfind(char::is_whitespace) {
        Some(idx) => prefix[..idx].trim_end(),
        None => prefix.as_str(),
    };
    format!("{trimmed} …")
}

fn iso_date(raw: &str) -> Option<&str> {
    let s = raw.trim();
    let date = s.get(..10)?;
    let b = date.as_bytes();
    if b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: u32 = date[0..4].parse().ok()?;
    let m: u32 = date[5..7].parse().ok()?;
    let d: u32 = date[8..10].parse().ok()?;
    if !(1000..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    if s.len() > 10 && !matches!(s.as_bytes()[10], b'T' | b't' | b' ') {
        return None;
    }
    Some(date)
}

pub(super) fn build(name: &'static str, cfg: &Config, q: &Query) -> Result<Request> {
    let encoded = encode(&q.text);
    let mut req = Request::new(name, "", cfg);
    let key = cfg.key(name);
    let count = exa_num_results(cfg);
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
        "mojeek" => {
            req.url = format!(
                "https://api.mojeek.com/search?q={encoded}&fmt=json&t=10&api_key={}",
                encode(key)
            )
        }
        "linkup" => {
            req.url = "https://api.linkup.so/v1/search".into();
            req.post(json!({"q":q.text,"outputType":"searchResults","depth":"standard"}));
        }
        "anysearch" => {
            req.url = "https://api.anysearch.com/v1/search".into();
            req.header("x-anysearch-client", "reframe-agent/anysearch-v1");
            req.post(json!({"query":q.text,"max_results":cfg.number("ANYSEARCH_MAX_RESULTS",10,10)}));
        }
        "keenable" => {
            req.url = "https://api.keenable.ai/v1/search".into();
            req.header("x-keenable-title", "Reframe Agent");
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
            let wait_ms = req.timeout.as_millis().saturating_sub(2000).clamp(1000, 30000);
            req.post(json!({"tool":"web/search","input":input,"max_cost_usd":0.025,"wait_ms":wait_ms}));
        }
        "ddg" => {
            req.url = format!("https://html.duckduckgo.com/html/?q={}&kp=1", encode(&q.terms(true)));
            req.header("accept", "text/html");
        }
        _ => return Err("Unsupported search adapter".into()),
    }
    if matches!(
        name,
        "ollama" | "firecrawl" | "tavily" | "jina" | "linkup" | "anysearch"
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

fn decode_anysearch(q: &Query, data: &Value) -> Result<Outcome> {
    let Some(code) = data.get("code").and_then(Value::as_i64) else {
        return Err("AnySearch search returned an invalid response".into());
    };
    if code != 0 {
        return Err(format!("AnySearch search error code {code}"));
    }
    let rows = data
        .pointer("/data/results")
        .and_then(Value::as_array)
        .ok_or("AnySearch search returned an invalid results list")?;
    let mut evidence = Evidence::default();
    for row in rows {
        let title = row.get("title").and_then(Value::as_str).filter(|s| !s.is_empty());
        let url = row.get("url").and_then(Value::as_str).filter(|s| !s.is_empty());
        let (Some(title), Some(url)) = (title, url) else {
            return Err("AnySearch search returned an invalid result".into());
        };
        let desc = first(row, &["content", "snippet"]);
        evidence.hit(q, url, title, desc);
    }
    Ok(Outcome::Found(evidence))
}

fn decode_keenable(q: &Query, data: &Value) -> Result<Outcome> {
    let rows = data
        .get("results")
        .and_then(Value::as_array)
        .ok_or("Keenable search returned an invalid response")?;
    let mut evidence = Evidence::default();
    for row in rows {
        let url = first(row, &["url"]);
        if url.is_empty() {
            continue;
        }
        let title = match first(row, &["title"]) {
            "" => url,
            t => t,
        };
        let raw_desc = first(row, &["snippet", "description"]);
        let desc = cap_excerpt(raw_desc, 800);
        evidence.hit(q, url, title, &desc);
    }
    Ok(Outcome::Found(evidence))
}

fn decode_brave(q: &Query, data: &Value) -> Result<Outcome> {
    let Some(obj) = data.as_object() else {
        return Err("Invalid search response".into());
    };
    let Some(web) = obj.get("web") else {
        return Ok(Outcome::Found(Evidence::default()));
    };
    if web.is_null() {
        return Ok(Outcome::Found(Evidence::default()));
    }
    let Some(web_obj) = web.as_object() else {
        return Err("Missing search results array".into());
    };
    let Some(results) = web_obj.get("results") else {
        return Ok(Outcome::Found(Evidence::default()));
    };
    if results.is_null() {
        return Ok(Outcome::Found(Evidence::default()));
    }
    let rows = results.as_array().ok_or("Missing search results array")?;
    Ok(Outcome::Found(hits(q, rows.iter().collect())))
}

fn decode_aimlapi(q: &Query, data: &Value) -> Result<Outcome> {
    let rows = data
        .pointer("/output/results")
        .and_then(Value::as_array)
        .ok_or("Missing search results array")?;
    let mut evidence = Evidence::default();
    for row in rows {
        let url = first(row, &["url"]).trim();
        if url.is_empty() {
            continue;
        }
        let title = match first(row, &["title"]).trim() {
            "" => url,
            t => t,
        };
        let snippet = first(row, &["snippet"]).trim();
        let date = row.get("published_at").and_then(Value::as_str).and_then(iso_date);
        let desc = match (date, snippet.is_empty()) {
            (Some(d), false) => format!("({d}) {snippet}"),
            (Some(d), true) => format!("({d})"),
            (None, false) => snippet.to_owned(),
            (None, true) => String::new(),
        };
        evidence.hit(q, url, title, &desc);
    }
    Ok(Outcome::Found(evidence))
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
        return custom::decode(cfg, q, &data).map(Outcome::Found);
    }
    if req.name == "anysearch" {
        return decode_anysearch(q, &data);
    }
    if req.name == "keenable" {
        return decode_keenable(q, &data);
    }
    if req.name == "brave" {
        return decode_brave(q, &data);
    }
    if req.name == "aimlapi" {
        return decode_aimlapi(q, &data);
    }
    if req.name == "mojeek" && data["response"].get("status").is_some_and(|s| s != "OK") {
        return Err("Mojeek reported an error".into());
    }
    if req.name == "ollama-local" && data.is_object() && data["results"].is_null() {
        return Ok(Outcome::Unavailable("Local Ollama search not available".into()));
    }
    let paths: &[&str] = match req.name {
        "bing" => &["/webPages/value"],
        "you" => &["/results/web", "/results"],
        "firecrawl" => &["/data/web", "/web"],
        "jina" => &["/data", "/results"],
        "mojeek" => &["/response/results", "/results"],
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

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_with(pairs: &[(&str, &str)]) -> Config {
        Config {
            saved: json!({}),
            mode: "auto".into(),
            native: None,
            env: pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
        }
    }

    #[test]
    fn anysearch_request_and_envelope_decoding() {
        let q = Query::parse(&json!({"query": "rust"})).unwrap();
        let anon = build("anysearch", &cfg_with(&[]), &q).unwrap();
        assert!(anon
            .headers
            .iter()
            .any(|(k, v)| k == "x-anysearch-client" && v == "reframe-agent/anysearch-v1"));
        assert!(!anon.headers.iter().any(|(k, _)| k == "authorization"));

        let keyed = build("anysearch", &cfg_with(&[("ANYSEARCH_API_KEY", "k1")]), &q).unwrap();
        assert!(keyed
            .headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer k1"));

        let ok = br#"{"code":0,"data":{"results":[{"title":"Doc","url":"https://example.org/a","content":"Body","snippet":"Alt"}]}}"#;
        let Outcome::Found(ev) = decode(&anon, &cfg_with(&[]), &q, ok).unwrap() else {
            panic!("expected Found");
        };
        assert_eq!(ev.hits[0]["description"], "Body");

        let fallback =
            br#"{"code":0,"data":{"results":[{"title":"Doc","url":"https://example.org/b","snippet":"Alt"}]}}"#;
        let Outcome::Found(ev) = decode(&anon, &cfg_with(&[]), &q, fallback).unwrap() else {
            panic!("expected Found");
        };
        assert_eq!(ev.hits[0]["description"], "Alt");

        let empty = br#"{"code":0,"data":{"results":[]}}"#;
        let Outcome::Found(ev) = decode(&anon, &cfg_with(&[]), &q, empty).unwrap() else {
            panic!("expected Found");
        };
        assert!(ev.hits.is_empty());

        assert!(decode(&anon, &cfg_with(&[]), &q, br#"{"code":0,"data":{}}"#).is_err());
        assert!(decode(&anon, &cfg_with(&[]), &q, br#"{"code":42,"data":{"results":[]}}"#).is_err());
    }

    #[test]
    fn keenable_title_headers_and_snippet_priority_with_cap() {
        let q = Query::parse(&json!({"query": "rust"})).unwrap();
        let pub_req = build("keenable", &cfg_with(&[]), &q).unwrap();
        assert_eq!(pub_req.url, "https://api.keenable.ai/v1/search/public");
        assert!(pub_req
            .headers
            .iter()
            .any(|(k, v)| k == "x-keenable-title" && v == "Reframe Agent"));
        assert!(!pub_req.headers.iter().any(|(k, _)| k == "x-api-key"));

        let key_req = build("keenable", &cfg_with(&[("KEENABLE_API_KEY", "k2")]), &q).unwrap();
        assert_eq!(key_req.url, "https://api.keenable.ai/v1/search");
        assert!(key_req
            .headers
            .iter()
            .any(|(k, v)| k == "x-keenable-title" && v == "Reframe Agent"));
        assert!(key_req.headers.iter().any(|(k, v)| k == "x-api-key" && v == "k2"));

        let long_snippet = format!("{} tail", "word ".repeat(200));
        let payload = json!({
            "results": [{
                "url": "https://example.org/k",
                "title": "Keen",
                "snippet": long_snippet,
                "description": "fallback desc"
            }]
        })
        .to_string();
        let Outcome::Found(ev) = decode(&pub_req, &cfg_with(&[]), &q, payload.as_bytes()).unwrap() else {
            panic!("expected Found");
        };
        let desc = ev.hits[0]["description"].as_str().unwrap();
        assert!(desc.starts_with("word "));
        assert!(desc.ends_with(" …"));
        assert!(desc.chars().count() <= 800);
    }

    #[test]
    fn exa_num_results_clamps_above_50_and_resets_invalid() {
        let q = Query::parse(&json!({"query": "rust"})).unwrap();
        for (raw, expected) in [("0", 15), ("bad", 15), ("1", 1), ("50", 50), ("51", 50)] {
            let cfg = cfg_with(&[("EXA_API_KEY", "k"), ("EXA_NUM_RESULTS", raw)]);
            let exa_req = build("exa", &cfg, &q).unwrap();
            let exa_body: Value = serde_json::from_str(exa_req.body.as_deref().unwrap()).unwrap();
            assert_eq!(exa_body["numResults"], expected, "exa raw={raw}");

            let free_req = build("exa-free", &cfg, &q).unwrap();
            let free_body: Value = serde_json::from_str(free_req.body.as_deref().unwrap()).unwrap();
            assert_eq!(
                free_body["params"]["arguments"]["numResults"], expected,
                "exa-free raw={raw}"
            );
        }
    }

    #[test]
    fn brave_empty_envelope_succeeds_and_wrong_types_fail() {
        let q = Query::parse(&json!({"query": "rust"})).unwrap();
        let cfg = cfg_with(&[("BRAVE_API_KEY", "k")]);
        let req = build("brave", &cfg, &q).unwrap();
        for ok in [br#"{}"#.as_slice(), br#"{"type":"search"}"#, br#"{"web":{}}"#] {
            let Outcome::Found(ev) = decode(&req, &cfg, &q, ok).unwrap() else {
                panic!("expected Found");
            };
            assert!(ev.hits.is_empty());
        }
        assert!(decode(&req, &cfg, &q, br#"{"web":{"results":"bad"}}"#).is_err());
        assert!(decode(&req, &cfg, &q, br#"{"error":{"code":"402"}}"#).is_err());
    }

    #[test]
    fn aimlapi_wait_headroom_and_published_at_projection() {
        let q = Query::parse(&json!({"query": "rust"})).unwrap();
        let cfg = cfg_with(&[("AIMLAPI_API_KEY", "k")]);
        let req = build("aimlapi", &cfg, &q).unwrap();
        let body: Value = serde_json::from_str(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["wait_ms"], 13000);

        let resp = br#"{"status":"completed","output":{"results":[{"url":"https://example.org/p","title":"Post","snippet":"Summary","published_at":"2026-03-15T10:20:30Z"}]}}"#;
        let Outcome::Found(ev) = decode(&req, &cfg, &q, resp).unwrap() else {
            panic!("expected Found");
        };
        assert_eq!(ev.hits[0]["description"], "(2026-03-15) Summary");
    }
}
