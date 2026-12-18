//! Local export adapted from OpenClaude's exportFormats.ts and exportRenderer.tsx
//! (https://github.com/Twigpine/openclaude @ 2fb88b8f9820f2cb2a3fc3389091feb118ca4e78).
use serde_json::{json, Value};
use std::{fmt::Write as _, path::PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Text,
    Markdown,
    Json,
}

impl Format {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "text" | "txt" => Some(Self::Text),
            "markdown" | "md" => Some(Self::Markdown),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

pub(crate) fn tokenize(args: &str) -> Result<Vec<(String, bool)>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut quoted = false;
    let mut chars = args.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(delimiter) if ch == delimiter => quote = None,
            Some('"') if ch == '\\' && matches!(chars.peek().copied(), Some('"' | '\\')) => {
                current.push(chars.next().unwrap());
            }
            Some(_) => current.push(ch),
            None if matches!(ch, '\'' | '"') => {
                quoted = true;
                quote = Some(ch);
            }
            None if ch.is_whitespace() => {
                if quoted || !current.is_empty() {
                    tokens.push((std::mem::take(&mut current), std::mem::take(&mut quoted)));
                }
            }
            None => current.push(ch),
        }
    }
    if quote.is_some() {
        return Err("Unterminated quoted string in /export arguments.".into());
    }
    if quoted || !current.is_empty() {
        tokens.push((current, quoted));
    }
    Ok(tokens)
}

fn parse_args(args: &str) -> Result<(PathBuf, Format), String> {
    const USAGE: &str = "Usage: /export [--format text|markdown|json] <filename>";
    const FORMATS: &str = "Supported formats: text, markdown, json.";
    let mut tokens = tokenize(args)?.into_iter();
    let mut parts = Vec::new();
    let mut explicit = None;
    while let Some((token, quoted)) = tokens.next() {
        match (quoted, token.as_str()) {
            (false, "--") => {
                parts.extend(tokens.map(|(value, _)| value));
                break;
            }
            (false, "--format" | "-f") => {
                let (value, _) = tokens
                    .next()
                    .filter(|(value, _)| !value.is_empty())
                    .ok_or_else(|| format!("Missing value for {token}. {FORMATS}"))?;
                explicit = Some(
                    Format::parse(&value).ok_or_else(|| format!("Unsupported export format: {value}. {FORMATS}"))?,
                );
            }
            (false, option) if option.starts_with('-') && option != "-" => {
                return Err(format!(
                    "Unsupported export option: {option}. Supported options: --format, -f."
                ));
            }
            _ => parts.push(token),
        }
    }
    let filename = parts.join(" ");
    let last = filename.rsplit(std::path::is_separator).next().unwrap_or_default();
    if last.trim().is_empty() || matches!(last, "." | "..") {
        return Err(USAGE.into());
    }
    let mut path = PathBuf::from(filename);
    let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
    let format = explicit.or_else(|| Format::parse(ext)).unwrap_or(Format::Text);
    if !(explicit.is_none() && ext.eq_ignore_ascii_case("markdown"))
        && !path.set_extension(match format {
            Format::Text => "txt",
            Format::Markdown => "md",
            Format::Json => "json",
        })
    {
        return Err(USAGE.into());
    }
    Ok((path, format))
}

fn visible_text(text: &str) -> String {
    let mut text = text.to_owned();
    for tag in [
        "system-reminder",
        "command-name",
        "command-message",
        "command-args",
        "local-command-caveat",
        "task-notification",
        "tick",
        "teammate-message",
        "channel-message",
        "cross-session-message",
    ] {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        let mut cursor = 0;
        while let Some(relative) = text[cursor..].find(&open) {
            let start = cursor + relative;
            cursor = start + open.len();
            if !text[cursor..].starts_with(|ch: char| ch == '>' || ch.is_whitespace()) {
                continue;
            }
            if let Some(end) = text[cursor..].find(&close) {
                text.replace_range(start..cursor + end + close.len(), "");
                cursor = start;
            } else {
                // Do not export the tail of an incomplete internal wrapper.
                text.truncate(start);
                break;
            }
        }
    }
    text
}

