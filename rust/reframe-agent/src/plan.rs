//! Session plan mode adapted from OpenClaude EnterPlanModeTool and ExitPlanModeV2Tool
//! https://github.com/Twigpine/openclaude @ 2fb88b8. Plan text lives in the locked
//! transcript rather than a second writable directory outside the workspace.
use serde_json::{json, Value};

const PATH: &str = "session://plan.md";
const LIMIT: usize = 32 * 1024;
pub const INSTRUCTIONS: &str = "\nPlan mode is active. Explore read-only with Read, Glob and Grep. Use AskUserQuestion for unresolved requirements, not approval. Write the proposed plan to session://plan.md (the only writable document). Use ExitPlanMode to present it for approval. Do not start implementation before approval.";

#[derive(Default)]
pub struct Plan {
    pub active: bool,
    pub text: String,
    read: bool,
    pub changed: bool,
}

pub fn schemas() -> [Value; 2] {
    [
        ("EnterPlanMode", "Request permission to explore and design an implementation plan before coding."),
        ("ExitPlanMode", "Present the current session://plan.md for approval. Write the plan first. No command permissions are granted."),
    ].map(|(name,description)|json!({"name":name,"description":description,"input_schema":{"type":"object","properties":{},"required":[],"additionalProperties":false}}))
}

pub fn document(name: &str, input: &Value) -> bool {
    matches!(name, "Read" | "Write" | "Edit") && input["file_path"] == PATH
}

impl Plan {
    pub fn restore(value: &Value) -> Result<Self, String> {
        let active = value["active"].as_bool().ok_or("Invalid plan mode")?;
        let text = value["text"]
            .as_str()
            .filter(|s| s.len() <= LIMIT)
            .ok_or("Invalid plan document")?
            .to_owned();
        Ok(Self {
            active,
            text,
            ..Self::default()
        })
    }
    pub fn snapshot(&self) -> Value {
        json!({"active":self.active,"text":self.text})
    }
    pub fn transition_input(&self, name: &str, input: &Value) -> Result<Value, String> {
        if input.as_object().is_none_or(|o| !o.is_empty()) {
            return Err("Plan transitions take no arguments".into());
        }
        match name {
            "EnterPlanMode" if !self.active => Ok(json!({})),
            "ExitPlanMode" if self.active && !self.text.trim().is_empty() => {
                Ok(json!({"planFilePath":PATH,"plan":self.text}))
            }
            "ExitPlanMode" if self.active => Err("Write the plan to session://plan.md first".into()),
            _ => Err("Plan transition unavailable in the current mode".into()),
        }
    }
    pub fn transition(&mut self, enter: bool) {
        self.active = enter;
        self.changed = true;
        self.read = false;
        if enter {
            self.text.clear();
        }
    }
    pub fn notice(&self, enter: bool) -> String {
        if enter {
            format!("Entered plan mode.{INSTRUCTIONS}")
        } else {
            format!("User approved the following plan. Resume within the existing scope and permission policy. No tool approvals are implied.\n\n## Approved Plan:\n{}",self.text)
        }
    }
    pub fn access(&mut self, name: &str, input: &Value) -> Result<String, String> {
        if name == "Read" {
            if self.text.is_empty() {
                return Err("No plan document yet".into());
            }
            let start = input
                .get("offset")
                .map_or(Some(1), Value::as_u64)
                .ok_or("Invalid offset")?
                .max(1);
            let count = input
                .get("limit")
                .map_or(Some(2000), Value::as_u64)
                .filter(|n| (1..=2000).contains(n))
                .ok_or("Invalid limit")?;
            let mut rows = Vec::new();
            for (i, line) in self
                .text
                .lines()
                .enumerate()
                .skip((start - 1) as usize)
                .take(count as usize)
            {
                rows.push(format!("{:>6}→{line}", i + 1));
            }
            if rows.is_empty() {
                return Err("Offset beyond plan document".into());
            }
            self.read = true;
            return Ok(rows.join("\n"));
        }
        if !self.active || !self.text.is_empty() && !self.read {
            return Err("Enter plan mode and Read an existing plan before changing it".into());
        }
        let next = match name {
            "Write" => input["content"].as_str().ok_or("Missing plan content")?.to_owned(),
            "Edit" => {
                let old = input["old_string"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("Missing old_string")?;
                let new = input["new_string"].as_str().ok_or("Missing new_string")?;
                let count = self.text.matches(old).count();
                if count == 0 || count > 1 && input["replace_all"] != true {
                    return Err("Plan match missing or ambiguous".into());
                }
                if new.len() > LIMIT || self.text.len() - count * old.len() + count * new.len() > LIMIT {
                    return Err("Plan exceeds 32 KiB".into());
                }
                self.text.replace(old, new)
            }
            _ => return Err("Unknown plan operation".into()),
        };
        if next.trim().is_empty() || next.len() > LIMIT {
            return Err("Expected a nonempty plan up to 32 KiB".into());
        }
        self.text = next;
        self.changed = true;
        self.read = false;
        Ok(format!("Saved {PATH}"))
    }
}
