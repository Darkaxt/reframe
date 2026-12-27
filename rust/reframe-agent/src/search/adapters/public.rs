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

fn is_rate_limit_text(text: &str) -> bool {
    let re = regex::Regex::new(r"(?i)rate.?limit|quota|too many requests|\b429\b|limit (?:reached|exceeded)").unwrap();
    re.is_match(text)
}

fn is_no_results_text(text: &str) -> bool {
    let re = regex::Regex::new(r"(?i)\bno (?:search )?results\b").unwrap();
    re.is_match(text)
}

fn parse_sse_jsonrpc(body: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        return Some(v);
    }
    let normalized = body.replace("\r\n", "\n");
    let mut found = None;
    for event in normalized.split("\n\n") {
        let data = event
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|s| s.strip_prefix(' ').unwrap_or(s))
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&data) {
            if v.is_object() && (v.get("result").is_some() || v.get("error").is_some()) {
                found = Some(v);
            }
        }
    }
    found
}

fn describe_exa_block(block: &str) -> String {
    let label_re = regex::Regex::new(r"(?m)^(?:Highlights|Text|Summary):[ \t]*\r?\n?").unwrap();
    let raw = if let Some(m) = label_re.find(block) {
        block[m.end()..].to_owned()
    } else {
        block
            .lines()
            .filter(|line| !line.starts_with("Published:") && !line.starts_with("Author:"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let joined = raw
        .lines()
        .filter(|line| {
            let t = line.trim();
            !(t.len() >= 3 && t.bytes().all(|b| b == b'-'))
        })
        .map(|line| if line.trim() == "..." { "…" } else { line })
        .collect::<Vec<_>>()
        .join(" ");
    cap_excerpt(&joined, 800)
}

fn has_exa_metadata_next(rest: &str) -> bool {
    let after_nl = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .unwrap_or("");
    ["Published:", "Author:", "Highlights:", "Text:", "Summary:"]
        .iter()
        .any(|prefix| after_nl.starts_with(prefix))
}

pub(super) fn exa(q: &Query, bytes: &[u8]) -> Result<Outcome> {
    let body = std::str::from_utf8(bytes).map_err(|_| "Invalid Exa response")?;
    let data = parse_sse_jsonrpc(body).ok_or("Missing Exa response")?;
    let result = &data["result"];
    let text = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p.get("type").and_then(Value::as_str).is_none_or(|t| t == "text"))
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let error = !data["error"].is_null() || result["isError"] == true;
    let err_msg = data["error"]["message"].as_str().unwrap_or(&text);
    if result["_meta"]["ai.exa/rateLimited"] == true || (error && is_rate_limit_text(err_msg)) {
        cooldown();
        return Ok(Outcome::Capacity);
    }
    if error || data["id"] != 1 {
        return Err("Exa free search rejected the request".into());
    }
    let header = regex::Regex::new(r"(?m)^Title:[ \t]*(.*?)\r?\nURL:[ \t]*(\S+)[ \t]*\r?$").unwrap();
    let loose: Vec<_> = header.captures_iter(&text).take(256).collect();
    let strict: Vec<_> = loose
        .iter()
        .filter(|c| has_exa_metadata_next(&text[c.get(0).unwrap().end()..]))
        .collect();
    let chosen: Vec<&_> = if !strict.is_empty() {
        strict
    } else {
        loose.iter().collect()
    };
    let mut found = Evidence::default();
    for (idx, hit) in chosen.iter().enumerate() {
        let start = hit.get(0).unwrap().end();
        let end = chosen.get(idx + 1).map_or(text.len(), |c| c.get(0).unwrap().start());
        let desc = describe_exa_block(&text[start..end]);
        let url = &hit[2];
        let title = hit[1].trim();
        found.hit(q, url, if title.is_empty() { url } else { title }, &desc);
    }
    if found.hits.is_empty() && !found.excluded && !text.trim().is_empty() && !is_no_results_text(&text) {
        if is_rate_limit_text(&text) {
            cooldown();
            return Ok(Outcome::Capacity);
        }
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

fn is_challenge_tag(name: &[u8], attr: impl Fn(&[u8]) -> String) -> bool {
    let id = attr(b"id");
    let class = attr(b"class");
    match name {
        b"form" => {
            id.contains("challenge-form")
                || class.contains("anomaly-modal")
                || attr(b"action").contains("anomaly")
                || attr(b"action").contains("captcha")
        }
        b"script" => attr(b"src").contains("anomaly.js"),
        b"iframe" => {
            let src = attr(b"src");
            src.contains("captcha") || src.contains("anomaly")
        }
        b"div" | b"section" => {
            id.contains("anomaly-modal")
                || class.contains("anomaly-modal")
                || class.contains("g-recaptcha")
                || class.contains("h-captcha")
        }
        _ => false,
    }
}

pub(super) fn duck(q: &Query, bytes: &[u8]) -> Result<Evidence> {
    let html = std::str::from_utf8(bytes).map_err(|_| "Invalid DuckDuckGo response")?;
    let mut evidence = Evidence::default();
    let mut current = None;
    let mut pending: Option<(String, String)> = None;
    let mut text = String::new();
    let mut challenge = false;
    let mut emitter = DefaultEmitter::<()>::default();
    emitter.naively_switch_states(true);
    for token in Tokenizer::new_with_emitter(html, emitter) {
        match token.map_err(|_| "DuckDuckGo HTML read failed")? {
            Token::StartTag(tag) => {
                if is_challenge_tag(tag.name.0.as_slice(), |k| {
                    tag.attributes
                        .get(k)
                        .map(|v| String::from_utf8_lossy(v).to_ascii_lowercase())
                        .unwrap_or_default()
                }) {
                    challenge = true;
                }
                if tag.name.0.as_slice() == b"a" {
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
    if challenge {
        return Err("DuckDuckGo challenge; search stopped".into());
    }
    if let Some((url, title)) = pending {
        evidence.hit(q, &url, &title, "");
    }
    let lower = html.to_ascii_lowercase();
    if evidence.hits.is_empty() && !evidence.excluded {
        if lower.contains("unusual traffic") || lower.contains("anomaly in the request") {
            return Err("DuckDuckGo challenge; search stopped".into());
        }
        if !lower.contains("no-results") && !lower.contains("no results found") {
            return Err("DuckDuckGo returned no recognizable search page".into());
        }
    }
    Ok(evidence)
}

#[test]
fn duck_decodes_links_without_browsing_them_and_rejects_challenges() {
    let q = Query::parse(&json!({"query":"captcha"})).unwrap();
    let html = br#"<input value="captcha"><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2Fa">How CAPTCHA works</a><a class="result__snippet">Handles unusual traffic</a>"#;
    let e = duck(&q, html).unwrap();
    assert_eq!(
        e.hits[0],
        json!({"title":"How CAPTCHA works","url":"https://example.org/a","description":"Handles unusual traffic"})
    );
    let chall = br#"<form id="challenge-form"><a class="result__a" href="https://example.org/x">Incidental</a></form>"#;
    assert!(duck(&q, chall).is_err());
}

#[test]
fn exa_free_prefers_strict_blocks_supports_plain_excerpts_and_multiline_sse_capacity() {
    let q = Query::parse(&json!({"query":"rust","allowed_domains":["allowed.test"]})).unwrap();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "content": [{
                "type": "text",
                "text": "Title: Outer\nURL: https://denied.test/doc\nPublished: 2026-01-01\nHighlights:\nTitle: Quoted\nURL: https://allowed.test/quoted\nText inside denied doc"
            }]
        }
    })
    .to_string();
    let Outcome::Found(ev) = exa(&q, payload.as_bytes()).unwrap() else {
        panic!("expected Found");
    };
    assert!(ev.hits.is_empty() && ev.excluded);

    let plain_q = Query::parse(&json!({"query":"rust"})).unwrap();
    let plain = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "content": [{
                "type": "text",
                "text": "Title: Plain\nURL: https://example.org/p\nPublished: 2026-01-01\nUnlabelled excerpt line."
            }]
        }
    })
    .to_string();
    let Outcome::Found(ev) = exa(&plain_q, plain.as_bytes()).unwrap() else {
        panic!("expected Found");
    };
    assert_eq!(ev.hits[0]["description"], "Unlabelled excerpt line.");

    let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\ndata: \"result\":{\"content\":[{\"type\":\"text\",\"text\":\"You've hit Exa's free MCP rate limit.\"}]}}\n\n";
    assert!(matches!(exa(&plain_q, sse.as_bytes()).unwrap(), Outcome::Capacity));
}
