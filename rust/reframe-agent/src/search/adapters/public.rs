//! Keyless routes adapted from OpenClaude 2fb88b8 exaFree.ts and duckduckgo.ts.
use super::*;
use html5gum::{DefaultEmitter, Token, Tokenizer};
use std::sync::Mutex;

static NEXT: Mutex<Option<Instant>> = Mutex::new(None);

pub(in crate::search) fn cooldown() {
    if let Ok(mut next) = NEXT.lock() {
        *next = Some(Instant::now() + Duration::from_secs(300));
    }
}

pub(in crate::search) fn pace(session: &Session, until: Instant) -> Result<bool> {
    loop {
        session.active()?;
        let pause = {
            let mut next = NEXT.lock().map_err(|_| "Search pacing unavailable")?;
            let now = Instant::now();
            if now >= until {
                return Ok(false);
            }
            match *next {
                Some(t) if t >= until || t > now + Duration::from_millis(500) => return Ok(false),
                Some(t) if t > now => (t - now).min(Duration::from_millis(50)),
                _ => {
                    *next = Some(now + Duration::from_millis(500));
                    return Ok(true);
                }
            }
        };
        std::thread::sleep(pause);
    }
}

pub(super) fn exa(q: &Query, bytes: &[u8]) -> Result<Outcome> {
    let body = std::str::from_utf8(bytes).map_err(|_| "Invalid Exa response")?;
    let data: Value = serde_json::from_str(body)
        .ok()
        .or_else(|| {
            body.lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .filter_map(|s| serde_json::from_str::<Value>(s.trim()).ok())
                .find(|v| v["id"] == 1)
        })
        .ok_or("Missing Exa response")?;
    let result = &data["result"];
    let text = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let error = !data["error"].is_null() || result["isError"] == true;
    if result["_meta"]["ai.exa/rateLimited"] == true || (error && body.to_ascii_lowercase().contains("rate limit")) {
        cooldown();
        return Ok(Outcome::Capacity);
    }
    if error || data["id"] != 1 {
        return Err("Exa free search rejected the request".into());
    }
    let header = regex::Regex::new(r"(?m)^Title:[ \t]*(.*?)\r?\nURL:[ \t]*(\S+)[ \t]*\r?$").unwrap();
    let mut found = Evidence::default();
    let mut matches = header.captures_iter(&text).take(256).peekable();
    while let Some(hit) = matches.next() {
        let end = matches.peek().map_or(text.len(), |c| c.get(0).unwrap().start());
        let block = &text[hit.get(0).unwrap().end()..end];
        let desc = block
            .lines()
            .skip_while(|line| {
                !line.starts_with("Highlights:") && !line.starts_with("Summary:") && !line.starts_with("Text:")
            })
            .collect::<Vec<_>>()
            .join(" ");
        let desc = desc
            .split_once(':')
            .map_or("", |(_, s)| s)
            .trim()
            .chars()
            .take(800)
            .collect::<String>();
        found.hit(q, &hit[2], &hit[1], &desc);
    }
    if found.hits.is_empty()
        && !found.excluded
        && !matches!(text.trim().to_ascii_lowercase().as_str(),s if s.starts_with("no results") || s.starts_with("no search results"))
    {
        return Err("Unrecognized Exa free response".into());
    }
    Ok(Outcome::Found(found))
}

fn destination(link: &str) -> Option<String> {
    if let Some(query) = link
        .strip_prefix("//duckduckgo.com/l/?")
        .or_else(|| link.strip_prefix("https://duckduckgo.com/l/?"))
        .or_else(|| link.strip_prefix("/l/?"))
    {
        return query
            .split('&')
            .find_map(|p| p.strip_prefix("uddg="))
            .and_then(oauth::decode);
    }
    Some(link.to_owned())
}

pub(super) fn duck(q: &Query, bytes: &[u8]) -> Result<Evidence> {
    let html = std::str::from_utf8(bytes).map_err(|_| "Invalid DuckDuckGo response")?;
    let lower = html.to_ascii_lowercase();
    if [
        "anomaly.js",
        "anomaly-modal",
        "captcha",
        "challenge-form",
        "unusual traffic",
    ]
    .iter()
    .any(|s| lower.contains(s))
    {
        return Err("DuckDuckGo challenge; search stopped".into());
    }
    let mut evidence = Evidence::default();
    let mut current = None;
    let mut pending: Option<(String, String)> = None;
    let mut text = String::new();
    let mut emitter = DefaultEmitter::<()>::default();
    emitter.naively_switch_states(true);
    for token in Tokenizer::new_with_emitter(html, emitter) {
        match token.map_err(|_| "DuckDuckGo HTML read failed")? {
            Token::StartTag(tag) if tag.name.0.as_slice() == b"a" => {
                let Some(class) = tag.attributes.get(b"class".as_slice()) else {
                    continue;
                };
                let class = String::from_utf8_lossy(class);
                text.clear();
                if class.split_whitespace().any(|s| s == "result__a") {
                    if let Some((url, title)) = pending.take() {
                        evidence.hit(q, &url, &title, "");
                    }
                    current = tag
                        .attributes
                        .get(b"href".as_slice())
                        .and_then(|v| destination(&String::from_utf8_lossy(v)));
                } else if class.split_whitespace().any(|s| s == "result__snippet") {
                    current = Some(String::new());
                }
            }
            Token::String(s) if current.is_some() && text.len() < 16384 => text.push_str(&String::from_utf8_lossy(&s)),
            Token::EndTag(tag) if tag.name.0.as_slice() == b"a" => {
                if let Some(url) = current.take() {
                    if url.is_empty() {
                        if let Some((link, title)) = pending.take() {
                            evidence.hit(q, &link, &title, &text);
                        }
                    } else {
                        pending = Some((url, std::mem::take(&mut text)));
                    }
                }
            }
            _ => {}
        }
    }
    if let Some((url, title)) = pending {
        evidence.hit(q, &url, &title, "");
    }
    if evidence.hits.is_empty()
        && !evidence.excluded
        && !lower.contains("no-results")
        && !lower.contains("no results found")
    {
        return Err("DuckDuckGo returned no recognizable search page".into());
    }
    Ok(evidence)
}

#[test]
fn duck_decodes_links_without_browsing_them_and_rejects_challenges() {
    let q = Query::parse(&json!({"query":"example"})).unwrap();
    let html=br#"<a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fa">Example</a><a class="result__snippet">A <b>hit</b></a>"#;
    let e = duck(&q, html).unwrap();
    assert_eq!(
        e.hits[0],
        json!({"title":"Example","url":"https://example.org/a","description":"A hit"})
    );
    assert!(duck(&q, b"<form id='challenge-form'>No results found</form>").is_err());
}