// Tool payloads can themselves contain provider blocks (e.g. result images).
fn scrub(value: &Value) -> Option<Value> {
    match value {
        Value::Object(object) => {
            match object.get("type").and_then(Value::as_str) {
                Some("thinking" | "redacted_thinking" | "signature") => return None,
                Some("image" | "input_image" | "output_image" | "image_url") => return Some(json!({"type":"image"})),
                _ => {}
            }
            Some(Value::Object(
                object
                    .iter()
                    .filter_map(|(key, value)| {
                        if matches!(
                            key.as_str(),
                            "thinking" | "redacted_thinking" | "signature" | "image" | "image_url"
                        ) {
                            return None;
                        }
                        scrub(value).map(|value| (key.clone(), value))
                    })
                    .collect(),
            ))
        }
        Value::Array(values) => Some(Value::Array(values.iter().filter_map(scrub).collect())),
        Value::String(text) => Some(Value::String(visible_text(text))),
        _ => Some(value.clone()),
    }
}

fn text_block(text: &str) -> Option<Value> {
    let text = visible_text(text);
    (!text.trim().is_empty()).then(|| json!({"type":"text", "text":text}))
}

fn block(value: &Value) -> Option<Value> {
    match value["type"].as_str()? {
        "text" => text_block(value["text"].as_str()?),
        "image" | "input_image" | "output_image" | "image_url" => Some(json!({"type":"image"})),
        "tool_use" => {
            let mut out = json!({"type":"tool_use"});
            for key in ["id", "name"] {
                if let Some(text) = value[key].as_str() {
                    out[key] = json!(visible_text(text));
                }
            }
            if let Some(input) = value.get("input").and_then(scrub) {
                out["input"] = input;
            }
            Some(out)
        }
        "tool_result" => {
            let mut out = json!({"type":"tool_result"});
            if let Some(id) = value["tool_use_id"].as_str().or_else(|| value["toolUseId"].as_str()) {
                out["toolUseId"] = json!(visible_text(id));
            }
            if let Some(error) = value["is_error"].as_bool().or_else(|| value["isError"].as_bool()) {
                out["isError"] = json!(error);
            }
            if let Some(content) = value.get("content").and_then(scrub) {
                out["content"] = content;
            }
            Some(out)
        }
        // Never serialize opaque top-level blocks with provider-specific payloads.
        _ => None,
    }
}

fn messages_for_export(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| {
            let content: Vec<_> = match &message["content"] {
                Value::String(text) => text_block(text).into_iter().collect(),
                Value::Array(blocks) => blocks.iter().filter_map(block).collect(),
                _ => return None,
            };
            if content.is_empty() {
                return None;
            }
            let role = if content.iter().all(|block| block["type"] == "tool_result") {
                "tool"
            } else {
                message["role"]
                    .as_str()
                    .filter(|role| matches!(*role, "user" | "assistant" | "system" | "tool"))
                    .unwrap_or("unknown")
            };
            Some(json!({"sourceIndex":index, "type":role, "role":role, "content":content}))
        })
        .collect()
}

fn write_payload(out: &mut String, payload: &Value, markdown: bool) -> Result<(), String> {
    if payload.is_null() {
        return Ok(());
    }
    let (text, language) = if let Some(text) = payload.as_str() {
        (text.to_owned(), "text")
    } else {
        (
            serde_json::to_string_pretty(payload).map_err(|err| err.to_string())?,
            "json",
        )
    };
    if markdown {
        let mut longest = 2;
        let mut run = 0;
        for byte in text.bytes() {
            run = if byte == b'`' { run + 1 } else { 0 };
            longest = longest.max(run);
        }
        let fence = "`".repeat(longest + 1);
        writeln!(out, "{fence}{language}\n{text}\n{fence}\n").unwrap();
    } else {
        writeln!(out, "{text}\n").unwrap();
    }
    Ok(())
}

