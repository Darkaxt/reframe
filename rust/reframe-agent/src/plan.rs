//! Session plan mode adapted from OpenClaude EnterPlanModeTool and ExitPlanModeV2Tool
//! https://github.com/Twigpine/openclaude @ 2fb88b8. Plan text lives in the locked
//! transcript rather than a second writable directory outside the workspace.
use serde_json::{json, Value};

const PATH: &str = "session://plan.md";
const LIMIT: usize = 32 * 1024;
pub const INSTRUCTIONS: &str = "\nPlan mode is active. Explore read-only with Read, Glob and Grep. Use AskUserQuestion for unresolved requirements, not approval. Write the proposed plan to session://plan.md (the only writable document). Use ExitPlanMode to present it for approval. Do not start implementation before approval.";

fn canonical(value: &str) -> Result<String, String> {
    let value = value.replace("\r\n", "\n");
    if value.len() > LIMIT
        || value.chars().any(|c| {
            c.is_control() && !matches!(c, '\n' | '\t')
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return Err("Plan exceeds 32 KiB or contains unsafe display controls".into());
    }
    Ok(value)
}

#[derive(Clone, Default)]
pub struct Plan {
    pub active: bool,
    pub text: String,
    read: bool,
    needs_revision: bool,
    pub review_record: Option<Value>,
    pub generation: u64,
    title: Option<String>,
    turns: u8,
    exit_approved: Option<bool>,
    pub more_questions: bool,
    pub initialized: bool,
    pub changed: bool,
}

pub fn schemas() -> [Value; 2] {
    let enter = json!({"name":"EnterPlanMode","description":"Plan nontrivial changes with design decisions before coding. Skip obvious edits and research-only work. Explore before asking questions.","input_schema":{"type":"object","properties":{},"required":[],"additionalProperties":false}});
    let exit = json!({"name":"ExitPlanMode","description":"Present session://plan.md to the user. For implementation plans only. Requested Bash actions are advisory, never grants. The user may leave without authorizing implementation.","input_schema":{"type":"object","additionalProperties":false,"properties":{"allowedPrompts":{"anyOf":[{"type":"array","items":{"type":"object","properties":{"tool":{"type":"string","enum":["Bash"]},"prompt":{"type":"string"}},"required":["tool","prompt"],"additionalProperties":false}},{"type":"null"}]}},"required":[]}});
    [enter, exit]
}

pub fn document(name: &str, input: &Value) -> bool {
    matches!(name, "Read" | "Write" | "Edit") && input["file_path"] == PATH
}

impl Plan {
    pub fn fresh(active: bool) -> Self {
        Self {
            active,
            initialized: true,
            changed: true,
            ..Self::default()
        }
    }
    pub fn restore(value: &Value) -> Result<Self, String> {
        let active = value["active"].as_bool().ok_or("Invalid plan mode")?;
        let text = canonical(value["text"].as_str().ok_or("Invalid plan document")?)?;
        let needs_revision = value
            .get("needsRevision")
            .map_or(Some(false), Value::as_bool)
            .ok_or("Invalid plan revision state")?;
        Ok(Self {
            active,
            text,
            title: value["title"].as_str().map(str::to_owned),
            needs_revision,
            turns: value["planningTurns"].as_u64().unwrap_or_default().min(24) as u8,
            exit_approved: value["exitApproved"].as_bool(),
            review_record: value.get("review").filter(|v| v.is_object()).cloned(),
            generation: value["generation"].as_u64().unwrap_or_default(),
            more_questions: value["moreQuestions"] == true,
            initialized: true,
            ..Self::default()
        })
    }
    pub fn snapshot(&self) -> Value {
        json!({"active":self.active,"text":self.text,"needsRevision":self.needs_revision,"title":self.title,
            "review":self.review_record,"generation":self.generation,"planningTurns":self.turns,"exitApproved":self.exit_approved,"moreQuestions":self.more_questions})
    }
    pub fn reminder(&self, interview: bool) -> String {
        if self.more_questions {
            return "\nThe user requested more questions before any work. Use AskUserQuestion now. No other action is available.".into();
        }
        if !self.active {
            return match self.exit_approved {
                Some(true) => format!("\nPlanning ended with approval of {PATH}. Tool permissions did not change."),
                Some(false) => {
                    format!("\nPlanning ended without approval. Do not implement {PATH} without new instructions.")
                }
                None => String::new(),
            };
        }
        if !self.turns.is_multiple_of(5) {
            return String::new();
        }
        let mut text = INSTRUCTIONS.to_owned();
        if self.turns == 0 {
            if self.needs_revision {
                text.push_str(" Read the previous draft, decide whether the task changed, and revise or replace it. Previous approval does not carry over.");
            }
            text.push_str(if interview {
                " Alternate read-only exploration and draft updates with small batches of unresolved questions. Converge on one proposal."
            } else {
                " Understand the task and existing patterns. Design alternatives, review the recommended approach against the request, then write a concise final plan with context, affected files, reuse opportunities and end-to-end verification steps."
            });
        }
        text.push_str(" Finish with AskUserQuestion for clarification or ExitPlanMode for review. Never ask for approval in prose.");
        text
    }
    pub fn queried(&mut self) {
        if self.active && !self.more_questions {
            self.turns = (self.turns + 1) % 25;
        }
        self.exit_approved = None;
    }
    pub fn approved(&mut self) {
        self.exit_approved = Some(true);
        if self.title.is_none() {
            self.title = self
                .text
                .chars()
                .take(1000)
                .collect::<String>()
                .lines()
                .map(|line| line.trim().trim_start_matches('#').trim())
                .find(|s| !s.is_empty())
                .map(|s| s.chars().take(80).collect());
        }
    }
    pub fn questions_requested(&mut self, more: bool) {
        self.changed |= self.more_questions != more;
        self.more_questions = more;
    }
    pub fn transition_input(&self, name: &str, input: &Value) -> Result<Value, String> {
        let fields = input.as_object().ok_or("Expected a plan request")?;
        if fields
            .keys()
            .any(|key| name != "ExitPlanMode" || key != "allowedPrompts")
            || input.to_string().len() > 8192
        {
            return Err("Only advisory allowedPrompts may be supplied on exit".into());
        }
        if !input["allowedPrompts"].is_null() {
            for item in input["allowedPrompts"]
                .as_array()
                .ok_or("Expected a list of requested actions")?
            {
                if item.as_object().is_none_or(|obj| obj.len() != 2)
                    || item["tool"] != "Bash"
                    || item["prompt"]
                        .as_str()
                        .is_none_or(|s| s.trim().is_empty() || canonical(s).is_err())
                {
                    return Err("Expected a Bash action with a nonempty prompt".into());
                }
            }
        }
        match name {
            "EnterPlanMode" if !self.active => Ok(json!({})),
            "ExitPlanMode" if self.active && self.needs_revision => {
                Err("Read and update the previous proposal before submitting it again".into())
            }
            "ExitPlanMode" if self.active => Ok(
                json!({"planFilePath":PATH,"plan":self.text,"allowedPrompts":input["allowedPrompts"].as_array().map(Vec::as_slice).unwrap_or_default()}),
            ),
            _ => Err("Plan transition unavailable in the current mode".into()),
        }
    }
    pub fn forget_read(&mut self) {
        self.read = false;
    }
    pub fn transition(&mut self, enter: bool) {
        self.initialized = true;
        self.active = enter;
        self.changed = true;
        self.read = false;
        self.turns = 0;
        self.exit_approved = (!enter).then_some(false);
        self.more_questions = false;
        self.needs_revision = enter && !self.text.is_empty();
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
            self.read = false;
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
                let old = canonical(old)?;
                let new = canonical(input["new_string"].as_str().ok_or("Missing new_string")?)?;
                let count = self.text.matches(&old).count();
                if count == 0 || count > 1 && input["replace_all"] != true {
                    return Err("Plan match missing or ambiguous".into());
                }
                if new.len() > LIMIT || self.text.len() - count * old.len() + count * new.len() > LIMIT {
                    return Err("Plan exceeds 32 KiB".into());
                }
                self.text.replace(&old, &new)
            }
            _ => return Err("Unknown plan operation".into()),
        };
        self.save(&next)
    }
    pub fn save(&mut self, value: &str) -> Result<String, String> {
        let next = canonical(value)?;
        if !self.active || next.trim().is_empty() || self.text == next {
            return Err("Expected a revised nonempty draft in plan mode".into());
        }
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or("Plan revision counter exhausted")?;
        self.review_record = None;
        self.needs_revision = false;
        self.text = next;
        self.changed = true;
        self.read = false;
        Ok(format!("Saved {PATH}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminders_resume_and_exit_once_without_reusing_a_title_or_approval() {
        let mut p = Plan::fresh(true);
        assert!(p.reminder(true).contains("Alternate"));
        for turn in 0..=50 {
            let notice = p.reminder(false);
            assert_eq!(notice.contains("end-to-end"), turn % 25 == 0);
            assert_eq!(notice.contains(PATH), turn % 5 == 0);
            p.queried();
            p = Plan::restore(&p.snapshot()).unwrap();
        }
        p.save("\n## First proposal\ntext").unwrap();
        p.transition(false);
        p.approved();
        assert_eq!(p.title.as_deref(), Some("First proposal"));
        assert!(p.reminder(false).contains("with approval"));
        p.queried();
        assert!(p.reminder(false).is_empty());
        p.transition(true);
        assert!(p.reminder(false).contains("Previous approval"));
        p.save("Replacement").unwrap();
        p.transition(false);
        p.approved();
        assert_eq!(p.title.as_deref(), Some("First proposal"));
    }

    #[test]
    fn advisory_actions_cannot_replace_the_draft_or_authorize_an_empty_plan() {
        let p = Plan::fresh(true);
        let prompts = json!([{"tool":"Bash","prompt":"run tests"}]);
        let view = p
            .transition_input("ExitPlanMode", &json!({"allowedPrompts":prompts}))
            .unwrap();
        assert_eq!(view["allowedPrompts"], prompts);
        assert_eq!(view["plan"], "");
        assert!(p.transition_input("ExitPlanMode", &json!({"plan":"not mine"})).is_err());
        assert!(p
            .transition_input(
                "ExitPlanMode",
                &json!({"allowedPrompts":[{"tool":"Write","prompt":"write"}]})
            )
            .is_err());
    }

    #[test]
    fn reentry_preserves_text_but_requires_fresh_read_and_revision() {
        let mut plan = Plan::default();
        plan.transition(true);
        plan.save("one\r\ntwo\r\n\r\n").unwrap();
        plan.transition(false);
        plan.transition(true);
        let mut plan = Plan::restore(&plan.snapshot()).unwrap();
        assert_eq!(plan.text, "one\ntwo\n\n");
        assert!(plan.transition_input("ExitPlanMode", &json!({})).is_err());
        let edit = json!({"old_string":"one\r\ntwo","new_string":"three"});
        assert!(plan.access("Edit", &edit).is_err());
        plan.access("Read", &json!({})).unwrap();
        assert!(plan.access("Read", &json!({"offset":90})).is_err());
        assert!(plan.access("Edit", &edit).is_err());
        plan.access("Read", &json!({})).unwrap();
        plan.access("Edit", &edit).unwrap();
        for invalid in ["\x1b[2J", "x\ry", "\u{202e}abc", &"x".repeat(40 * 1024)] {
            assert!(plan.save(invalid).is_err());
        }
        assert_eq!(
            plan.transition_input("ExitPlanMode", &json!({})).unwrap()["plan"],
            "three\n\n"
        );
    }
}
