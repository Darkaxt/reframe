//! Native search requests and terminal evidence, adapted from OpenClaude WebSearchTool.ts @ 2fb88b8.
use super::*;

#[allow(unsafe_code)]
fn timezone() -> Option<String> {
    use windows_sys::Win32::{
        Foundation::FreeLibrary,
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    };
    if let Ok(zone) = std::env::var("TZ") {
        if zone.contains('/') || zone == "UTC" {
            return Some(zone);
        }
    }
    // SAFETY: resolve only the Windows ICU C API from System32; copy its UTF-16
    // output before releasing the module. Older systems may lack the export.
    unsafe {
        let module = LoadLibraryExW(
            windows_sys::w!("icu.dll"),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return None;
        }
        let mut buf = [0u16; 128];
        let mut status = 0i32;
        let n = GetProcAddress(module, c"ucal_getDefaultTimeZone".as_ptr().cast()).map(|addr| {
            let get: unsafe extern "C" fn(*mut u16, i32, *mut i32) -> i32 = std::mem::transmute(addr);
            get(buf.as_mut_ptr(), buf.len() as i32, &mut status)
        });
        FreeLibrary(module);
        if status > 0 {
            return None;
        }
        String::from_utf16(buf.get(..usize::try_from(n?).ok()?)?).ok()
    }
}

pub(super) fn native(provider: &Provider, cfg: &Config, q: &Query) -> Result<Request> {
    let mut r = match provider.name.as_str() {
        "chatgpt" => {
            let mut r = Request::new("chatgpt", "https://chatgpt.com/backend-api/codex/responses", cfg);
            let mut tool = json!({"type":"web_search"});
            if !q.allow.is_empty() {
                tool["filters"] = json!({"allowed_domains":q.allow});
            }
            if let Some(tz) = timezone() {
                if tz.len() < 80
                    && (tz.contains('/') || tz == "UTC")
                    && tz.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_+/".contains(&b))
                {
                    tool["user_location"] = json!({"type":"approximate","timezone":tz});
                }
            }
            let mut body = json!({"model":provider.model,"instructions":"Search the web for the user query and return a concise factual answer. Include source URLs in the response.","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":q.terms(false)}]}],"tools":[tool],"tool_choice":"required","include":["web_search_call.action.sources"],"store":false,"stream":true});
            if let Some(level) = &provider.effort {
                body["reasoning"] = json!({"effort":level});
            }
            r.post(body);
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

fn record(e: &mut Evidence, q: &Query, id: &str, query: Option<&str>, start: usize) -> Result<()> {
    if e.calls.len() >= 64 {
        return Err("Too many native searches".into());
    }
    let query = query
        .filter(|_| !q.filtered())
        .map(|s| clean(q, s, 512))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| q.text.chars().take(512).collect());
    let id = if !id.is_empty() && id.len() <= 128 && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    {
        id.to_owned()
    } else {
        format!("search-{}", e.calls.len() + 1)
    };
    if e.calls.iter().any(|call| call.id == id) {
        return Err("Repeated native search ID".into());
    }
    e.calls.push(SearchCall {
        id,
        query,
        sources: start..e.hits.len(),
    });
    Ok(())
}

fn sources(e: &mut Evidence, q: &Query, item: &Value) {
    for list in [&item["action"]["sources"], &item["sources"], &item["result"]["sources"]] {
        for hit in list.as_array().into_iter().flatten() {
            source(e, q, hit);
        }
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
                let start = e.hits.len();
                sources(&mut e, q, item);
                record(
                    &mut e,
                    q,
                    item["id"].as_str().unwrap_or_default(),
                    item["action"]["query"].as_str(),
                    start,
                )?;
            }
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    if part["type"] == "refusal" {
                        return Err("Native web search refused".into());
                    }
                    sources(&mut e, q, part);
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
    if let [only] = e.calls.as_mut_slice() {
        only.sources = 0..e.hits.len();
    }
    if e.hits.is_empty() {
        e.claims.clear();
    } else if e.claims.is_empty() && !q.filtered() {
        if let Some(text) = data["output_text"].as_str() {
            e.claims.push(clean(q, text, 16384));
        }
    }
    Ok(e)
}

