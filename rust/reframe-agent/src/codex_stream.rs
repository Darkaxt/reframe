// Codex SSE and think-tag filtering adapted from OpenClaude:
// https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src/services/api
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, Read},
};

const MAX_WIRE: usize = 32 * 1024 * 1024;
const MAX_EVENT: usize = 2 * 1024 * 1024;
const MAX_BLOCKS: usize = 4096;

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v[key].as_str().ok_or_else(|| format!("missing or invalid Codex {key}"))
}

fn optional_text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    if v.get(key).is_some() {
        text(v, key)
    } else {
        Ok("")
    }
}

#[derive(Default)]
struct ThinkFilter {
    inside: bool,
    tail: String,
}

impl ThinkFilter {
    fn feed(&mut self, chunk: &str) -> Result<String, String> {
        const TAGS: [&str; 5] = ["think", "thinking", "reasoning", "thought", "reasoning_scratchpad"];
        let mut input = std::mem::take(&mut self.tail);
        input.push_str(chunk);
        let mut rest = input.as_str();
        let mut output = String::new();
        while let Some(i) = rest.find('<') {
            if !self.inside {
                output.push_str(&rest[..i]);
            }
            rest = &rest[i..];
            let head = rest[1..].trim_start();
            let close = head.starts_with('/');
            let head = head.strip_prefix('/').map_or(head, str::trim_start);
            let name_len = head
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
                .count();
            let name = &head[..name_len];
            let suffix = &head[name_len..];
            let recognized = TAGS.iter().any(|tag| name.eq_ignore_ascii_case(tag));
            let prefix = suffix.is_empty()
                && TAGS
                    .iter()
                    .any(|tag| tag.get(..name_len).is_some_and(|p| p.eq_ignore_ascii_case(name)));
            if recognized {
                if let Some(end) = suffix.find(['<', '>']) {
                    if suffix.as_bytes()[end] == b'>' && (!close || suffix[..end].trim().is_empty()) {
                        self.inside = !close;
                        rest = &suffix[end + 1..];
                        continue;
                    }
                } else if !close || suffix.trim().is_empty() {
                    if rest.len() > 4096 {
                        return Err("Codex reasoning tag too large".into());
                    }
                    self.tail.push_str(rest);
                    return Ok(output);
                }
            }
            if prefix {
                if rest.len() > MAX_EVENT {
                    return Err("Codex reasoning tag too large".into());
                }
                self.tail.push_str(rest);
                return Ok(output);
            }
            if !self.inside {
                output.push('<');
            }
            rest = &rest[1..];
        }
        if !self.inside {
            output.push_str(rest);
        }
        Ok(output)
    }

    fn flush(&mut self) -> String {
        let tail = std::mem::take(&mut self.tail);
        let literal = !self.inside && !tail.bytes().any(|c| c.is_ascii_alphabetic() || c == b'_');
        self.inside = false;
        if literal {
            tail
        } else {
            String::new()
        }
    }
}

struct Tool {
    block: usize,
    args: String,
    final_args: bool,
}

impl Tool {
    fn confirm_args(&mut self, args: &str) -> Result<(), String> {
        if !args.is_empty() {
            if self.args.is_empty() {
                self.args.push_str(args);
            } else if self.args != args {
                return Err("conflicting Codex tool arguments".into());
            }
        }
        self.final_args = true;
        Ok(())
    }
}

#[derive(Default)]
struct Stream {
    blocks: Vec<Value>,
    active_text: Option<usize>,
    filter: ThinkFilter,
    pending: HashMap<String, Tool>,
    items: HashSet<String>,
    calls: HashSet<String>,
}

impl Stream {
    fn push(&mut self, block: Value) -> Result<usize, String> {
        let i = self.blocks.len();
        if i >= MAX_BLOCKS {
            return Err("too many Codex content blocks".into());
        }
        self.blocks.push(block);
        Ok(i)
    }

