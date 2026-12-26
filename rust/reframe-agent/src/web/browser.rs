//! Optional public-page rendering via the owner's Byparr service (FlareSolverr v1).
//! Never send the extraction prompt, credentials, headers, cookies or session IDs.
use super::*;

pub(super) fn endpoint(value: &str) -> Result<String> {
    let value = value.trim_end_matches('/');
    let uri = URI::try_from(value).map_err(|_| "Invalid BYPARR_URL")?;
    if uri.host().is_none_or(|h| h.to_string().is_empty())
        || uri.username().is_some()
        || uri.password().is_some()
        || uri.fragment().is_some()
        || uri.query().is_some()
        || value.len() > 2000
        || !(value.starts_with("https://") || value.starts_with("http://"))
    {
        return Err("Expected a credential-free HTTP(S) Byparr endpoint".into());
    }
    Ok(format!("{value}/v1"))
}

pub(super) fn denied(html: &str) -> bool {
    let prefix = html[..html.floor_char_boundary(32768.min(html.len()))].to_ascii_lowercase();
    prefix.contains("attention required! | cloudflare")
        || prefix.contains("sorry, you have been blocked")
        || prefix.contains("<title>access denied")
}

pub(super) fn challenge(html: &str) -> bool {
    let prefix = html[..html.floor_char_boundary(32768.min(html.len()))].to_ascii_lowercase();
    prefix.contains("<title>just a moment")
        || prefix.contains("<title>checking your browser")
        || prefix.contains("<title>verify you are human")
        || prefix.contains("/cdn-cgi/challenge-platform/") && prefix.contains("_cf_chl_opt")
}

pub(super) fn shell(html: &str, text: &str) -> bool {
    if text.trim().chars().take(100).count() >= 100 {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    (text.trim().is_empty() || lower.contains("enable javascript") || lower.contains("javascript is required"))
        && html.contains("<script")
}

fn unpack(url: &str, data: &Value) -> Result<String> {
    let solution = &data["solution"];
    if data["status"] != "ok" || !solution["status"].as_u64().is_some_and(|s| (200..300).contains(&s)) {
        return Err("Byparr did not return a successful public page".into());
    }
    let final_url = target(solution["url"].as_str().ok_or("Missing Byparr final URL")?, false)?;
    if url.split('/').nth(2) != final_url.split('/').nth(2) {
        return Err("Byparr changed origin; page withheld. Use direct mode to review redirects".into());
    }
    let html = solution["response"].as_str().ok_or("Missing Byparr page")?;
    if denied(html) || challenge(html) || html.trim().is_empty() {
        return Err("Byparr returned no usable page".into());
    }
    Ok(html.to_owned())
}

pub(super) fn render(session: &Session, endpoint: &str, url: &str, prompt: &str) -> Result<String> {
    session.active()?;
    let client = http::Client::renderer(session.cancel.clone(), url)?;
    let body = json!({"cmd":"request.get","url":url,"maxTimeout":60000}).to_string();
    let (status, data, _) = client.service(endpoint, "", Some(&body), Instant::now() + Duration::from_secs(90))?;
    if !(200..300).contains(&status) {
        return Err(format!("Byparr HTTP {status}"));
    }
    let html = unpack(url, &data)?;
    drop(data);
    let text = markdown::convert(&html, &session.cancel)?;
    if text.is_empty() || shell(&html, &text) {
        return Err("Byparr returned no readable content".into());
    }
    Ok(format!(
        "[WebFetch: Byparr]\n{}",
        apply(session, prompt, &bounded_text(text))?
    ))
}

#[cfg(test)]
#[test]
fn browser_response_never_releases_cookies_or_a_changed_origin() {
    let url = "https://example.org/";
    let mut data = json!({"status":"ok","solution":{"status":200,"url":url,"response":"<p>fixture</p>","cookies":["ignored"],"headers":{"set-cookie":"ignored"}}});
    assert_eq!(unpack(url, &data).unwrap(), "<p>fixture</p>");
    data["solution"]["url"] = json!("https://other.example.org/");
    assert!(unpack(url, &data).is_err());
    assert!(endpoint("https://name:fixture@service.example").is_err());
    assert!(shell("<script src='app.js'></script>", "Enable JavaScript"));
    assert!(!shell("<script src='app.js'></script>", "Short article"));
}