pub(super) fn render(args: &str, messages: &[Value]) -> Result<(PathBuf, String), String> {
    let (path, format) = parse_args(args)?;
    let mut messages = messages_for_export(messages);
    if format == Format::Json {
        for (index, message) in messages.iter_mut().enumerate() {
            message["index"] = json!(index);
        }
        let payload = json!({"version":1, "format":"json", "messageCount":messages.len(), "messages":messages});
        return Ok((
            path,
            serde_json::to_string_pretty(&payload).map_err(|err| err.to_string())?,
        ));
    }

    let markdown = format == Format::Markdown;
    let mut out = if markdown {
        "# Conversation Export\n\nFormat: Markdown\n\n".to_owned()
    } else {
        String::new()
    };
    for message in messages {
        let heading = match message["role"].as_str() {
            Some("user") => "User",
            Some("assistant") => "Assistant",
            Some("system") => "System",
            Some("tool") => "Tool Result",
            _ => "Unknown",
        };
        let prefix = if markdown { "## " } else { "" };
        writeln!(out, "{prefix}{heading}\n").unwrap();
        let sub = if markdown { "### " } else { "" };
        for block in message["content"].as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("text") => writeln!(out, "{}\n", block["text"].as_str().unwrap_or_default()).unwrap(),
                Some("image") => out.push_str("[Image attachment]\n\n"),
                Some("tool_use") => {
                    let name = block["name"].as_str().unwrap_or("unknown");
                    writeln!(out, "{sub}Tool Use: {name}\n").unwrap();
                    write_payload(&mut out, &block["input"], markdown)?;
                }
                Some("tool_result") => {
                    if heading != "Tool Result" {
                        writeln!(out, "{sub}Tool Result\n").unwrap();
                    }
                    write_payload(&mut out, &block["content"], markdown)?;
                    if block["isError"] == true {
                        out.push_str(if markdown { "*(Error)*\n\n" } else { "(Error)\n\n" });
                    }
                }
                _ => {}
            }
        }
    }
    Ok((path, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_tool_results_as_tool_without_hidden_provider_data() {
        let messages = [json!({"role":"user", "content":[
            {"type":"text", "text":"<system-reminder>internal-tail</system-reminder>"},
            {"type":"tool_result", "tool_use_id":"existing-id", "content":[
                {"type":"text", "text":"visible output", "signature":"private-signature"},
                {"type":"thinking", "thinking":"private-thinking"},
                {"type":"image", "source":{"data":"private-image"}}
            ]}
        ]})];
        let (path, json_text) = render(r#""local report.txt" -f json"#, &messages).unwrap();
        assert_eq!(path, PathBuf::from("local report.json"));
        let document: Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(document["messages"][0]["role"], "tool");
        assert_eq!(document["messages"][0]["content"][0]["toolUseId"], "existing-id");
        assert!(document.get("exportedAt").is_none());
        let (md_path, md) = render("report.markdown", &messages).unwrap();
        assert_eq!(md_path, PathBuf::from("report.markdown"));
        assert!(md.contains("## Tool Result\n"));
        let (txt_path, txt) = render("report", &messages).unwrap();
        assert_eq!(txt_path, PathBuf::from("report.txt"));
        assert!(txt.starts_with("Tool Result\n"));
        for payload in [&json_text, &md, &txt] {
            assert!(payload.contains("visible output"));
            for secret in [
                "internal-tail",
                "private-signature",
                "private-thinking",
                "private-image",
            ] {
                assert!(!payload.contains(secret));
            }
        }
    }

    #[test]
    fn format_only_cannot_generate_an_implicit_destination() {
        assert!(render("--format json", &[]).unwrap_err().starts_with("Usage:"));
        assert!(render("\"\"", &[]).unwrap_err().starts_with("Usage:"));
        assert_eq!(render("-- -report", &[]).unwrap().0, PathBuf::from("-report.txt"));
    }
}
