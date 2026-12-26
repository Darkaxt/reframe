//! Explicit backend selection from OpenClaude 2fb88b8 WebFetchTool/aimlapiScrape.ts and firecrawl/client.ts.
use super::*;
const FIRE: &str = "https://api.firecrawl.dev";
const TOOLBOX: &str = "https://tools.aimlapi.com/v1/tools";
pub(crate) enum Route {
    Direct,
    Auto(String),
    Browser(String),
    Fire(String),
    Toolbox,
}
fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_owned()
}
impl Route {
    pub(crate) fn select(mode: &Value) -> Result<Self> {
        match mode.as_str() {
            Some("direct") => return Ok(Self::Direct),
            Some("byparr") => return browser::endpoint(&env("BYPARR_URL")).map(Self::Browser),
            Some("auto") => {}
            _ => return Err("Invalid WebFetch mode".into()),
        }
        if env("WEB_FETCH_PROVIDER").eq_ignore_ascii_case("aimlapi") {
            return Ok(Self::Toolbox);
        }
        let base = env("FIRECRAWL_API_URL");
        if base.is_empty() {
            return Ok(
                if std::env::var_os("FIRECRAWL_API_KEY").is_some_and(|s| !s.is_empty()) {
                    Self::Fire(FIRE.into())
                } else {
                    let endpoint = env("BYPARR_URL");
                    if endpoint.is_empty() {
                        Self::Direct
                    } else {
                        Self::Auto(browser::endpoint(&endpoint)?)
                    }
                },
            );
        }
        if base.contains(['?', '#']) {
            return Err("Invalid Firecrawl base URL".into());
        }
        Ok(Self::Fire(target(&base, false)?.trim_end_matches('/').into()))
    }
    pub(crate) fn description(&self) -> String {
        match self {
            Self::Auto(_)=>"Direct public HTTPS GET; if rendering is required, send URL once to configured Byparr (browser handles redirects)".into(),
            Self::Browser(_)=>"Send public URL to configured Byparr (browser handles redirects)".into(),
            Self::Direct => "Direct public HTTPS GET; follow same-origin redirects only".into(),
            Self::Fire(base) => {
                format!("Send URL to Firecrawl at {base}/v2/scrape (may incur charges; service handles redirects)")
            }
            Self::Toolbox => {
                format!("Send URL to {TOOLBOX}/run (AI/ML API crawl, $0.005 cap; service handles redirects)")
            }
        }
    }
}
fn toolbox_key(pool: &str, profile: &str, base: &str) -> Result<String> {
    if profile == "aimlapi" && !base.is_empty() && base.trim_end_matches('/') != "https://api.aimlapi.com/v1" {
        return Err("Refusing a proxy profile key for Toolbox".into());
    }
    let mut keys = pool.split(',').map(str::trim).filter(|s| !s.is_empty());
    if keys
        .clone()
        .any(|k| matches!(k.to_ascii_lowercase().as_str(), "null" | "undefined" | "sua_chave"))
    {
        return Err("Invalid AI/ML API key".into());
    }
    keys.next()
        .map(str::to_owned)
        .ok_or_else(|| "Missing AIMLAPI_API_KEY".into())
}
fn wait(client: &http::Client, until: Instant, ms: u64) -> Result<()> {
    let resume = Instant::now() + Duration::from_millis(ms);
    while let Some(left) = resume.checked_duration_since(Instant::now()) {
        std::thread::sleep(client.remaining(until)?.min(left).min(Duration::from_millis(100)));
    }
    Ok(())
}
fn toolbox(
    url: &str,
    mut request: impl FnMut(&str, Option<&str>) -> Result<(u16, Value, Option<u64>)>,
    mut pause: impl FnMut(u64) -> Result<()>,
) -> Result<String> {
    let body=json!({"tool":"search1api/crawl","input":{"url":url},"max_cost_usd":0.005,"wait_ms":30000,"idempotency_key":uuid::Uuid::new_v4().to_string()}).to_string();
    let mut endpoint = format!("{TOOLBOX}/run");
    let mut post = Some(body.as_str());
    let mut retries = 0;
    loop {
        let (status, run, retry) = request(&endpoint, post)?;
        if matches!(status, 429 | 502..=504) && (post.is_none() || retries < 2) {
            let fallback = if post.is_some() {
                retries += 1;
                500 * retries
            } else {
                1000
            };
            pause(retry.unwrap_or(fallback))?;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(format!("Toolbox HTTP {status}"));
        }
        if run["is_error"] == true || run["cost"]["over_max"] == true {
            return Err("Toolbox run failed or exceeded its cost cap".into());
        }
        match run["status"].as_str() {
            Some("completed") => {
                return run["output"]["results"]["content"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| "Toolbox returned no page".into())
            }
            Some("failed" | "stopped" | "timed_out") => return Err("Toolbox run failed".into()),
            _ => {}
        }
        if let Some(id) = run["id"].as_str().filter(|s| {
            s.len() <= 256 && !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        }) {
            endpoint = format!("{TOOLBOX}/runs/{id}");
        } else if post.is_some() {
            return Err("Missing Toolbox run ID".into());
        }
        post = None;
        pause(run["next_poll_hint_ms"].as_u64().unwrap_or(1000).clamp(250, 5000))?;
    }
}
pub(super) fn fetch(client: &http::Client, route: &Route, url: &str) -> Result<String> {
    client.check_public(url)?;
    let until = Instant::now() + Duration::from_secs(120);
    let (page, key) = match route {
        Route::Direct | Route::Auto(_) | Route::Browser(_) => return Err("Expected a scraper".into()),
        Route::Fire(base) => {
            let key = env("FIRECRAWL_API_KEY");
            if base == FIRE && key.is_empty() {
                return Err("Missing Firecrawl cloud key".into());
            }
            if base != FIRE && !key.is_empty() {
                return Err("Refusing to send a cloud key to a custom Firecrawl endpoint".into());
            }
            let body = json!({"url":url,"formats":["markdown"]}).to_string();
            let (code, result, _) = client.service(&format!("{base}/v2/scrape"), &key, Some(&body), until)?;
            if result["success"] != true {
                return Err(format!("Firecrawl scrape failed (HTTP {code})"));
            }
            (
                result["data"]["markdown"]
                    .as_str()
                    .ok_or("Missing Firecrawl markdown")?
                    .to_owned(),
                key,
            )
        }
        Route::Toolbox => {
            let mut base = env("OPENAI_BASE_URL");
            if base.is_empty() {
                base = env("OPENAI_API_BASE");
            }
            let key = toolbox_key(&env("AIMLAPI_API_KEY"), &env("OPENCLAUDE_PROVIDER_ROUTE_ID"), &base)?;
            let page = toolbox(
                url,
                |path, body| client.service(path, &key, body, until),
                |ms| wait(client, until, ms),
            )?;
            (page, key)
        }
    };
    if !key.is_empty() && page.contains(&key) {
        return Err("Scraper echoed a credential; content withheld".into());
    }
    Ok(page)
}

