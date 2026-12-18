// Ported from OpenClaude Task{Create,Get,Update,List}Tool and utils/tasks.ts, 2fb88b8f9820f2cb2a3fc3389091feb118ca4e78.
use serde_json::{json, Map, Value};

const MAX_STATE: usize = 64 * 1024;
const STATUSES: [&str; 4] = ["pending", "in_progress", "completed", "deleted"];

fn schema(name: &str, description: &str, required: &[&str], properties: Value) -> Value {
    json!({"name":name,"description":description,"input_schema":{
        "type":"object","properties":properties,"required":required,"additionalProperties":false
    }})
}

pub(super) fn schemas() -> Vec<Value> {
    let string = json!({"type":"string"});
    let ids = json!({"type":"array","items":string});
    let metadata = json!({"type":"object","additionalProperties":true});
    let active =
        json!({"type":"string","description":"Present continuous form shown while in progress (e.g., Running tests)"});
    vec![
        schema(
            "TaskCreate",
            "Create a new task in the task list",
            &["subject", "description"],
            json!({
                "subject":string,"description":string,"activeForm":active,"metadata":metadata
            }),
        ),
        schema(
            "TaskGet",
            "Get a task by ID from the task list",
            &["taskId"],
            json!({"taskId":string}),
        ),
        schema(
            "TaskUpdate",
            "Update a task in the task list",
            &["taskId"],
            json!({
                "taskId":string,"subject":string,"description":string,"activeForm":active,"owner":string,
                "status":{"type":"string","enum":STATUSES},"addBlocks":ids,"addBlockedBy":ids,
                "metadata":{"type":"object","additionalProperties":true,"description":"Merge metadata keys; null deletes a key"}
            }),
        ),
        schema("TaskList", "List all tasks in the task list", &[], json!({})),
    ]
}

// Responses strict schemas require every property. Null means leave that
// field alone, rather than forcing a status change or replacing a subject.
pub(super) fn codex_schemas() -> Vec<Value> {
    let mut tools = schemas();
    for tool in &mut tools {
        if tool["name"] != "TaskUpdate" {
            continue;
        }
        tool["description"] = json!("Update a task. Use null for unchanged fields.");
        for (key, spec) in tool["input_schema"]["properties"].as_object_mut().unwrap() {
            if key != "taskId" && key != "metadata" {
                spec["type"] = json!([spec["type"], "null"]);
                if let Some(values) = spec.get_mut("enum").and_then(Value::as_array_mut) {
                    values.push(Value::Null);
                }
            }
        }
    }
    tools
}

fn validate<'a>(name: &str, input: &'a Value) -> Result<&'a Map<String, Value>, String> {
    let input = input.as_object().ok_or("Task input must be an object")?;
    let tool = schemas()
        .into_iter()
        .find(|tool| tool["name"] == name)
        .ok_or("Unknown task tool")?;
    let spec = &tool["input_schema"];
    for key in spec["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !input.contains_key(key) {
            return Err(format!("Missing required field: {key}"));
        }
    }
    for (key, value) in input {
        let property = &spec["properties"][key];
        let valid = match property["type"].as_str() {
            Some("string") => {
                value.is_string() && property["enum"].as_array().is_none_or(|values| values.contains(value))
            }
            Some("object") => value.is_object(),
            Some("array") => value.as_array().is_some_and(|items| items.iter().all(Value::is_string)),
            _ => return Err(format!("Unknown field: {key}")),
        };
        if !valid {
            return Err(format!("Invalid field: {key}"));
        }
    }
    Ok(input)
}

fn id_list(ids: &Value) -> impl Iterator<Item = &str> {
    ids.as_array().into_iter().flatten().filter_map(Value::as_str)
}

