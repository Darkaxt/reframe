// Gemini SSE translation inspired by openclaude: https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78
use serde_json::{json, Value};
use std::{collections::HashMap, io::BufRead};

const MAX_WIRE: usize = 32 * 1024 * 1024;
const MAX_EVENT: usize = 2 * 1024 * 1024;
const MAX_BLOCKS: usize = 4096;

fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v[key].as_str().ok_or_else(|| format!("missing or invalid {key}"))
}

fn array<'a>(v: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    v[key].as_array().ok_or_else(|| format!("missing or invalid {key}"))
}

fn validate_tools(blocks: &[Value]) -> Result<(), String> {
    let mut ids = std::collections::HashSet::new();
    for b in blocks.iter().filter(|b| b["type"] == "tool_use") {
        let id = string(b, "id")?;
        if id.is_empty() || string(b, "name")?.is_empty() || !b["input"].is_object() || !ids.insert(id) {
            return Err("malformed or duplicate tool call".into());
        }
    }
    Ok(())
}

fn append(v: &mut Value, suffix: &str) -> Result<(), String> {
    if let Value::String(s) = v {
        s.push_str(suffix);
        Ok(())
    } else {
        Err("delta does not match content block".into())
    }
}

#[derive(Default)]
struct Stream {
    message: Value,
    blocks: Vec<Value>,
    open: Option<(usize, String)>,
    stop: Option<String>,
    done: bool,
    gemini_tool: Option<(usize, String)>,
}

impl Stream {
    fn push(&mut self, block: Value) -> Result<(), String> {
        if self.blocks.len() >= MAX_BLOCKS {
            return Err("too many content blocks".into());
        }
        self.blocks.push(block);
        Ok(())
    }