    fn visible(&mut self, visible: &str, emit: &mut dyn FnMut(&str) -> Result<(), String>) -> Result<(), String> {
        if !visible.is_empty() {
            let i = match self.active_text {
                Some(i) => i,
                None => {
                    let i = self.push(json!({"type":"text", "text":""}))?;
                    self.active_text = Some(i);
                    i
                }
            };
            if let Value::String(s) = &mut self.blocks[i]["text"] {
                s.push_str(visible);
            }
            emit(visible)?;
        }
        Ok(())
    }

    fn close_text(&mut self, emit: &mut dyn FnMut(&str) -> Result<(), String>) -> Result<(), String> {
        let tail = self.filter.flush();
        self.visible(&tail, emit)?;
        self.active_text = None;
        Ok(())
    }

    fn event(&mut self, kind: &str, v: &Value, emit: &mut dyn FnMut(&str) -> Result<(), String>) -> Result<(), String> {
        let item = &v["item"];
        match kind {
            "response.output_text.delta" => {
                let visible = self.filter.feed(text(v, "delta")?)?;
                self.visible(&visible, emit)?;
            }
            "response.output_item.added" if item["type"] == "function_call" => {
                self.close_text(emit)?;
                let id = text(item, "id")?;
                let call = item["call_id"].as_str().unwrap_or(id);
                let name = text(item, "name")?;
                if id.is_empty()
                    || call.is_empty()
                    || name.is_empty()
                    || !self.items.insert(id.into())
                    || !self.calls.insert(call.into())
                {
                    return Err("malformed or duplicate Codex tool call".into());
                }
                let block = self.push(json!({"type":"tool_use", "id":call, "name":name}))?;
                self.pending.insert(
                    id.into(),
                    Tool {
                        block,
                        args: optional_text(item, "arguments")?.into(),
                        final_args: false,
                    },
                );
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                let tool = self
                    .pending
                    .get_mut(text(v, "item_id")?)
                    .ok_or("unknown Codex tool item")?;
                if kind.ends_with(".delta") {
                    if tool.final_args {
                        return Err("Codex tool delta after arguments.done".into());
                    }
                    let delta = text(v, "delta")?;
                    if tool.args.len() + delta.len() > MAX_EVENT {
                        return Err("Codex tool arguments too large".into());
                    }
                    tool.args.push_str(delta);
                } else {
                    tool.confirm_args(text(v, "arguments")?)?;
                }
            }
            "response.output_item.done" if item["type"] == "function_call" => {
                let mut tool = self
                    .pending
                    .remove(text(item, "id")?)
                    .ok_or("unknown Codex tool item")?;
                let block = &mut self.blocks[tool.block];
                if item.get("status").is_some_and(|s| s != "completed")
                    || item.get("call_id").is_some_and(|id| id != &block["id"])
                    || item.get("name").is_some_and(|name| name != &block["name"])
                {
                    return Err("incomplete or conflicting Codex tool item".into());
                }
                tool.confirm_args(optional_text(item, "arguments")?)?;
                let input: Value =
                    serde_json::from_str(&tool.args).map_err(|_| "incomplete or invalid Codex tool JSON")?;
                if !input.is_object() {
                    return Err("Codex tool arguments must be an object".into());
                }
                block["input"] = input;
            }
            "response.output_item.done" if item["type"] == "message" => self.close_text(emit)?,
            _ => {}
        }
        Ok(())
    }