#[cfg(test)]
fn decode(q: &Query, provider: &str, bytes: &[u8]) -> Result<Evidence> {
    stream(q, provider, bytes, |_| Ok(()), |_, _, _| Ok(()))
}

fn codex_progress(
    q: &Query,
    event: &Value,
    result: &mut Evidence,
    progress: &mut impl FnMut(&SearchCall, usize, bool) -> Result<()>,
) -> Result<bool> {
    match event["type"].as_str() {
        Some("response.output_item.added") if event["item"]["type"] == "web_search_call" => {
            let item = &event["item"];
            announce(
                q,
                item["id"].as_str().unwrap_or_default(),
                item["action"]["query"].as_str(),
                result.searches + 1,
                progress,
            )?;
        }
        Some("response.output_item.done") if event["item"]["type"] == "web_search_call" => {
            let item = &event["item"];
            let call = codex(q, &json!({"status":"completed","output":[item]}))?;
            if result.searches >= 64 {
                return Err("Too many native searches".into());
            }
            result.searches += 1;
            if item["id"].as_str().is_some_and(|s| !s.is_empty()) && !call.hits.is_empty() {
                progress(&call.calls[0], result.searches, true)?;
            }
        }
        Some("response.completed") => {
            *result = codex(q, &event["response"])?;
            for (i, call) in result.calls.iter().enumerate() {
                progress(call, i + 1, true)?;
            }
            return Ok(true);
        }
        _ => {}
    }
    Ok(false)
}

fn announce(
    q: &Query,
    id: &str,
    query: Option<&str>,
    step: usize,
    progress: &mut impl FnMut(&SearchCall, usize, bool) -> Result<()>,
) -> Result<()> {
    if let Some(query) = query {
        let mut preview = Evidence::default();
        record(&mut preview, q, id, Some(query), 0)?;
        if preview.calls[0].id == id {
            progress(&preview.calls[0], step, false)?;
        }
    }
    Ok(())
}

fn next_event(
    reader: &mut std::io::BufReader<std::io::Take<impl std::io::Read>>,
    check: &impl Fn(&[u8]) -> Result<()>,
) -> Result<Option<Value>> {
    use std::io::BufRead;
    let mut buffer = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|_| "Incomplete native search stream")?;
        if reader.get_ref().limit() == 0 {
            return Err("Oversized native search stream".into());
        }
        if n == 0 && buffer.is_empty() {
            return Ok(None);
        }
        let line = line.trim_end_matches(['\r', '\n']);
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
        check(buffer.as_bytes())?;
        return serde_json::from_str(&buffer)
            .map(Some)
            .map_err(|_| "Malformed native search event".into());
    }
}