    fn anthropic(&mut self, v: Value, emit: &mut dyn FnMut(&str) -> Result<(), String>) -> Result<(), String> {
        let kind = string(&v, "type")?;
        if kind == "ping" {
            return Ok(());
        }
        if kind == "error" {
            return Err("Anthropic returned a stream error".into());
        }
        if self.done || (self.message.is_null() && kind != "message_start") {
            return Err("unexpected Anthropic event order".into());
        }
        match kind {
            "message_start" if self.message.is_null() => {
                self.message = v["message"].clone();
                if self.message["type"] != "message"
                    || self.message["role"] != "assistant"
                    || !array(&self.message, "content")?.is_empty()
                    || !self.message["usage"].is_object()
                {
                    return Err("invalid Anthropic message_start".into());
                }
            }
            "content_block_start" if self.open.is_none() && self.stop.is_none() => {
                let i = self.blocks.len();
                if v["index"].as_u64() != Some(i as u64) {
                    return Err("unexpected block index".into());
                }
                let b = &v["content_block"];
                match string(b, "type")? {
                    "text" => emit(string(b, "text")?)?,
                    "thinking" => {
                        string(b, "thinking")?;
                    }
                    "redacted_thinking" => {
                        string(b, "data")?;
                    }
                    "tool_use" => validate_tools(std::slice::from_ref(b))?,
                    _ => return Err("unsupported Anthropic content block".into()),
                }
                self.push(b.clone())?;
                self.open = Some((i, String::new()));
            }
            "content_block_delta" | "content_block_stop" => {
                let (i, partial) = self.open.as_mut().ok_or("content block is not open")?;
                if v["index"].as_u64() != Some(*i as u64) {
                    return Err("unexpected block index".into());
                }
                let b = &mut self.blocks[*i];
                if kind == "content_block_stop" {
                    if b["type"] == "tool_use" && !partial.is_empty() {
                        b["input"] = serde_json::from_str(partial).map_err(|_| "invalid tool JSON")?;
                        validate_tools(std::slice::from_ref(b))?;
                    }
                    self.open = None;
                } else {
                    let d = &v["delta"];
                    match (b["type"].as_str(), string(d, "type")?) {
                        (Some("text"), "text_delta") => {
                            let text = string(d, "text")?;
                            append(&mut b["text"], text)?;
                            emit(text)?;
                        }
                        (Some("tool_use"), "input_json_delta")
                            if b["input"].as_object().is_some_and(|o| o.is_empty()) =>
                        {
                            partial.push_str(string(d, "partial_json")?)
                        }
                        (Some("thinking"), "thinking_delta") => append(&mut b["thinking"], string(d, "thinking")?)?,
                        (Some("thinking"), "signature_delta") => {
                            if b.get("signature").is_none() {
                                b["signature"] = json!("");
                            }
                            append(&mut b["signature"], string(d, "signature")?)?;
                        }
                        _ => return Err("unsupported Anthropic block delta".into()),
                    }
                }
            }
            "message_delta" if self.open.is_none() => {
                if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                    if self.stop.is_some() || reason.is_empty() {
                        return Err("invalid stop reason".into());
                    }
                    self.stop = Some(reason.to_owned());
                    self.message["stop_sequence"] = v["delta"]["stop_sequence"].clone();
                }
                if let Some(usage) = v["usage"].as_object() {
                    self.message["usage"].as_object_mut().unwrap().extend(usage.clone());
                }
            }
            "message_stop" if self.open.is_none() && self.stop.is_some() => self.done = true,
            _ => return Err(format!("unexpected Anthropic event: {kind}")),
        }
        Ok(())
    }

    fn finish_gemini_tool(&mut self) -> Result<(), String> {
        if let Some((i, args)) = self.gemini_tool.take() {
            self.blocks[i]["input"] =
                serde_json::from_str(&args).map_err(|_| "incomplete or invalid Gemini tool JSON")?;
            validate_tools(&self.blocks[i..=i])?;
        }
        Ok(())
    }

    fn gemini_part(&mut self, part: &Value, emit: &mut dyn FnMut(&str) -> Result<(), String>) -> Result<(), String> {
        let signature = part
            .get("thoughtSignature")
            .map(|_| string(part, "thoughtSignature"))
            .transpose()?;
        if let Some(call) = part.get("functionCall") {
            if !call.is_object()
                || part.get("text").is_some()
                || call.get("partialArgs").is_some()
                || call["willContinue"] == true
            {
                return Err("unsupported Gemini function call format".into());
            }
            let name = call.get("name").map(|_| string(call, "name")).transpose()?;
            let id = call.get("id").map(|_| string(call, "id")).transpose()?;
            if let Some((i, partial)) = &mut self.gemini_tool {
                // A named fragment can only continue an unfinished call with matching identity.
                let b = &mut self.blocks[*i];
                if name.is_none_or(|n| b["name"] == n) && id.is_none_or(|id| b["id"] == id) {
                    partial.push_str(string(call, "args")?);
                    if let Some(sig) = signature {
                        if b.get("thoughtSignature").is_some() && b["thoughtSignature"] != sig {
                            return Err("conflicting thought signatures".into());
                        }
                        b["thoughtSignature"] = json!(sig);
                    }
                    if let Ok(input) = serde_json::from_str::<Value>(partial) {
                        b["input"] = input;
                        validate_tools(std::slice::from_ref(b))?;
                        self.gemini_tool = None;
                    }
                    return Ok(());
                }
                self.finish_gemini_tool()?;
            }
            let name = name.ok_or("missing Gemini tool name")?;
            let mut b = json!({"type":"tool_use", "name": name, "id": id.map(str::to_owned).unwrap_or_else(|| format!("toolu_{}", uuid::Uuid::new_v4().simple())), "input": {}});
            if id.is_some() {
                b["geminiCallId"] = json!(id);
            }
            if let Some(sig) = signature {
                b["thoughtSignature"] = json!(sig);
            }
            if let Some(args) = call.get("args") {
                if let Some(s) = args.as_str() {
                    match serde_json::from_str::<Value>(s) {
                        Ok(input) => b["input"] = input,
                        Err(e) if e.is_eof() && !s.trim().is_empty() => {
                            self.gemini_tool = Some((self.blocks.len(), s.to_owned()))
                        }
                        Err(_) => return Err("invalid Gemini tool JSON".into()),
                    }
                } else {
                    b["input"] = args.clone();
                }
            }
            validate_tools(std::slice::from_ref(&b))?;
            return self.push(b);
        }
        self.finish_gemini_tool()?;
        let text = string(part, "text")?;
        let thought = part["thought"] == true;
        let (kind, key) = if thought {
            ("thinking", "thinking")
        } else {
            ("text", "text")
        };
        // Keep signed parts at their original boundaries when replaying the turn.
        if signature.is_none()
            && self
                .blocks
                .last()
                .is_some_and(|b| b["type"] == kind && b.get("thoughtSignature").is_none())
        {
            append(&mut self.blocks.last_mut().unwrap()[key], text)?;
        } else {
            let mut b = json!({"type":kind});
            b[key] = json!(text);
            if let Some(sig) = signature {
                b["thoughtSignature"] = json!(sig);
            }
            self.push(b)?;
        }
        if !thought {
            emit(text)?;
        }
        Ok(())
    }

    fn gemini(&mut self, v: Value, emit: &mut dyn FnMut(&str) -> Result<(), String>) -> Result<(), String> {
        if v.get("error").is_some() || v["promptFeedback"]["blockReason"].is_string() {
            return Err("Gemini returned an error or blocked the prompt".into());
        }
        if self.message.is_null() {
            self.message = json!({"id":format!("msg_{}", uuid::Uuid::new_v4().simple()),"type":"message","role":"assistant","model":"gemini","usage":{"input_tokens":0,"output_tokens":0},"stop_sequence":null});
        }
        if let Some(model) = v["modelVersion"].as_str() {
            self.message["model"] = json!(model);
        }
        if let Some(usage) = v.get("usageMetadata") {
            let count = |key| match usage.get(key) {
                Some(n) => n.as_u64().ok_or("invalid Gemini token count"),
                None => Ok(0),
            };
            let cached = count("cachedContentTokenCount")?;
            self.message["usage"] = json!({
                "input_tokens": count("promptTokenCount")?.saturating_sub(cached),
                "output_tokens": count("candidatesTokenCount")?.checked_add(count("thoughtsTokenCount")?).ok_or("Gemini token count overflow")?,
                "cache_read_input_tokens": cached,
            });
        }
        if v.get("candidates").is_none() {
            return Ok(());
        }
        let candidates = array(&v, "candidates")?;
        if candidates.is_empty() {
            return Ok(());
        }
        let c = &candidates[0];
        if self.done || candidates.len() != 1 || !c.is_object() || c.get("index").is_some_and(|v| v.as_u64() != Some(0))
        {
            return Err("unexpected Gemini candidate".into());
        }
        if c["content"].get("parts").is_some() {
            for part in array(&c["content"], "parts")? {
                self.gemini_part(part, emit)?;
            }
        }
        if c.get("finishReason").is_some() {
            self.finish_gemini_tool()?;
            let tools = self.blocks.iter().any(|b| b["type"] == "tool_use");
            self.stop = Some(
                match string(c, "finishReason")? {
                    "STOP" if tools => "tool_use",
                    "STOP" => "end_turn",
                    "MAX_TOKENS" if !tools => "max_tokens",
                    _ => return Err("Gemini did not finish normally".into()),
                }
                .into(),
            );
            self.done = true;
        }
        Ok(())
    }
}

