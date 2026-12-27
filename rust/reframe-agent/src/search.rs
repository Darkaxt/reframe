//! WebSearchTool and providers/types.ts, https://github.com/Twigpine/openclaude @ 2fb88b8.
use super::*;
use std::time::{Duration, Instant};
use uriparse::URI;
mod adapters;
mod controls;
mod dispatch;
mod store;
mod wire;
pub(super) use controls::command;
pub(super) use dispatch::{invoke, schema};
mod route;
pub(super) use route::trusted_options;
use route::{Config, Outcome, Request};

type Result<T> = std::result::Result<T, String>;

#[derive(Debug)]
struct Query {
    text: String,
    allow: Vec<String>,
    block: Vec<String>,
}

impl Query {
    fn parse(input: &Value) -> Result<Self> {
        if input.as_object().is_none_or(|o| {
            o.keys()
                .any(|k| !matches!(k.as_str(), "query" | "allowed_domains" | "blocked_domains"))
        }) {
            return Err("Expected WebSearch query and optional domain filters only".into());
        }
        let text = input["query"].as_str().unwrap_or_default().trim();
        if text.chars().count() < 2 || text.len() > 16384 || text.chars().any(char::is_control) {
            return Err("WebSearch requires at least two characters and at most 16 KiB of plain text".into());
        }
        let domains = |v: &Value| -> Result<Vec<String>> {
            if v.is_null() {
                return Ok(Vec::new());
            }
            v.as_array()
                .ok_or("Expected a list of domains")?
                .iter()
                .map(|d| {
                    let name = d.as_str().unwrap_or_default().trim().to_ascii_lowercase();
                    if !web::domain(&name) {
                        return Err("Invalid WebSearch domain".into());
                    }
                    Ok(name)
                })
                .collect()
        };
        let allow = domains(&input["allowed_domains"])?;
        let block = domains(&input["blocked_domains"])?;
        if !allow.is_empty() && !block.is_empty() {
            return Err("Specify allowed_domains or blocked_domains, not both".into());
        }
        Ok(Self {
            text: text.into(),
            allow,
            block,
        })
    }

    fn filtered(&self) -> bool {
        !self.allow.is_empty() || !self.block.is_empty()
    }

    fn source(&self, raw: &str) -> Option<String> {
        if raw.len() > 8192 || raw.contains(['\\', '\r', '\n', '\t']) {
            return None;
        }
        let url = URI::try_from(raw).ok()?;
        let host = url.host()?.to_string().to_ascii_lowercase();
        if !matches!(url.scheme().as_str().to_ascii_lowercase().as_str(), "http" | "https")
            || url.username().is_some()
            || url.password().is_some()
            || url.port() == Some(0)
            || !web::domain(&host)
        {
            return None;
        }
        let matches = |d: &str| host == d || host.strip_suffix(d).is_some_and(|s| s.ends_with('.'));
        if self.filtered()
            && (matches("vertexaisearch.cloud.google.com")
                || matches("googleusercontent.com")
                || matches("grounding-api-redirect.google.com")
                || matches("t.co")
                || matches("bit.ly")
                || (matches("duckduckgo.com") && url.path().to_string().trim_matches('/').eq_ignore_ascii_case("l"))
                || url.query().is_some_and(|query| {
                    let query: &str = query.as_ref();
                    query.split('&').any(|pair| {
                        let key = pair.split('=').next().unwrap_or_default();
                        matches!(
                            key.to_ascii_lowercase().as_str(),
                            "uddg" | "url" | "redirect" | "redirect_url" | "target"
                        )
                    })
                })
                || url
                    .path()
                    .to_string()
                    .split('/')
                    .any(|p| matches!(p, "url" | "redirect" | "grounding-api-redirect")))
        {
            return None;
        }
        if self.block.iter().any(|d| matches(d)) || (!self.allow.is_empty() && !self.allow.iter().any(|d| matches(d))) {
            return None;
        }
        Some(host)
    }
}

#[derive(Default, Debug)]
struct Evidence {
    hits: Vec<Value>,
    claims: Vec<String>,
    excluded: bool,
    searches: usize,
    calls: Vec<SearchCall>,
}

#[derive(Debug)]
struct SearchCall {
    id: String,
    query: String,
    sources: std::ops::Range<usize>,
}

impl Evidence {
    // Never render answer deltas. Only terminal evidence reaches the conversation.
    fn hit(&mut self, q: &Query, url: &str, title: &str, snippet: &str) -> bool {
        let Some(host) = q.source(url) else {
            self.excluded = true;
            return false;
        };
        if self.hits.iter().any(|h| h["url"] == url) {
            return true;
        }
        if self.hits.len() >= 256 {
            return false;
        }
        let title = clean(q, title, 512);
        let mut hit = json!({"url":url,"title":if title.is_empty() {host} else {title}});
        let snippet = clean(q, snippet, 4096);
        if !snippet.is_empty() {
            hit["description"] = snippet.into();
        }
        self.hits.push(hit);
        true
    }

