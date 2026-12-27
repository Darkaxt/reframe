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
            if body.len() as u64 > cfg.number("WEB_CUSTOM_MAX_BODY_KB", 300, u64::MAX).saturating_mul(1024) {
                return Err("Custom search body limit".into());
            }
            req.header("content-type", "application/json");
            req.body = Some(body);
        }
        "" | "GET" => {}
        _ => return Err("Custom search expects GET or POST".into()),
    }
    req.timeout = Duration::from_secs(cfg.number("WEB_CUSTOM_TIMEOUT_SEC", 120, u64::MAX));
    Ok(req)
}

pub(super) fn rows<'a>(cfg: &Config, body: &'a Value) -> Result<Vec<&'a Value>> {
    fn collect<'a>(v: &'a Value, rows: &mut Vec<&'a Value>) {
        if let Some(a) = v.as_array() {
            rows.extend(a.iter().take(512usize.saturating_sub(rows.len())));
        } else if let Some(map) = v.as_object() {
            for item in map.values() {
                collect(item, rows);
            }
        }
    }
    let path = cfg.get("WEB_JSON_PATH");
    let mut rows = Vec::new();
    if !path.is_empty() {
        let node = path
            .split('.')
            .try_fold(body, |v, k| v.get(k).or_else(|| v.get(k.parse::<usize>().ok()?)))
            .ok_or("Missing custom search path")?;
        collect(node, &mut rows);
        return Ok(rows);
    }
    if body.is_array() {
        collect(body, &mut rows);
        return Ok(rows);
    }
    for key in ["results", "items", "data", "web", "organic_results", "hits", "entries"] {
        if let Some(node) = body.get(key) {
            collect(node, &mut rows);
            if node.is_array() || !rows.is_empty() {
                return Ok(rows);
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