#[cfg(test)]
#[test]
fn toolbox_retry_is_idempotent_and_poll_stays_at_service() {
    assert!(toolbox_key("fixture", "aimlapi", "https://other.invalid").is_err());
    assert_eq!(
        toolbox_key("first,second", "aimlapi", "https://api.aimlapi.com/v1").unwrap(),
        "first"
    );
    let mut calls = 0;
    let mut original = String::new();
    let mut delays = Vec::new();
    let page = toolbox(
        "https://example.org/",
        |endpoint, body| {
            calls += 1;
            match calls {
                1 => {
                    original = body.unwrap().into();
                    assert_eq!(serde_json::from_str::<Value>(&original).unwrap()["max_cost_usd"], 0.005);
                    Ok((429, Value::Null, http::retry_ms("5")))
                }
                2 => {
                    assert_eq!(body, Some(original.as_str()));
                    Ok((202, json!({"status":"queued","id":"test-1"}), None))
                }
                3 => {
                    assert_eq!(endpoint, "https://tools.aimlapi.com/v1/tools/runs/test-1");
                    assert!(body.is_none());
                    Ok((
                        200,
                        json!({"status":"completed","output":{"results":{"content":"fixture"}}}),
                        None,
                    ))
                }
                _ => unreachable!(),
            }
        },
        |ms| {
            delays.push(ms);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(page, "fixture");
    assert_eq!(delays, [5000, 1000]);
    assert_eq!(http::retry_ms("30"), Some(10000));
    assert!(toolbox(
        "https://example.org/",
        |_, _| Ok((302, Value::Null, None)),
        |_| unreachable!()
    )
    .is_err());
}
