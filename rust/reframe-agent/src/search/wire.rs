//! Native search requests and terminal evidence, adapted from OpenClaude WebSearchTool.ts @ 2fb88b8.
use super::*;

pub(super) fn native(provider: &Provider, cfg: &Config, q: &Query) -> Result<Request> {
    let mut r = match provider.name.as_str() {
        "chatgpt" => {
            let mut r = Request::new("chatgpt", "https://chatgpt.com/backend-api/codex/responses", cfg);
            let mut tool = json!({"type":"web_search"});
            if !q.allow.is_empty() {
                tool["filters"] = json!({"allowed_domains":q.allow});
            }
            if let Ok(tz) = std::env::var("TZ") {
                if tz.len() < 80
                    && tz.contains('/')
                    && tz.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_+/".contains(&b))
                {
                    tool["user_location"] = json!({"type":"approximate","timezone":tz});
                }
            }
            r.post(json!({"model":provider.model,"instructions":"Search the web for the user query and return a concise factual answer. Include source URLs in the response.","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":q.terms(false)}]}],"tools":[tool],"tool_choice":"required","include":["web_search_call.action.sources"],"store":false,"stream":true}));
            r
        }
        "anthropic" => {
            let mut r = Request::new("anthropic", "https://api.anthropic.com/v1/messages", cfg);
            let mut tool = json!({"type":"web_search_20250305","name":"web_search","max_uses":15});
            if !q.allow.is_empty() {
                tool["allowed_domains"] = json!(q.allow);
            }
            if !q.block.is_empty() {
                tool["blocked_domains"] = json!(q.block);
            }
            r.post(json!({"model":provider.model,"max_tokens":4096,"stream":true,"messages":[{"role":"user","content":q.text}],"tools":[tool],"tool_choice":{"type":"tool","name":"web_search"}}));
            r
        }
        _ => return Err("Native web search is not available".into()),
    };
    r.header("accept", "text/event-stream");
    Ok(r)
}

fn source(e: &mut Evidence, q: &Query, data: &Value) {
    if let Some(url) = data["url"].as_str() {
        e.hit(q, url, data["title"].as_str().unwrap_or_default(), "");
    }
}