    fn gemini(q: &Query, data: &Value) -> Result<Self> {
        let candidate = &data["candidates"][0];
        if !data["promptFeedback"]["blockReason"].is_null() || candidate["finishReason"] != "STOP" {
            return Err("Gemini search blocked or incomplete".into());
        }
        let meta = &candidate["groundingMetadata"];
        let chunks = meta["groundingChunks"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or("Gemini returned no web evidence")?;
        if chunks.len() > 1024 || meta["groundingSupports"].as_array().is_some_and(|a| a.len() > 1024) {
            return Err("Too many Gemini grounding records".into());
        }
        if !chunks
            .iter()
            .any(|c| c["web"]["uri"].as_str().is_some_and(|s| !s.is_empty()))
        {
            return Err("Gemini returned no web evidence".into());
        }
        let mut result = Self::default();
        let allowed: Vec<_> = chunks
            .iter()
            .map(|chunk| {
                let web = &chunk["web"];
                result.hit(
                    q,
                    web["uri"].as_str().unwrap_or_default(),
                    web["title"].as_str().unwrap_or_default(),
                    "",
                )
            })
            .collect();
        let mut spans = Vec::new();
        for support in meta["groundingSupports"].as_array().into_iter().flatten() {
            let segment = &support["segment"];
            // An unlocatable support may overlap any other claim. Retain links only.
            let (Some(part), Some(start), Some(end)) = (
                index(&segment["partIndex"], Some(0)),
                index(&segment["startIndex"], Some(0)),
                index(&segment["endIndex"], None),
            ) else {
                return Ok(result);
            };
            let Some(text) = candidate["content"]["parts"][part]["text"]
                .as_str()
                .and_then(|s| s.get(start..end))
            else {
                return Ok(result);
            };
            let valid = segment["text"].as_str().is_none_or(|s| s == text)
                && support["groundingChunkIndices"].as_array().is_some_and(|ids| {
                    !ids.is_empty()
                        && ids
                            .iter()
                            .all(|i| index(i, None).and_then(|n| allowed.get(n)) == Some(&true))
                });
            spans.push((part, start, end, text, valid));
        }
        for &(part, start, end, text, valid) in &spans {
            if valid
                && !spans
                    .iter()
                    .any(|&(p, a, b, _, ok)| !ok && part == p && start < b && a < end)
            {
                let claim = clean(q, text, 4096);
                if !claim.is_empty() && !result.claims.contains(&claim) {
                    result.claims.push(claim);
                }
            }
        }
        Ok(result)
    }
}

fn index(v: &Value, default: Option<usize>) -> Option<usize> {
    if v.is_null() {
        default
    } else {
        usize::try_from(v.as_u64()?).ok()
    }
}

fn clean(q: &Query, text: &str, limit: usize) -> String {
    if q.filtered()
        && (text.contains(['/', '\\', '[', ']', '<', '>', '@', ':'])
            || text.split_whitespace().any(|word| word.trim_matches('.').contains('.')))
    {
        return String::new();
    }
    text.trim().chars().filter(|c| !c.is_control()).take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grounding_drops_mixed_claims_not_independent_allowed_evidence() {
        let q =
            Query::parse(&json!({"query":"example", "blocked_domains":["BAD.test"],"allowed_domains":null})).unwrap();
        let body = json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"safe secret"}]},"groundingMetadata":{
            "groundingChunks":[{"web":{"uri":"https://ok.test/a#b","title":"[secret](https://bad.test)"}},
                {"web":{"uri":"https://sub.bad.test/"}},{"web":{"uri":"https://vertexaisearch.cloud.google.com/grounding-api-redirect/x","title":"ok.test"}}],
            "groundingSupports":[{"segment":{"endIndex":4},"groundingChunkIndices":[0]},
                {"segment":{"startIndex":5,"endIndex":11},"groundingChunkIndices":[0,1]},
                {"segment":{"startIndex":5,"endIndex":11},"groundingChunkIndices":[0]}]}}]});
        let e = Evidence::gemini(&q, &body).unwrap();
        assert_eq!(e.claims, ["safe"]);
        assert_eq!(e.hits, [json!({"url":"https://ok.test/a#b","title":"ok.test"})]);
        assert!(e.excluded);
        assert!(q
            .source("https://duckduckgo.com/l/?uddg=https%3A%2F%2Fbad.test")
            .is_none());
        assert!(q.source("https://notbad.test/").is_some());
        assert!(q.source("https://bad.test@ok.test/").is_none());
    }
}
