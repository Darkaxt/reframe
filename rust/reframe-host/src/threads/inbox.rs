use serde_json::{json, Value};

use super::{text_result, Tasks};

pub(super) fn inbox_tool() -> Value {
    json!({
        "name": "read_message",
        "description": "Read a long message Reframe left for this thread: a line \"[Reframe: the message (N characters) \
            waits for you: call the read_message tool with id ...]\" names it. Gives its whole text and takes it out of \
            this thread's inbox (it is in this conversation from then on, and in its history after a compaction). \
            Act on it as if it had been typed here.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "The message's id, as the line gives it." },
            },
            "required": ["id"],
        },
    })
}

/// A message's file in this thread's inbox (`<profile>/messages/<thread id>/<id>.md`, written by the shell's
/// LongMessages): its text without the recipient line, and the file removed. Only this thread's inbox is reached.
pub(super) fn read_message(tasks: &Tasks, arguments: &Value) -> Value {
    let Some(id) = arguments
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    else {
        return text_result(true, "Give the message's id, as the line naming it gives it.");
    };
    let profile = tasks.dir.parent().unwrap_or(&tasks.dir);
    let path = profile
        .join("messages")
        .join(&tasks.session_id)
        .join(format!("{id}.md"));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return text_result(
            true,
            &format!(
                "No message {id} waits for this thread. Read already, it is earlier in this conversation (or in its \
                 history after a compaction); one kept 14 days unread is gone."
            ),
        );
    };
    let _ = std::fs::remove_file(&path);
    let body = match text.split_once('\n') {
        Some((first, rest)) if first.starts_with("[Reframe: a message for the thread ") => {
            rest.trim_start_matches(['\r', '\n'])
        }
        _ => text.as_str(),
    };
    text_result(false, body)
}
