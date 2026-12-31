use serde::{ser::SerializeMap, Serialize, Serializer};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(in crate::workspace_history) fn preview(raw: Option<&str>) -> Option<String> {
    raw.map(|s| {
        let mut chars = s.chars();
        let mut result: String = chars.by_ref().take(160).collect();
        if chars.next().is_some() {
            result.push('…');
        }
        result
    })
}

pub(super) struct Step<'a> {
    pub kind: &'static str,
    pub role: Option<&'a str>,
    pub body: &'a Value,
    pub result: Option<&'a Value>,
    repeat: Option<usize>,
}

impl Step<'_> {
    pub fn row(&self, number: usize) -> Value {
        let body = self.body;
        let tool = self.kind == "tool";
        let result = self.result.or((self.kind == "toolResult").then_some(body));
        let result_status = result.and_then(|r| match r["resultStatus"].as_str() {
            Some(s @ ("success" | "error" | "cancelled" | "permission_denied")) => Some(s),
            _ => r["is_error"]
                .as_bool()
                .map(|error| if error { "error" } else { "success" }),
        });
        let files = self
            .result
            .and_then(|r| files_modified(r))
            .or_else(|| files_modified(body));
        let files_preview = files.map(|a| a.iter().take(8).filter_map(|v| preview(v.as_str())).collect::<Vec<_>>());
        json!({
            "step": number, "kind": self.kind, "role": preview(self.role),
            "preview": preview(body.as_str().or_else(|| body["text"].as_str())
                .or_else(|| body["reason"].as_str()).or_else(|| body["error"].as_str())
                .or_else(|| body["content"].as_str())),
            "toolName": preview(if tool { body["name"].as_str() } else { None }),
            "inputSummary": if tool { preview(input_summary(&body["input"])) } else { None },
            "resultPreview": result.and_then(|r| preview(content_preview(&r["content"]))),
            "resultStatus": result_status,
            "durationMs": self.result.and_then(|r| r["durationMs"].as_u64()).or_else(|| body["durationMs"].as_u64()),
            "repeatedAttemptNumber": self.repeat,
            "filesModified": files_preview,
            "filesModifiedTruncated": files.is_some_and(|a| a.len() > 8 || a.iter().any(|v| v.as_str().is_some_and(|s| s.chars().nth(160).is_some()))),
            "retryType": preview(body["retryType"].as_str()), "attempt": body["attempt"].as_u64(),
            "maxRetries": body["maxRetries"].as_u64(), "retryDelayMs": body["retryDelayMs"].as_u64(),
        })
    }
}

fn input_summary(value: &Value) -> Option<&str> {
    ["file_path", "filePath", "pattern", "command", "url", "query"]
        .into_iter()
        .find_map(|key| value[key].as_str())
}

fn content_preview(value: &Value) -> Option<&str> {
    value
        .as_str()
        .or_else(|| value.as_array()?.iter().find_map(|b| b["text"].as_str()))
}

fn files_modified(value: &Value) -> Option<&Vec<Value>> {
    value["filesModified"]
        .as_array()
        .filter(|a| a.iter().all(Value::is_string))
}

// serde_json preserves insertion order in this workspace; repeated attempts
// compare the recorded JSON input independent of object key ordering.
struct Canonical<'a>(&'a Value);

impl Serialize for Canonical<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(object) => {
                let mut entries: Vec<_> = object.iter().collect();
                entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(key, &Canonical(value))?;
                }
                map.end()
            }
            Value::Array(values) => serializer.collect_seq(values.iter().map(Canonical)),
            value => value.serialize(serializer),
        }
    }
}

#[derive(Default)]
pub(super) struct Timeline<'a> {
    pub steps: Vec<Step<'a>>,
    users: usize,
    tools: usize,
    retries: usize,
    repeats: usize,
}

impl<'a> Timeline<'a> {
    pub fn new(messages: &'a [Value]) -> Result<Self, String> {
        let mut timeline = Self::default();
        let mut pending = HashMap::<&str, usize>::new();
        let mut attempts = HashMap::new();
        for message in messages {
            let role = message["role"].as_str();
            let content = &message["content"];
            let blocks = content
                .as_array()
                .filter(|a| !a.is_empty())
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(content));
            let mut user_request = false;
            for body in blocks {
                let mut repeat = None;
                let kind = match body["type"].as_str() {
                    Some("tool_use") if role == Some("assistant") => {
                        if let Some(id) = body["id"].as_str() {
                            pending.insert(id, timeline.steps.len());
                        }
                        if let (Some(name), Some(input)) = (body["name"].as_str(), body.get("input")) {
                            let signature = super::digest(&(name, Canonical(input)))?;
                            let count = attempts.entry(signature).or_insert(0);
                            *count += 1;
                            repeat = Some(*count);
                            timeline.repeats += usize::from(*count > 1);
                        }
                        timeline.tools += 1;
                        "tool"
                    }
                    Some("tool_result") if role == Some("user") => {
                        if let Some(i) = body["tool_use_id"].as_str().and_then(|id| pending.remove(id)) {
                            timeline.steps[i].result = Some(body);
                            continue;
                        }
                        "toolResult"
                    }
                    Some("retry") => {
                        timeline.retries += 1;
                        "retry"
                    }
                    Some("error") => "error",
                    _ => {
                        user_request |= role == Some("user");
                        if role == Some("user") {
                            "user"
                        } else {
                            "message"
                        }
                    }
                };
                timeline.steps.push(Step {
                    kind,
                    role,
                    body,
                    result: None,
                    repeat,
                });
            }
            timeline.users += usize::from(user_request);
        }
        Ok(timeline)
    }

    pub fn summary(&self, duration: Option<u64>) -> Value {
        json!({"totalSteps": self.steps.len(), "userRequests": self.users, "toolCalls": self.tools,
            "retryAttempts": self.retries, "repeatedAttempts": self.repeats, "durationMs": duration})
    }
}
