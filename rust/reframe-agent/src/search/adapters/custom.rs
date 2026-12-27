//! Explicit custom provider; OpenClaude providers/custom.ts @ 2fb88b8.
use super::*;

fn param(url: &mut String, k: &str, v: &str) {
    let mut parts = Vec::new();
    if let Some((_, query)) = url.split_once('?') {
        parts.extend(
            query
                .split('&')
                .filter(|p| {
                    !p.is_empty() && oauth::decode(p.split('=').next().unwrap_or_default()).as_deref() != Some(k)
                })
                .map(str::to_owned),
        );
        url.truncate(url.find('?').unwrap());
    }
    parts.push(format!("{}={}", encode(k), encode(v)));
    url.push('?');
    url.push_str(&parts.join("&"));
}

fn extra(req: &mut Request, cfg: &Config, key: &str, value: &str) -> Result<()> {
    let name = key.to_ascii_lowercase();
    let safe = matches!(
        name.as_str(),
        "accept"
            | "accept-encoding"
            | "accept-language"
            | "authorization"
            | "cache-control"
            | "content-type"
            | "if-modified-since"
            | "if-none-match"
            | "ocp-apim-subscription-key"
            | "user-agent"
            | "x-api-key"
            | "x-subscription-token"
            | "x-tenant-id"
    );
    if (!safe && cfg.get("WEB_CUSTOM_ALLOW_ARBITRARY_HEADERS") != "true")
        || matches!(
            name.as_str(),
            "host" | "connection" | "content-length" | "transfer-encoding" | "proxy-authorization" | "upgrade"
        )
        || key.is_empty()
        || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        || value.chars().any(char::is_control)
    {
        return Err("Unsupported custom search header".into());
    }
    req.header(&name, value);
    Ok(())
}

fn positive_f64(raw: &str, fallback: f64) -> f64 {
    match raw.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 => v,
        _ => fallback,
    }
}

pub(super) fn build(cfg: &Config, q: &Query) -> Result<Request> {
    let preset = cfg.get("WEB_PROVIDER");
    let base = match preset {
        "searxng" => "https://localhost:8080/search",
        "google" => "https://www.googleapis.com/customsearch/v1",
        "brave" => "https://api.search.brave.com/res/v1/web/search",
        "serpapi" => "https://serpapi.com/search.json",
        _ => "",
    };
    let opt = |k: &str| cfg.env.get(k).map(String::as_str);
    let template = opt("WEB_URL_TEMPLATE")
        .or_else(|| opt("WEB_SEARCH_API"))
        .unwrap_or(base);
    let mut req = Request::new("custom", template.replace("{query}", &encode(&q.text)), cfg);
    req.private = cfg.get("WEB_CUSTOM_ALLOW_PRIVATE") == "true";
    let origin = req.origin()?;
    if origin.starts_with("http:") && cfg.get("WEB_CUSTOM_ALLOW_HTTP") != "true" {
        return Err("Custom search requires HTTPS".into());
    }
    if template
        .replace("{query}", "example")
        .split(['?', '#'])
        .next()
        .and_then(|s| URI::try_from(s).ok())
        .and_then(|u| u.authority().map(|a| a.to_string()))
        != URI::try_from(req.url.as_str())
            .ok()
            .and_then(|u| u.authority().map(|a| a.to_string()))
        || template
            .split_once("://")
            .is_none_or(|(_, rest)| rest.split(['/', '?', '#']).next().is_none_or(|a| a.contains("{query}")))
    {
        return Err("Search query cannot control destination".into());
    }
    let query_key = opt("WEB_QUERY_PARAM").unwrap_or("q");
    if let Ok(Value::Object(params)) = serde_json::from_str(cfg.get("WEB_PARAMS")) {
        for (k, v) in params {
            if let Some(s) = v.as_str() {
                param(&mut req.url, &k, s);
            } else {
                param(&mut req.url, &k, &v.to_string());
            }
        }
    }
    if !template.contains("{query}") {
        param(&mut req.url, query_key, &q.text);
    }
    let key = cfg.get("WEB_KEY");
    if preset == "google" {
        let cx = cfg.get("GOOGLE_CSE_ID");
        if key.is_empty() || cx.is_empty() {
            return Err("Google CSE requires WEB_KEY and GOOGLE_CSE_ID".into());
        }
        param(&mut req.url, "key", key);
        param(&mut req.url, "cx", cx);
    }
    let header = opt("WEB_AUTH_HEADER").unwrap_or(match preset {
        "google" => "",
        "brave" => "X-Subscription-Token",
        _ => "Authorization",
    });
    if !key.is_empty() && !header.is_empty() {
        let scheme = opt("WEB_AUTH_SCHEME").unwrap_or(if preset == "brave" { "" } else { "Bearer" });
        let value = if scheme.is_empty() {
            key.to_owned()
        } else {
            format!("{scheme} {key}")
        };
        extra(&mut req, cfg, header, &value)?;
    }
    for (name, value) in cfg.get("WEB_HEADERS").split(';').filter_map(|s| s.split_once(':')) {
        extra(&mut req, cfg, name.trim(), value.trim())?;
    }
    match cfg.get("WEB_METHOD").to_ascii_uppercase().as_str() {
        "POST" => {
            let raw = cfg.get("WEB_BODY_TEMPLATE");
            let body = if raw.is_empty() {
                json!({(query_key):q.text}).to_string()
            } else {
                let quoted = json!(q.text).to_string();
                raw.replace("{query}", &quoted[1..quoted.len() - 1])
            };
            let max_kb = positive_f64(cfg.get("WEB_CUSTOM_MAX_BODY_KB"), 300.0);
            if (body.len() as f64) > max_kb * 1024.0 {
                return Err("Custom search body limit".into());
            }
            req.header("content-type", "application/json");
            req.body = Some(body);
        }
        "" | "GET" => {}
        _ => return Err("Custom search expects GET or POST".into()),
    }
    let timeout_sec = positive_f64(cfg.get("WEB_CUSTOM_TIMEOUT_SEC"), 120.0);
    req.timeout = Duration::try_from_secs_f64(timeout_sec.min(86_400.0)).unwrap_or(Duration::from_secs(120));
    Ok(req)
}