pub(super) fn stream(
    q: &Query,
    provider: &str,
    reader: impl std::io::Read,
    check: impl Fn(&[u8]) -> Result<()>,
    mut progress: impl FnMut(&SearchCall, usize, bool) -> Result<()>,
) -> Result<Evidence> {
    use std::io::BufReader;
    const LIMIT: u64 = 10 * 1024 * 1024;
    let mut reader = BufReader::new(reader.take(LIMIT + 1));
    let mut result = Evidence::default();
    let mut calls = HashMap::new();
    let mut inputs = HashMap::<u64, String>::new();
    let mut seen = HashSet::new();
    let mut stop = false;
    let mut done = false;
    let mut text = String::new();
    while let Some(event) = next_event(&mut reader, &check)? {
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
            done = codex_progress(q, &event, &mut result, &mut progress)?;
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
                        let index = event["index"].as_u64().unwrap_or_default();
                        inputs.insert(index, id.to_owned());
                        calls.insert(
                            id.to_owned(),
                            (block["input"]["query"].as_str().map(str::to_owned), String::new()),
                        );
                        result.searches += 1;
                        announce(q, id, block["input"]["query"].as_str(), result.searches, &mut progress)?;
                    }
                    Some("web_search_tool_result") => {
                        let id = block["tool_use_id"].as_str().unwrap_or_default();
                        let (query, fragments) = calls.remove(id).ok_or("Unmatched native search result")?;
                        check(fragments.as_bytes())?;
                        let query = if fragments.is_empty() {
                            query
                        } else {
                            serde_json::from_str::<Value>(&fragments).map_err(|_| "Malformed native query")?["query"]
                                .as_str()
                                .map(str::to_owned)
                        };
                        let start = result.hits.len();
                        for hit in block["content"]
                            .as_array()
                            .ok_or("Native web search returned an error")?
                        {
                            if hit["type"] != "web_search_result" {
                                return Err("Invalid native web search result".into());
                            }
                            source(&mut result, q, hit);
                        }
                        record(&mut result, q, id, query.as_deref(), start)?;
                        progress(result.calls.last().unwrap(), result.calls.len(), true)?;
                    }
                    Some("text") => text.push_str(block["text"].as_str().unwrap_or_default()),
                    Some("thinking" | "redacted_thinking") => {}
                    _ => return Err("Unexpected native search block".into()),
                }
            }
            "content_block_delta" if event["delta"]["type"] == "input_json_delta" => {
                let index = event["index"].as_u64().unwrap_or_default();
                let (_, fragments) = inputs
                    .get(&index)
                    .and_then(|id| calls.get_mut(id))
                    .ok_or("Missing native query ID")?;
                fragments.push_str(
                    event["delta"]["partial_json"]
                        .as_str()
                        .ok_or("Invalid query fragment")?,
                );
                if fragments.len() > 32768 {
                    return Err("Oversized native query".into());
                }
                if fragments.trim_end().ends_with('}') {
                    if let Ok(input) = serde_json::from_str::<Value>(fragments) {
                        check(fragments.as_bytes())?;
                        announce(
                            q,
                            &inputs[&index],
                            input["query"].as_str(),
                            result.searches,
                            &mut progress,
                        )?;
                    }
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
        check(text.as_bytes())?;
        result.claims.push(clean(q, &text, 16384));
    }
    Ok(result)
}

#[test]
fn native_progress_precedes_terminal_validation_and_keeps_each_query() {
    let q = Query::parse(&json!({"query":"outer"})).unwrap();
    let mut bytes = String::new();
    for (index, id) in ["first", "second"].iter().enumerate() {
        for event in [
            json!({"type":"content_block_start","index":index,"content_block":{"type":"server_tool_use","name":"web_search","id":id}}),
            json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":json!({"query":format!("query {id}")}).to_string()}}),
            json!({"type":"content_block_start","content_block":{"type":"web_search_tool_result","tool_use_id":id,"content":[{"type":"web_search_result","url":format!("https://example.org/{id}")}]}}),
        ] {
            bytes.push_str(&format!("data: {event}\n\n"));
        }
    }
    let mut seen = Vec::new();
    let result = stream(
        &q,
        "anthropic",
        bytes.as_bytes(),
        |_| Ok(()),
        |call, step, complete| {
            seen.push((step, call.query.clone(), complete));
            Ok(())
        },
    );
    assert!(result.is_err());
    assert_eq!(
        seen,
        [
            (1, "query first".to_owned(), false),
            (1, "query first".to_owned(), true),
            (2, "query second".to_owned(), false),
            (2, "query second".to_owned(), true)
        ]
    );
    let e=codex(&q,&json!({"status":"completed","output_text":"summary","output":[{"type":"web_search_call","status":"completed"},{"type":"message","content":[{"sources":[{"url":"https://example.org/"}]}]}]})).unwrap();
    assert_eq!(e.claims, ["summary"]);
    assert_eq!(e.calls[0].sources, 0..1);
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