    fn finish(
        mut self,
        kind: &str,
        v: &Value,
        emit: &mut dyn FnMut(&str) -> Result<(), String>,
    ) -> Result<Value, String> {
        let response = &v["response"];
        if !response.is_object() || !self.pending.is_empty() {
            return Err("incomplete Codex response or tool call".into());
        }
        let expected = if kind == "response.completed" {
            "completed"
        } else {
            "incomplete"
        };
        if response.get("status").is_some_and(|s| s != expected) {
            return Err("conflicting Codex response status".into());
        }
        if let Some(items) = response["output"].as_array() {
            for item in items.iter().filter(|item| item["type"] == "function_call") {
                let call = item["call_id"]
                    .as_str()
                    .or_else(|| item["id"].as_str())
                    .ok_or("missing terminal Codex call ID")?;
                let block = self
                    .blocks
                    .iter()
                    .find(|b| b["type"] == "tool_use" && b["id"] == call)
                    .ok_or("unstreamed Codex tool call")?;
                let input: Value =
                    serde_json::from_str(text(item, "arguments")?).map_err(|_| "invalid terminal Codex tool JSON")?;
                if block["name"] != item["name"]
                    || block["input"] != input
                    || item.get("status").is_some_and(|s| s != "completed")
                {
                    return Err("conflicting terminal Codex tool call".into());
                }
            }
        }
        let stop = match (expected, self.calls.is_empty()) {
            ("completed", true) => "end_turn",
            ("completed", false) => "tool_use",
            (_, true) if response["incomplete_details"]["reason"] == "max_output_tokens" => "max_tokens",
            _ => return Err("incomplete Codex response".into()),
        };
        self.close_text(emit)?;
        let usage = &response["usage"];
        let cached = usage["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
        Ok(json!({
            "id": response["id"].as_str().map(str::to_owned).unwrap_or_else(|| format!("msg_{}", uuid::Uuid::new_v4().simple())),
            "type":"message", "role":"assistant", "model":response["model"].as_str().unwrap_or("codex"),
            "content":self.blocks, "stop_reason":stop, "stop_sequence":null,
            "usage":{
                "input_tokens":usage["input_tokens"].as_u64().unwrap_or(0).saturating_sub(cached),
                "output_tokens":usage["output_tokens"].as_u64().unwrap_or(0),
                "cache_read_input_tokens":cached, "cache_creation_input_tokens":0
            }
        }))
    }
}

pub fn parse(mut reader: impl BufRead, emit: &mut dyn FnMut(&str) -> Result<(), String>) -> Result<Value, String> {
    let mut stream = Stream::default();
    let mut line = Vec::new();
    let mut remaining = MAX_WIRE;
    let mut data = String::new();
    let mut event = String::new();
    loop {
        line.clear();
        let cap = remaining.min(MAX_EVENT) + 1;
        let n = reader
            .by_ref()
            .take(cap as u64)
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if n == cap {
            return Err("Codex SSE size limit exceeded".into());
        }
        remaining -= n;
        let line = std::str::from_utf8(&line).map_err(|_| "invalid Codex SSE UTF-8")?;
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if data.trim() == "[DONE]" {
                break;
            }
            if !data.is_empty() {
                let v: Value = serde_json::from_str(&data).map_err(|_| "invalid Codex SSE JSON")?;
                if !v.is_object() {
                    return Err("invalid Codex SSE payload".into());
                }
                let kind = if event.is_empty() {
                    v["type"].as_str().unwrap_or("")
                } else {
                    &event
                };
                match kind {
                    "response.completed" | "response.incomplete" => return stream.finish(kind, &v, emit),
                    "response.failed" | "error" => {
                        let message = [
                            &v["message"],
                            &v["response"]["error"]["message"],
                            &v["error"]["message"],
                        ]
                        .into_iter()
                        .find_map(|s| s.as_str().filter(|s| !s.trim().is_empty()))
                        .unwrap_or("Codex stream error");
                        return Err(message.into());
                    }
                    _ => stream.event(kind, &v, emit)?,
                }
            } else if matches!(event.as_str(), "error" | "response.failed") {
                return Err("Codex stream error".into());
            }
            data.clear();
            event.clear();
            if n == 0 {
                break;
            }
        } else if let Some(s) = line.strip_prefix("data:").or_else(|| (line == "data").then_some("")) {
            let s = s.strip_prefix(' ').unwrap_or(s);
            if data.len() + s.len() + 1 > MAX_EVENT {
                return Err("Codex SSE event too large".into());
            }
            data.push_str(s);
            data.push('\n');
        } else if let Some(s) = line.strip_prefix("event:").or_else(|| (line == "event").then_some("")) {
            event.clear();
            event.push_str(s.trim());
        }
    }
    Err("Codex SSE ended without a terminal response".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[Value]) -> Result<(Value, String), String> {
        let wire: String = events.iter().map(|v| format!("data:{v}\r\n\r\n")).collect();
        let mut output = String::new();
        let message = parse(wire.as_bytes(), &mut |s| {
            output.push_str(s);
            Ok(())
        })?;
        Ok((message, output))
    }