fn first_str<'a>(row: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|k| row.get(*k).and_then(Value::as_str).filter(|v| !v.is_empty()))
        .unwrap_or_default()
}

fn push_generic(q: &Query, rows: &[Value], evidence: &mut Evidence) {
    for row in rows.iter().take(512usize.saturating_sub(evidence.hits.len())) {
        let Some(_) = row.as_object() else {
            continue;
        };
        let url = first_str(row, &["url", "link", "href", "uri", "permalink"]);
        if url.is_empty() {
            continue;
        }
        let title = match first_str(row, &["title", "headline", "name", "heading"]) {
            "" => url,
            t => t,
        };
        let desc = first_str(
            row,
            &[
                "description",
                "snippet",
                "content",
                "preview",
                "summary",
                "text",
                "body",
            ],
        );
        evidence.hit(q, url, title, desc);
    }
}

fn collect_path<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
    if let Some(arr) = v.as_array() {
        out.extend(arr.iter().take(512usize.saturating_sub(out.len())));
    } else if let Some(map) = v.as_object() {
        for item in map.values() {
            collect_path(item, out);
        }
    }
}

pub(super) fn decode(cfg: &Config, q: &Query, body: &Value) -> Result<Evidence> {
    let mut evidence = Evidence::default();
    let path = cfg.get("WEB_JSON_PATH");
    if !path.is_empty() && !matches!(cfg.get("WEB_PROVIDER"), "searxng" | "google" | "brave" | "serpapi") {
        let node = path
            .split('.')
            .try_fold(body, |v, k| v.get(k).or_else(|| v.get(k.parse::<usize>().ok()?)))
            .ok_or("Missing custom search path")?;
        let mut rows = Vec::new();
        collect_path(node, &mut rows);
        let owned: Vec<Value> = rows.into_iter().cloned().collect();
        push_generic(q, &owned, &mut evidence);
        return Ok(evidence);
    }
    match cfg.get("WEB_PROVIDER") {
        "searxng" => {
            let Some(obj) = body.as_object() else {
                return Err("Unknown custom search response".into());
            };
            if let Some(arr) = obj.get("results").and_then(Value::as_array) {
                for row in arr.iter().take(512) {
                    let url = first_str(row, &["url"]);
                    let title = match first_str(row, &["title"]) {
                        "" => url,
                        t => t,
                    };
                    evidence.hit(q, url, title, first_str(row, &["content"]));
                }
            }
            return Ok(evidence);
        }
        "google" => {
            let Some(obj) = body.as_object() else {
                return Err("Unknown custom search response".into());
            };
            if let Some(arr) = obj.get("items").and_then(Value::as_array) {
                for row in arr.iter().take(512) {
                    evidence.hit(
                        q,
                        first_str(row, &["link"]),
                        first_str(row, &["title"]),
                        first_str(row, &["snippet"]),
                    );
                }
            }
            return Ok(evidence);
        }
        "brave" => {
            let Some(obj) = body.as_object() else {
                return Err("Unknown custom search response".into());
            };
            if let Some(arr) = obj.get("web").and_then(|w| w.get("results")).and_then(Value::as_array) {
                for row in arr.iter().take(512) {
                    evidence.hit(
                        q,
                        first_str(row, &["url"]),
                        first_str(row, &["title"]),
                        first_str(row, &["description"]),
                    );
                }
            }
            return Ok(evidence);
        }
        "serpapi" => {
            let Some(obj) = body.as_object() else {
                return Err("Unknown custom search response".into());
            };
            if let Some(arr) = obj.get("organic_results").and_then(Value::as_array) {
                for row in arr.iter().take(512) {
                    evidence.hit(
                        q,
                        first_str(row, &["link"]),
                        first_str(row, &["title"]),
                        first_str(row, &["snippet"]),
                    );
                }
            }
            return Ok(evidence);
        }
        _ => {}
    }
    if let Some(arr) = body.as_array() {
        push_generic(q, arr, &mut evidence);
        return Ok(evidence);
    }
    let Some(obj) = body.as_object() else {
        return Err("Unknown custom search response".into());
    };
    for key in ["results", "items", "data", "web", "organic_results", "hits", "entries"] {
        let Some(node) = obj.get(key) else {
            continue;
        };
        if let Some(arr) = node.as_array() {
            push_generic(q, arr, &mut evidence);
            return Ok(evidence);
        }
        if let Some(map) = node.as_object() {
            let candidates: Vec<_> = map
                .values()
                .filter_map(Value::as_array)
                .flatten()
                .filter(|row| !first_str(row, &["url", "link", "href", "uri", "permalink"]).is_empty())
                .take(512)
                .cloned()
                .collect();
            if !candidates.is_empty() {
                push_generic(q, &candidates, &mut evidence);
                return Ok(evidence);
            }
        }
    }
    Err("Unknown custom search response".into())
}