fn codex(q: &Query, data: &Value) -> Result<Evidence> {
    if data["status"] != "completed" || !data["error"].is_null() {
        return Err("Incomplete native web search".into());
    }
    let mut e = Evidence::default();
    for item in data["output"].as_array().ok_or("Missing native search output")? {
        match item["type"].as_str() {
            Some("web_search_call") => {
                if item["status"] != "completed" || !item["error"].is_null() || !item["action"]["error"].is_null() {
                    return Err("Native web search failed".into());
                }
                e.searches += 1;
                for list in [&item["action"]["sources"], &item["sources"], &item["result"]["sources"]] {
                    for hit in list.as_array().into_iter().flatten() {
                        source(&mut e, q, hit);
                    }
                }
            }
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    if part["type"] == "refusal" {
                        return Err("Native web search refused".into());
                    }
                    for hit in part["annotations"].as_array().into_iter().flatten() {
                        if hit["type"] == "url_citation" {
                            source(&mut e, q, hit);
                        }
                    }
                    if !q.filtered() {
                        if let Some(text) = part["text"].as_str() {
                            e.claims.push(clean(q, text, 16384));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if e.searches == 0 {
        return Err("The model returned text without searching".into());
    }
    if e.hits.is_empty() {
        e.claims.clear();
    }
    Ok(e)
}

pub(super) fn decode(q: &Query, provider: &str, bytes: &[u8]) -> Result<Evidence> {
    let raw = std::str::from_utf8(bytes).map_err(|_| "Invalid native search stream")?;
    let mut result = Evidence::default();
    let mut calls = HashSet::new();
    let mut seen = HashSet::new();
    let mut stop = false;
    let mut done = false;
    let mut text = String::new();
    let mut buffer = String::new();
    for line in raw.lines().chain(std::iter::once("")) {
        if let Some(fragment) = line.strip_prefix("data:") {
            buffer.push_str(fragment.trim_start());
            buffer.push('\n');
            continue;
        }
        if !line.is_empty() || buffer.is_empty() {
            continue;
        }
        if buffer.trim() == "[DONE]" {
            buffer.clear();
            continue;
        }
        let event: Value = serde_json::from_str(&buffer).map_err(|_| "Malformed native search event")?;
        buffer.clear();
        let kind = event["type"].as_str().ok_or("Missing search event type")?;
        if done
            || matches!(
                kind,
                "error"
                    | "response.failed"
                    | "response.incomplete"
                    | "response.refusal.delta"
                    | "response.web_search_call.failed"
            )
        {
            return Err("Native web search failed or refused".into());
        }
        if provider == "chatgpt" {
            if kind == "response.output_item.done"
                && event["item"]["type"] == "web_search_call"
                && event["item"]["status"] != "completed"
            {
                return Err("Native web search call failed".into());
            }
            if kind == "response.completed" {
                result = codex(q, &event["response"])?;
                done = true;
            }
            continue;
        }
        match kind {
            "content_block_start" => {
                let block = &event["content_block"];
                match block["type"].as_str() {
                    Some("server_tool_use") if block["name"] == "web_search" => {
                        let id = block["id"].as_str().ok_or("Missing native search ID")?;
                        if id.is_empty() || result.searches >= 15 || !seen.insert(id.to_owned()) {
                            return Err("Invalid native search ID or count".into());
                        }
                        calls.insert(id.to_owned());
                        result.searches += 1;
                    }
                    Some("web_search_tool_result") => {
                        if !calls.remove(block["tool_use_id"].as_str().unwrap_or_default()) {
                            return Err("Unmatched native search result".into());
                        }
                        for hit in block["content"]
                            .as_array()
                            .ok_or("Native web search returned an error")?
                        {
                            if hit["type"] != "web_search_result" {
                                return Err("Invalid native web search result".into());
                            }
                            source(&mut result, q, hit);
                        }
                    }
                    Some("text") => text.push_str(block["text"].as_str().unwrap_or_default()),
                    Some("thinking" | "redacted_thinking") => {}
                    _ => return Err("Unexpected native search block".into()),
                }
            }
            "content_block_delta" if event["delta"]["type"] == "text_delta" => {
                text.push_str(event["delta"]["text"].as_str().unwrap_or_default())
            }
            "message_delta" => stop = event["delta"]["stop_reason"] == "end_turn",
            "message_stop" => done = stop && calls.is_empty() && result.searches > 0,
            _ => {}
        }
    }
    if !done {
        return Err("Incomplete native search stream".into());
    }
    if !q.filtered() && !text.is_empty() && !result.hits.is_empty() {
        result.claims.push(clean(q, &text, 16384));
    }
    Ok(result)
}

#[test]
fn native_blocks_require_paired_results_and_end_turn() {
    let q = Query::parse(&json!({"query":"example","blocked_domains":["bad.test"]})).unwrap();
    let events = [
        json!({"type":"content_block_start","content_block":{"type":"server_tool_use","name":"web_search","id":"s1"}}),
        json!({"type":"content_block_start","content_block":{"type":"web_search_tool_result","tool_use_id":"s1","content":[{"type":"web_search_result","url":"https://ok.test/"},{"type":"web_search_result","url":"https://bad.test/"}]}}),
        json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"unattributed"}}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        json!({"type":"message_stop"}),
    ];
    let stream = |items: &[Value]| items.iter().map(|v| format!("data: {v}\r\n\r\n")).collect::<String>();
    let e = decode(&q, "anthropic", stream(&events).as_bytes()).unwrap();
    assert_eq!(e.searches, 1);
    assert_eq!(e.hits.len(), 1);
    assert!(e.claims.is_empty());
    assert!(decode(&q, "anthropic", stream(&events[..4]).as_bytes()).is_err());
    let mut failed = events;
    failed[1]["content_block"]["content"] = json!({"type":"web_search_tool_result_error"});
    assert!(decode(&q, "anthropic", stream(&failed).as_bytes()).is_err());
}

#[test]
fn terminal_success_cannot_hide_a_failed_or_missing_search() {
    let q = Query::parse(&json!({"query":"example","allowed_domains":["example.org"]})).unwrap();
    let reply = |items: Value| {
        format!(
            "data: {}\n\n",
            json!({"type":"response.completed","response":{"status":"completed","output":items}})
        )
    };
    let message = json!({"type":"message","content":[{"type":"output_text","text":"unattributed","annotations":[{"type":"url_citation","url":"https://example.org"}]}]});
    assert!(decode(&q, "chatgpt", reply(json!([message])).as_bytes()).is_err());
    assert!(decode(
        &q,
        "chatgpt",
        reply(json!([{"type":"web_search_call","status":"failed"},message])).as_bytes()
    )
    .is_err());
    let e = decode(
        &q,
        "chatgpt",
        reply(json!([{"type":"web_search_call","status":"completed"},message])).as_bytes(),
    )
    .unwrap();
    assert_eq!(e.hits.len(), 1);
    assert!(e.claims.is_empty());
}