    #[test]
    fn last_event_field_and_multiline_data_with_split_think_tags() {
        let wire = concat!(
            ": ping\r\n\r\n",
            "event: ignored\r\nevent:response.output_text.delta\r\ndata:{\r\ndata:\"delta\":\"A <TH\"}\r\n\r\n",
            "event:\ndata:{\"type\":\"response.output_text.delta\",\"delta\":\"INK style='x'>hidden</th\"}\n\n",
            "data:{\"type\":\"response.output_text.delta\",\"delta\":\"ink>B < 5\"}\n\n",
            "data:{\"type\":\"response.completed\",\"response\":{\"model\":\"m\",\"usage\":{\"input_tokens\":9,\"input_tokens_details\":{\"cached_tokens\":4},\"output_tokens\":3}}}\n\n"
        );
        let mut output = String::new();
        let m = parse(wire.as_bytes(), &mut |s| {
            output.push_str(s);
            Ok(())
        })
        .unwrap();
        assert_eq!(output, "A B < 5");
        assert_eq!(m["content"], json!([{"type":"text","text":output}]));
        assert_eq!(m["usage"]["input_tokens"], 5);
        assert_eq!(m["stop_reason"], "end_turn");
    }

    #[test]
    fn arguments_done_item_done_and_delta_paths_do_not_duplicate_json() {
        for (deltas, arguments_done) in [(false, true), (false, false), (true, true)] {
            let args = r#"{"path":"./x","pattern":"**/*.md"}"#;
            let mut events = vec![
                json!({"type":"response.output_item.added","item":{"id":"fc_1","call_id":"call_1","type":"function_call","name":"Glob","arguments":""}}),
            ];
            if deltas {
                for delta in [&args[..8], &args[8..]] {
                    events
                        .push(json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":delta}));
                }
            }
            if arguments_done {
                events.push(json!({"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":args}));
            }
            let terminal = json!({"type":"response.completed","response":{"output":[]}});
            let mut truncated = events.clone();
            truncated.push(terminal.clone());
            assert!(run(&truncated).is_err());
            events.push(json!({"type":"response.output_item.done","item":{"id":"fc_1","type":"function_call","arguments":args}}));
            assert!(run(&events).is_err());
            events.push(terminal);
            let (m, emitted) = run(&events).unwrap();
            assert!(emitted.is_empty());
            assert_eq!(m["stop_reason"], "tool_use");
            assert_eq!(
                m["content"],
                json!([{"type":"tool_use","id":"call_1","name":"Glob","input":{"path":"./x","pattern":"**/*.md"}}])
            );
        }
    }

    #[test]
    fn errors_and_done_marker_do_not_report_success() {
        let (m, _) = run(&[
            json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}),
        ])
        .unwrap();
        assert_eq!(m["stop_reason"], "max_tokens");
        assert_eq!(
            run(&[json!({"type":"error","message":"","error":{"message":"rate limited"}})]).unwrap_err(),
            "rate limited"
        );
        assert!(parse(&b"data:\ndata:[DONE]\n\n"[..], &mut |_| Ok(())).is_err());
        let oversized = vec![b'x'; MAX_EVENT + 1];
        assert!(parse(&oversized[..], &mut |_| Ok(())).is_err());
    }
}