#[test]
fn custom_template_preserves_query_as_data_and_auth_opt_out() {
    let cfg = Config {
        saved: json!({}),
        mode: "custom".into(),
        native: None,
        env: [
            ("WEB_URL_TEMPLATE", "https://search.test/a/{query}"),
            ("WEB_SEARCH_API", "https://wrong.test"),
            ("WEB_METHOD", "POST"),
            ("WEB_BODY_TEMPLATE", r#"{"term":"{query}"}"#),
            ("WEB_AUTH_HEADER", ""),
            ("WEB_KEY", "fake"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect(),
    };
    let q = Query::parse(&json!({"query":"a/\"$&"})).unwrap();
    let r = build(&cfg, &q).unwrap();
    assert_eq!(r.url, "https://search.test/a/a%2F%22%24%26");
    assert!(!r.headers.iter().any(|(_, v)| v.contains("fake")));
    assert_eq!(serde_json::from_str::<Value>(&r.body.unwrap()).unwrap()["term"], q.text);
}

#[test]
fn custom_preset_projection_aliases_and_fractional_limits() {
    let q = Query::parse(&json!({"query":"rust"})).unwrap();
    let serp = Config {
        saved: json!({}),
        mode: "custom".into(),
        native: None,
        env: [
            ("WEB_PROVIDER".into(), "serpapi".into()),
            ("WEB_JSON_PATH".into(), "data".into()),
        ]
        .into_iter()
        .collect(),
    };
    let mixed = json!({
        "data": [{"url": "https://wrong.test/1", "title": "Wrong"}],
        "organic_results": [{"link": "https://right.test/1", "title": "Right", "snippet": "Good"}]
    });
    let ev = decode(&serp, &q, &mixed).unwrap();
    assert_eq!(ev.hits.len(), 1);
    assert_eq!(ev.hits[0]["url"], "https://right.test/1");

    let generic = Config {
        saved: json!({}),
        mode: "custom".into(),
        native: None,
        env: Default::default(),
    };
    let alias_body = json!({"entries": [{"headline": "H", "permalink": "https://alias.test/p", "preview": "Prev"}]});
    let filtered = Query::parse(&json!({"query":"rust","blocked_domains":["wrong.test"]})).unwrap();
    let nested = json!({"web":{"results":[{"url":"https://wrong.test/"}]},"entries":[{"url":"https://other.test/"}]});
    let empty = decode(&generic, &filtered, &nested).unwrap();
    assert!(empty.hits.is_empty() && empty.excluded);
    let siblings = json!({"data":{"a":[{"url":"https://wrong.test/"}],"b":[{"url":"https://right.test/"}]},"web":[{"url":"https://other.test/"}]});
    let projected = decode(&generic, &filtered, &siblings).unwrap();
    assert_eq!(projected.hits.len(), 1);
    assert_eq!(projected.hits[0]["url"], "https://right.test/");
    let ev = decode(&generic, &q, &alias_body).unwrap();
    assert_eq!(
        ev.hits[0],
        json!({"title": "H", "url": "https://alias.test/p", "description": "Prev"})
    );

    let frac = Config {
        saved: json!({}),
        mode: "custom".into(),
        native: None,
        env: [
            ("WEB_SEARCH_API", "https://search.test/api"),
            ("WEB_METHOD", "POST"),
            (
                "WEB_BODY_TEMPLATE",
                &format!("{{\"q\":\"{{query}}\",\"pad\":\"{}\"}}", "x".repeat(500)),
            ),
            ("WEB_CUSTOM_MAX_BODY_KB", "0.5"),
            ("WEB_CUSTOM_TIMEOUT_SEC", "0.5"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect(),
    };
    assert!(build(&frac, &q).is_err());

    let ok_frac = Config {
        saved: json!({}),
        mode: "custom".into(),
        native: None,
        env: [
            ("WEB_SEARCH_API", "https://search.test/api"),
            ("WEB_CUSTOM_TIMEOUT_SEC", "0.5"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect(),
    };
    assert_eq!(build(&ok_frac, &q).unwrap().timeout, Duration::from_millis(500));
}