fn hash_ids<'a>(ids: impl Iterator<Item = &'a str>) -> String {
    ids.map(|id| format!("#{id}")).collect::<Vec<_>>().join(", ")
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

fn get(tasks: &Map<String, Value>, id: &str) -> String {
    let Some(task) = tasks.get(id) else {
        return "Task not found".into();
    };
    let mut result = format!(
        "Task #{id}: {}\nStatus: {}\nDescription: {}",
        task["subject"].as_str().unwrap_or_default(),
        task["status"].as_str().unwrap_or_default(),
        task["description"].as_str().unwrap_or_default()
    );
    for (field, label) in [("blockedBy", "Blocked by"), ("blocks", "Blocks")] {
        let ids = hash_ids(id_list(&task[field]));
        if !ids.is_empty() {
            result.push_str(&format!("\n{label}: {ids}"));
        }
    }
    result
}

fn list(tasks: &Map<String, Value>) -> String {
    let mut visible: Vec<_> = tasks
        .iter()
        .filter(|(_, task)| !truthy(&task["metadata"]["_internal"]))
        .collect();
    visible.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    let lines: Vec<_> = visible
        .into_iter()
        .map(|(id, task)| {
            let mut line = format!(
                "#{id} [{}] {}",
                task["status"].as_str().unwrap_or_default(),
                task["subject"].as_str().unwrap_or_default()
            );
            if let Some(owner) = task["owner"].as_str().filter(|owner| !owner.is_empty()) {
                line.push_str(&format!(" ({owner})"));
            }
            let blockers = hash_ids(id_list(&task["blockedBy"]).filter(|id| {
                !tasks.get(*id).is_some_and(|blocker| {
                    !truthy(&blocker["metadata"]["_internal"]) && blocker["status"] == "completed"
                })
            }));
            if !blockers.is_empty() {
                line.push_str(&format!(" [blocked by {blockers}]"));
            }
            line
        })
        .collect();
    if lines.is_empty() {
        "No tasks found".into()
    } else {
        lines.join("\n")
    }
}

fn edge(tasks: &mut Map<String, Value>, from: &str, to: &str) -> Result<(), String> {
    if !tasks.contains_key(from) || !tasks.contains_key(to) {
        return Ok(()); // Upstream ignores dependency writes to missing tasks.
    }
    for (id, field, other) in [(from, "blocks", to), (to, "blockedBy", from)] {
        let ids = tasks
            .get_mut(id)
            .and_then(|task| task.get_mut(field))
            .and_then(Value::as_array_mut)
            .ok_or("Invalid task dependencies")?;
        if !ids.iter().any(|id| id == other) {
            ids.push(json!(other));
        }
    }
    Ok(())
}

fn update(tasks: &mut Map<String, Value>, id: &str, input: &Map<String, Value>) -> Result<String, String> {
    let Some(task) = tasks.get_mut(id).and_then(Value::as_object_mut) else {
        return Ok("Task not found".into());
    };
    if input.get("status").is_some_and(|status| status == "deleted") {
        tasks.remove(id);
        for task in tasks.values_mut() {
            for field in ["blocks", "blockedBy"] {
                let ids = task
                    .get_mut(field)
                    .and_then(Value::as_array_mut)
                    .ok_or("Invalid task dependencies")?;
                ids.retain(|value| value != id);
            }
        }
        return Ok(format!("Updated task #{id} deleted"));
    }
    let mut fields = Vec::new();
    for field in ["subject", "description", "activeForm", "owner", "metadata", "status"] {
        let Some(value) = input.get(field) else { continue };
        if field == "metadata" {
            let mut merged = task.get(field).and_then(Value::as_object).cloned().unwrap_or_default();
            for (key, value) in value.as_object().ok_or("Invalid metadata")? {
                if value.is_null() {
                    merged.remove(key);
                } else {
                    merged.insert(key.clone(), value.clone());
                }
            }
            task.insert(field.into(), Value::Object(merged));
        } else if task.get(field) != Some(value) {
            task.insert(field.into(), value.clone());
        } else {
            continue;
        }
        fields.push(field);
    }
    for (param, field) in [("addBlocks", "blocks"), ("addBlockedBy", "blockedBy")] {
        let Some(ids) = input.get(param) else { continue };
        let current = &tasks[id][field];
        let additions: Vec<_> = id_list(ids)
            .filter(|other| !id_list(current).any(|existing| existing == *other))
            .collect();
        if !additions.is_empty() {
            for other in additions {
                let (from, to) = if field == "blocks" { (id, other) } else { (other, id) };
                edge(tasks, from, to)?;
            }
            fields.push(field);
        }
    }
    Ok(format!("Updated task #{id} {}", fields.join(", ")))
}

pub(super) fn apply(previous: &Value, name: &str, input: &Value) -> Result<(Value, String), String> {
    let input = validate(name, input)?;
    let mut state = if previous.is_null() {
        json!({"lastId":0,"tasks":{}})
    } else {
        previous.clone()
    };
    let mut last_id = state["lastId"].as_u64().ok_or("Invalid task state counter")?;
    let tasks = state
        .get_mut("tasks")
        .and_then(Value::as_object_mut)
        .ok_or("Invalid task state")?;
    let id = input.get("taskId").and_then(Value::as_str).unwrap_or_default();
    let result = match name {
        "TaskCreate" => {
            last_id = last_id.checked_add(1).ok_or("Task ID exhausted")?;
            let mut task = input.clone();
            task.extend([
                ("status".into(), json!("pending")),
                ("blocks".into(), json!([])),
                ("blockedBy".into(), json!([])),
            ]);
            tasks.insert(last_id.to_string(), Value::Object(task));
            format!(
                "Task #{last_id} created successfully: {}",
                input["subject"].as_str().unwrap_or_default()
            )
        }
        "TaskGet" => get(tasks, id),
        "TaskList" => list(tasks),
        "TaskUpdate" => update(tasks, id, input)?,
        _ => return Err("Unknown task tool".into()),
    };
    if previous.is_null() && name != "TaskCreate" {
        return Ok((Value::Null, result));
    }
    state["lastId"] = json!(last_id);
    if serde_json::to_vec(&state).map_err(|error| error.to_string())?.len() > MAX_STATE {
        return Err("Task state exceeds 64 KiB".into());
    }
    Ok((state, result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(state: &mut Value, name: &str, input: Value) -> String {
        let (next, result) = apply(state, name, &input).unwrap();
        *state = next;
        result
    }

    #[test]
    fn dependencies_complete_reopen_and_delete() {
        let mut state = Value::Null;
        assert_eq!(call(&mut state, "TaskList", json!({})), "No tasks found");
        for subject in ["First", "Second"] {
            call(
                &mut state,
                "TaskCreate",
                json!({"subject":subject,"description":"details"}),
            );
        }
        assert_eq!(
            call(
                &mut state,
                "TaskUpdate",
                json!({"taskId":"2","addBlockedBy":["1","1"],"owner":"dev"})
            ),
            "Updated task #2 owner, blockedBy"
        );
        assert_eq!(
            call(&mut state, "TaskList", json!({})),
            "#1 [pending] First\n#2 [pending] Second (dev) [blocked by #1]"
        );
        assert!(call(&mut state, "TaskGet", json!({"taskId":"1"})).ends_with("Blocks: #2"));
        call(&mut state, "TaskUpdate", json!({"taskId":"1","status":"completed"}));
        assert!(!call(&mut state, "TaskList", json!({})).contains("blocked by"));
        assert!(call(&mut state, "TaskGet", json!({"taskId":"2"})).ends_with("Blocked by: #1"));
        call(&mut state, "TaskUpdate", json!({"taskId":"1","status":"in_progress"}));
        assert!(call(&mut state, "TaskList", json!({})).contains("blocked by"));
        call(&mut state, "TaskUpdate", json!({"taskId":"1","status":"deleted"}));
        assert!(!call(&mut state, "TaskGet", json!({"taskId":"2"})).contains("Blocked by"));
        assert_eq!(call(&mut state, "TaskUpdate", json!({"taskId":"1"})), "Task not found");
        assert_eq!(
            call(&mut state, "TaskCreate", json!({"subject":"Third","description":""})),
            "Task #3 created successfully: Third"
        );
    }

    #[test]
    fn metadata_merge_and_strict_validation() {
        let mut state = Value::Null;
        call(
            &mut state,
            "TaskCreate",
            json!({"subject":"Hidden","description":"","metadata":{"_internal":true,"keep":123}}),
        );
        assert_eq!(call(&mut state, "TaskList", json!({})), "No tasks found");
        call(
            &mut state,
            "TaskUpdate",
            json!({"taskId":"1","metadata":{"_internal":null,"extra":[false]}}),
        );
        assert_eq!(state["tasks"]["1"]["metadata"], json!({"keep":123,"extra":[false]}));
        assert_eq!(call(&mut state, "TaskList", json!({})), "#1 [pending] Hidden");
        for (name, input) in [
            ("TaskList", json!({"extra":true})),
            ("TaskGet", json!({"taskId":1})),
            ("TaskCreate", json!({"subject":"missing description"})),
            ("TaskUpdate", json!({"taskId":"1","status":"done"})),
            ("TaskUpdate", json!({"taskId":"1","addBlocks":[1]})),
        ] {
            assert!(apply(&state, name, &input).is_err());
        }
    }

    #[test]
    fn state_limit_counts_serialized_bytes() {
        let state = Value::Null;
        let result = apply(
            &state,
            "TaskCreate",
            &json!({"subject":"A","description":"é".repeat(MAX_STATE / 2)}),
        );
        assert_eq!(result.unwrap_err(), "Task state exceeds 64 KiB");
    }
}
