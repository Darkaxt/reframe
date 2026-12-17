//! OpenClaude src/services/api/codexShim.ts and src/utils/toolUseIds.ts
//! https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78
use serde_json::{json, Value};

fn ids(raw: &Value) -> (String, String) {
    let raw = raw.as_str().unwrap_or_default().trim();
    if raw.is_empty() {
        return ("fc_unknown".into(), "call_unknown".into());
    }
    let prefix = raw
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
        .next()
        .unwrap();
    let safe = if raw == prefix && raw.len() <= 59 {
        raw.to_owned()
    } else {
        let mut hash = raw
            .encode_utf16()
            .fold(0x811c9dc5u32, |h, c| (h ^ u32::from(c)).wrapping_mul(0x01000193));
        let mut suffix = String::new();
        loop {
            suffix.insert(0, char::from_digit(hash % 36, 36).unwrap());
            hash /= 36;
            if hash == 0 {
                break;
            }
        }
        let prefix = if prefix.is_empty() {
            "tool"
        } else {
            &prefix[..prefix.len().min(58 - suffix.len())]
        };
        format!("{prefix}_{suffix}")
    };
    if let Some(id) = safe.strip_prefix("call_") {
        (format!("fc_{id}"), safe)
    } else if let Some(id) = safe.strip_prefix("fc_") {
        (safe.clone(), format!("call_{id}"))
    } else {
        (format!("fc_{safe}"), safe)
    }
}

fn output(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    let Some(blocks) = content.as_array() else {
        return content.to_string();
    };
    blocks
        .iter()
        .filter_map(|b| match b["type"].as_str() {
            Some("tool_reference") => Some(format!(
                "Tool \"{}\" is now loaded and available to call.",
                b["tool_name"].as_str()?
            )),
            Some("image") => Some(format!("[Image]({})", b["source"]["url"].as_str()?)),
            _ => b["text"].as_str().map(str::to_owned),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn input(messages: &[Value]) -> Vec<Value> {
    let mut items = Vec::new();
    for row in messages {
        let m = row.get("message").unwrap_or(row);
        let assistant = matches!(m["role"].as_str(), Some("assistant" | "model"));
        let role = if assistant { "assistant" } else { "user" };
        let kind = if assistant { "output_text" } else { "input_text" };
        let mut parts = Vec::new();
        let mut calls = Vec::new();
        if let Some(s) = m["content"].as_str() {
            parts.push(json!({"type":kind,"text":s}));
        }
        for b in m["content"].as_array().into_iter().flatten() {
            match b["type"].as_str() {
                Some("tool_result") if !assistant => {
                    let (_, call) = ids(&b["tool_use_id"]);
                    let mut text = output(&b["content"]);
                    if b["is_error"] == true {
                        text.insert_str(0, "Error: ");
                    }
                    items.push(json!({"type":"function_call_output","call_id":call,"output":text}));
                }
                Some("tool_use") if assistant => {
                    let (id, call) = ids(&b["id"]);
                    let args = match b.get("input") {
                        Some(Value::String(s)) => s.clone(),
                        None | Some(Value::Null) => "{}".into(),
                        Some(v) => v.to_string(),
                    };
                    calls.push(json!({"type":"function_call","id":id,"call_id":call,"name":b["name"].as_str().unwrap_or("tool"),"arguments":args}));
                }
                Some("image") if !assistant => {
                    let src = &b["source"];
                    let url = match src["type"].as_str() {
                        Some("base64") => format!(
                            "data:{};base64,{}",
                            src["media_type"].as_str().unwrap_or_default(),
                            src["data"].as_str().unwrap_or_default()
                        ),
                        Some("url") => src["url"].as_str().unwrap_or_default().to_owned(),
                        _ => continue,
                    };
                    parts.push(json!({"type":"input_image","image_url":url}));
                }
                Some("thinking") if !assistant => {
                    if let Some(s) = b["thinking"].as_str() {
                        parts.push(json!({"type":kind,"text":format!("<thinking>{s}</thinking>")}));
                    }
                }
                Some("thinking" | "image" | "tool_use" | "tool_result") => (),
                _ => {
                    if let Some(s) = b["text"].as_str() {
                        parts.push(json!({"type":kind,"text":s}));
                    }
                }
            }
        }
        if !parts.is_empty() {
            items.push(json!({"type":"message","role":role,"content":parts}));
        }
        items.extend(calls);
    }
    if items.is_empty() {
        items.push(json!({"type":"message","role":"user","content":[{"type":"input_text","text":""}]}));
    }
    items
}

pub fn request(params: &Value, effort: Option<&str>) -> Result<Value, String> {
    let messages = params["messages"].as_array().ok_or("Missing messages")?;
    let mut body = json!({"model":params["model"],"input":input(messages),"store":false,"stream":true});
    let system = match &params["system"] {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .filter(|s| !s.starts_with("x-anthropic-billing-header"))
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    };
    if !system.is_empty() {
        body["instructions"] = json!(system);
    }
    let choice = &params["tool_choice"];
    match choice["type"].as_str() {
        Some("auto" | "none") => body["tool_choice"] = choice["type"].clone(),
        Some("any") => body["tool_choice"] = json!("required"),
        Some("tool") if choice["name"].is_string() => {
            body["tool_choice"] = json!({"type":"function","name":choice["name"]})
        }
        _ => (),
    }
    let tools = crate::codex_schema::tools(params["tools"].as_array().map(Vec::as_slice).unwrap_or_default());
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
        body["parallel_tool_calls"] = json!(true);
        if body["tool_choice"].is_null() {
            body["tool_choice"] = json!("auto");
        }
    }
    if let Some(level) = effort {
        body["reasoning"] = json!({"effort":level});
    }
    // stableStringifyJson: preserve array order and the full tool history, sort object keys only.
    body.sort_all_objects();
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translates_wrapped_messages_and_parallel_history_without_compression() {
        let p = json!({"model":"gpt-test","system":[{"type":"text","text":"x-anthropic-billing-header: excluded"},{"type":"text","text":"guide"}],"messages":[
            {"message":{"role":"user","content":"hello"}},
            {"role":"assistant","content":[{"type":"text","text":"Working..."},{"type":"tool_use","id":"call_123","name":"search","input":{"q":"x"}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"call_123","content":[{"type":"text","text":"first"},{"type":"text","text":"second"}]}]}]});
        assert_eq!(
            request(&p, Some("high")).unwrap(),
            json!({"model":"gpt-test","instructions":"guide","reasoning":{"effort":"high"},"stream":true,"store":false,"input":[
            {"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]},
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":"Working..."}]},
            {"type":"function_call","id":"fc_123","call_id":"call_123","name":"search","arguments":"{\"q\":\"x\"}"},
            {"type":"function_call_output","call_id":"call_123","output":"first\nsecond"}]})
        );
    }
    #[test]
    fn signed_ids_are_bounded_distinct_and_paired() {
        let a = ids(&json!("toolu_vertex_x~~sig~~a"));
        let b = ids(&json!("toolu_vertex_x~~sig~~b"));
        assert_ne!(a, b);
        assert!(!a.1.contains('~'));
        assert_eq!(a.0, format!("fc_{}", a.1));
        assert!(ids(&json!("a".repeat(200))).0.len() <= 64);
    }
}