pub fn parse(
    mut reader: impl BufRead,
    gemini: bool,
    emit: &mut dyn FnMut(&str) -> Result<(), String>,
) -> Result<Value, String> {
    use std::io::Read;
    // Take limits apply before allocation, even for streams without newlines.
    let mut wire = MAX_WIRE;
    let mut line = Vec::new();
    let mut data = String::new();
    let mut state = Stream::default();
    loop {
        line.clear();
        let cap = wire.min(MAX_EVENT) + 1;
        let n = reader
            .by_ref()
            .take(cap as u64)
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if n == cap {
            return Err("SSE size limit exceeded".into());
        }
        wire -= n;
        let line = std::str::from_utf8(&line).map_err(|_| "invalid SSE UTF-8")?;
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty() {
                if gemini && data.trim() == "[DONE]" {
                    if !state.done {
                        return Err("Gemini closed without finishReason".into());
                    }
                    break;
                }
                let v: Value = serde_json::from_str(&data).map_err(|_| "invalid SSE JSON")?;
                if !v.is_object() {
                    return Err("invalid SSE payload".into());
                }
                if gemini {
                    state.gemini(v, emit)?;
                } else {
                    state.anthropic(v, emit)?;
                }
                data.clear();
                if state.done && !gemini {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        } else if let Some(s) = line.strip_prefix("data:").or_else(|| (line == "data").then_some("")) {
            let s = s.strip_prefix(' ').unwrap_or(s);
            if data.len() + s.len() + 1 > MAX_EVENT {
                return Err("SSE event too large".into());
            }
            data.push_str(s);
            data.push('\n');
        }
    }
    if !state.done {
        return Err("incomplete SSE stream".into());
    }
    validate_tools(&state.blocks)?;
    state.message["content"] = json!(state.blocks);
    state.message["stop_reason"] = json!(state.stop);
    Ok(state.message)
}

pub fn gemini_request(request: &Value) -> Result<Value, String> {
    let mut out = json!({});
    if let Some(system) = request.get("system").filter(|v| !v.is_null()) {
        let parts = if let Some(s) = system.as_str() {
            vec![json!({"text":s})]
        } else {
            system
                .as_array()
                .ok_or("invalid system instruction")?
                .iter()
                .map(|b| Ok(json!({"text":string(b,"text")?})))
                .collect::<Result<Vec<_>, String>>()?
        };
        out["systemInstruction"] = json!({"parts":parts});
    }
    let mut contents: Vec<Value> = Vec::new();
    let mut pending = HashMap::new();
    for m in array(request, "messages")? {
        let role = match string(m, "role")? {
            "assistant" => "model",
            "user" => "user",
            _ => return Err("unsupported message role".into()),
        };
        let mut parts = Vec::new();
        if let Some(s) = m["content"].as_str() {
            parts.push(json!({"text":s}));
        } else {
            let blocks = array(m, "content")?;
            validate_tools(blocks)?;
            for b in blocks {
                let mut part = match string(b, "type")? {
                    "text" => json!({"text":string(b,"text")?}),
                    "thinking" if role == "model" => {
                        if b.get("thoughtSignature").is_none() {
                            continue;
                        }
                        json!({"text":string(b,"thinking")?,"thought":true})
                    }
                    "tool_use" if role == "model" => {
                        let name = string(b, "name")?;
                        let id = string(b, "id")?;
                        let native = b.get("geminiCallId").map(|_| string(b, "geminiCallId")).transpose()?;
                        if pending.insert(id, (name, native)).is_some() {
                            return Err("duplicate pending tool ID".into());
                        }
                        let mut p = json!({"functionCall":{"name":name,"args":b["input"]}});
                        if let Some(id) = native {
                            p["functionCall"]["id"] = json!(id);
                        }
                        p
                    }
                    "tool_result" if role == "user" => {
                        let (name, native) = pending
                            .remove(string(b, "tool_use_id")?)
                            .ok_or("unmatched tool result")?;
                        let result = if b["is_error"] == true {
                            json!({"error":b["content"]})
                        } else {
                            json!({"output":b["content"]})
                        };
                        let mut p = json!({"functionResponse":{"name":name,"response":result}});
                        if let Some(id) = native {
                            p["functionResponse"]["id"] = json!(id);
                        }
                        p
                    }
                    "image" if b["source"]["type"] == "base64" => {
                        json!({"inlineData":{"mimeType":string(&b["source"],"media_type")?,"data":string(&b["source"],"data")?}})
                    }
                    _ => return Err("unsupported Gemini request content block".into()),
                };
                if b.get("thoughtSignature").is_some() {
                    part["thoughtSignature"] = json!(string(b, "thoughtSignature")?);
                }
                parts.push(part);
            }
        }
        if parts.is_empty() {
            return Err("empty Gemini message".into());
        }
        if let Some(last) = contents.last_mut().filter(|v| v["role"] == role) {
            last["parts"].as_array_mut().unwrap().extend(parts);
        } else {
            contents.push(json!({"role":role,"parts":parts}));
        }
    }
    if contents.is_empty() || !pending.is_empty() {
        return Err("missing messages or unresolved tool calls".into());
    }
    out["contents"] = json!(contents);
    if let Some(tools) = request.get("tools") {
        let mut declarations = Vec::new();
        for tool in tools.as_array().ok_or("invalid tool declarations")? {
            let mut d = json!({"name":string(tool,"name")?,"parametersJsonSchema":tool["input_schema"]});
            if !tool["input_schema"].is_object() {
                return Err("invalid tool schema".into());
            }
            if let Some(description) = tool.get("description") {
                d["description"] = description.clone();
            }
            declarations.push(d);
        }
        if !declarations.is_empty() {
            out["tools"] = json!([{"functionDeclarations":declarations}]);
        }
    }
    if let Some(choice) = request.get("tool_choice") {
        let config = match string(choice, "type")? {
            "auto" => json!({"mode":"AUTO"}),
            "none" => json!({"mode":"NONE"}),
            "any" => json!({"mode":"ANY"}),
            "tool" => json!({"mode":"ANY","allowedFunctionNames":[string(choice,"name")?]}),
            _ => return Err("unsupported tool choice".into()),
        };
        out["toolConfig"] = json!({"functionCallingConfig":config});
    }
    for (from, to) in [
        ("max_tokens", "maxOutputTokens"),
        ("temperature", "temperature"),
        ("top_p", "topP"),
        ("top_k", "topK"),
        ("stop_sequences", "stopSequences"),
    ] {
        if let Some(value) = request.get(from) {
            if out.get("generationConfig").is_none() {
                out["generationConfig"] = json!({});
            }
            out["generationConfig"][to] = value.clone();
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[Value], gemini: bool) -> Result<(Value, String), String> {
        let wire: String = events.iter().map(|v| format!("data: {v}\r\n\r\n")).collect();
        let mut text = String::new();
        let message = parse(wire.as_bytes(), gemini, &mut |s| {
            text.push_str(s);
            Ok(())
        })?;
        Ok((message, text))
    }

    #[test]
    fn anthropic_fragments_and_completion() {
        let mut events = vec![
            json!({"type":"message_start","message":{"type":"message","role":"assistant","content":[],"usage":{"input_tokens":4}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"a","name":"f","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"x\":"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"1}"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}),
        ];
        assert!(run(&events, false).is_err());
        events.push(json!({"type":"message_stop"}));
        let (m, _) = run(&events, false).unwrap();
        assert_eq!(m["content"][0]["input"], json!({"x":1}));
        assert_eq!(m["usage"], json!({"input_tokens":4,"output_tokens":3}));
        events[3]["delta"]["partial_json"] = json!("broken}");
        assert!(run(&events, false).is_err());
    }

    #[test]
    fn gemini_preserves_signed_parallel_calls_and_text() {
        let events = [
            json!({"candidates":[{"content":{"parts":[{"text":"hel"},{"text":"lo"},{"functionCall":{"name":"f","id":"a","args":"{\"x\":"},"thoughtSignature":"sig"}]}}]}),
            json!({"candidates":[{"content":{"parts":[{"functionCall":{"args":"1}"}},{"functionCall":{"name":"f","id":"b","args":{}}}]},"finishReason":"STOP"}]}),
        ];
        assert!(run(&events[..1], true).is_err());
        let (m, text) = run(&events, true).unwrap();
        assert_eq!(text, "hello");
        assert_eq!(m["stop_reason"], "tool_use");
        let translated = gemini_request(&json!({"messages":[{"role":"assistant","content":m["content"]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"b","content":"second"},{"type":"tool_result","tool_use_id":"a","content":"first"}]}]})).unwrap();
        let call = &translated["contents"][0]["parts"][1];
        assert_eq!(call["thoughtSignature"], "sig");
        assert_eq!(call["functionCall"]["args"], json!({"x":1}));
        assert_eq!(translated["contents"][1]["parts"][0]["functionResponse"]["id"], "b");
    }
}
