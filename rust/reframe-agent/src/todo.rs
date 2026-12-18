// Adapted from OpenClaude, src/tools/TodoWriteTool and src/utils/todo/types.ts:
// https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78
use serde_json::{json, Value};

const STATUSES: [&str; 3] = ["pending", "in_progress", "completed"];
const SUCCESS: &str = "Todos have been modified successfully. Ensure that you continue to use the todo list to track your progress. Please proceed with the current tasks if applicable";

pub(super) fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["todos"],
        "properties": {
            "todos": {
                "type": "array",
                "description": "The updated todo list",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["content", "status", "activeForm"],
                    "properties": {
                        "content": {"type": "string", "minLength": 1},
                        "status": {"type": "string", "enum": STATUSES},
                        "activeForm": {"type": "string", "minLength": 1}
                    }
                }
            }
        }
    })
}

/// Replaces the entire list; previous state does not affect the model-facing result.
/// The upstream verification-agent nudge is feature- and context-gated, not part of this transition.
pub(super) fn apply(_previous: &Value, input: &Value) -> Result<(Value, String), String> {
    let input = input
        .as_object()
        .ok_or_else(|| "TodoWrite input must be an object".to_owned())?;
    if let Some(extra) = input.keys().find(|key| key.as_str() != "todos") {
        return Err(format!("Unexpected TodoWrite parameter `{extra}`"));
    }
    let todos = input
        .get("todos")
        .and_then(Value::as_array)
        .ok_or_else(|| "TodoWrite parameter `todos` must be an array".to_owned())?;
    let mut next = Vec::with_capacity(todos.len());
    let mut all_done = true;
    for (index, item) in todos.iter().enumerate() {
        let item = item
            .as_object()
            .ok_or_else(|| format!("`todos[{index}]` must be an object"))?;
        let nonempty = |key: &str| {
            item.get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| format!("`todos[{index}].{key}` must be a non-empty string"))
        };
        let content = nonempty("content")?;
        let active_form = nonempty("activeForm")?;
        let status = item
            .get("status")
            .and_then(Value::as_str)
            .filter(|status| STATUSES.contains(status))
            .ok_or_else(|| format!("`todos[{index}].status` must be pending, in_progress, or completed"))?;
        all_done &= status == "completed";
        // Like Zod's nested z.object, strip rather than persist unknown keys.
        next.push(json!({"content": content, "status": status, "activeForm": active_form}));
    }
    if all_done {
        next.clear();
    }
    Ok((Value::Array(next), SUCCESS.to_owned()))
}

// src/commands/todos/todos.ts: report the active session, never scheduler tasks.
pub(super) fn display(state: &Value) -> Result<String, String> {
    let todos = state.as_array().map(Vec::as_slice).unwrap_or_default();
    if todos.is_empty() {
        return Ok("No todo items in this session.".into());
    }
    let count = todos.len();
    let noun = if count == 1 { "todo item" } else { "todo items" };
    let remaining = todos.iter().filter(|item| item["status"] != "completed").count();
    let mut lines = vec![if remaining == 0 {
        format!("{count} {noun} (all completed):")
    } else {
        format!("{count} {noun} ({remaining} remaining):")
    }];
    for (index, item) in todos.iter().enumerate() {
        let mark = match item["status"].as_str() {
            Some("pending") => "[ ]",
            Some("in_progress") => "[~]",
            Some("completed") => "[x]",
            _ => return Err("Invalid todo status".into()),
        };
        let content = item["content"].as_str().ok_or("Invalid todo text")?;
        lines.push(format!("{}. {mark} {content}", index + 1));
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_in_order_without_persisting_extra_item_keys() {
        let old = json!([{"content": "Old", "activeForm": "Doing old", "status": "pending"}]);
        let input = json!({"todos": [
            {"content": "Prepare", "activeForm": "Preparing", "status": "completed", "extra": true},
            {"content": "Inspect", "activeForm": "Inspecting", "status": "in_progress"},
            {"content": "Report", "activeForm": "Reporting", "status": "pending"}
        ]});
        let (next, result) = apply(&old, &input).unwrap();
        assert_eq!(
            next,
            json!([
                {"content": "Prepare", "activeForm": "Preparing", "status": "completed"},
                {"content": "Inspect", "activeForm": "Inspecting", "status": "in_progress"},
                {"content": "Report", "activeForm": "Reporting", "status": "pending"}
            ])
        );
        assert!(result.starts_with("Todos have been modified successfully."));
    }

    #[test]
    fn empty_or_entirely_completed_replacement_clears_the_list() {
        let (old, _) = apply(
            &Value::Null,
            &json!({"todos": [
                {"content": "Inspect", "activeForm": "Inspecting", "status": "in_progress"}
            ]}),
        )
        .unwrap();
        for input in [
            json!({"todos": []}),
            json!({"todos": [
                {"content": "Inspect", "activeForm": "Inspecting", "status": "completed"}
            ]}),
        ] {
            assert_eq!(apply(&old, &input).unwrap().0, json!([]));
        }
    }

    #[test]
    fn rejects_invalid_replacements_instead_of_returning_partial_state() {
        for input in [
            json!([]),
            json!({}),
            json!({"todos": null}),
            json!({"todos": [], "extra": true}),
            json!({"todos": [null]}),
            json!({"todos": [{"content": "", "activeForm": "Inspecting", "status": "pending"}]}),
            json!({"todos": [{"content": "Inspect", "status": "pending"}]}),
            json!({"todos": [{"content": "Inspect", "activeForm": false, "status": "pending"}]}),
            json!({"todos": [
                {"content": "Prepare", "activeForm": "Preparing", "status": "completed"},
                {"content": "Inspect", "activeForm": "Inspecting", "status": "done"}
            ]}),
        ] {
            assert!(apply(&Value::Null, &input).is_err(), "accepted {input}");
        }
    }
}
