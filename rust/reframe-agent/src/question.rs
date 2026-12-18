//! Interactive questions adapted from https://github.com/Twigpine/openclaude @ 2fb88b8
//! src/tools/AskUserQuestionTool. Only the UI can supply selections or notes.
use serde_json::{json, Value};
use std::collections::HashSet;

pub fn schema() -> Value {
    let string = json!({"type":"string"});
    let option = json!({"type":"object","additionalProperties":false,"required":["label","description"],
        "properties":{"label":string,"description":string,"preview":{"type":["string","null"],"description":"Optional plain text example for a single-select choice; otherwise null"}}});
    let question = json!({"type":"object","additionalProperties":false,"required":["question","header","options","multiSelect"],
        "properties":{"question":string,"header":string,"multiSelect":{"type":"boolean"},"options":{"type":"array","minItems":2,"maxItems":4,"items":option}}});
    json!({"name":"AskUserQuestion","description":"Ask 1-4 distinct questions with short headers and 2-4 distinct choices each. Put a recommendation first with (Recommended). Other is supplied automatically. Use multiSelect for independent choices. Answers clarify preferences, not approval of tool calls.",
        "input_schema":{"type":"object","additionalProperties":false,"required":["questions"],"properties":{"questions":{"type":"array","minItems":1,"maxItems":4,"items":question}}}})
}

fn text(value: &Value) -> Result<&str, String> {
    value
        .as_str()
        .filter(|v| !v.trim().is_empty() && !v.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')))
        .ok_or_else(|| "Expected nonempty display text".into())
}

pub fn validate(input: &Value) -> Result<&[Value], String> {
    if input.as_object().is_none_or(|o| o.len() != 1) || input.to_string().len() > 32 * 1024 {
        return Err("Supply only questions, up to 32 KiB; the UI supplies answers".into());
    }
    let questions = input["questions"]
        .as_array()
        .filter(|a| (1..=4).contains(&a.len()))
        .ok_or("Expected 1-4 questions")?;
    let mut seen = HashSet::new();
    for q in questions {
        text(&q["header"])?;
        if !seen.insert(text(&q["question"])?) || q.get("multiSelect").is_some_and(|v| !v.is_boolean()) {
            return Err("Expected distinct questions and boolean multiSelect".into());
        }
        let options = q["options"]
            .as_array()
            .filter(|a| (2..=4).contains(&a.len()))
            .ok_or("Expected 2-4 choices")?;
        let mut labels = HashSet::new();
        for option in options {
            let label = text(&option["label"])?;
            if !labels.insert(label) || label.trim().eq_ignore_ascii_case("other") {
                return Err("Expected distinct options excluding Other".into());
            }
            text(&option["description"])?;
            if !option["preview"].is_null() {
                text(&option["preview"])?;
            }
        }
    }
    Ok(questions)
}

pub fn result(questions: &[Value], reply: Value) -> Result<String, String> {
    let rows = reply
        .as_array()
        .filter(|a| a.len() == questions.len())
        .ok_or("User declined or did not finish answering")?;
    let mut answers = Vec::new();
    for (q, row) in questions.iter().zip(rows) {
        let mut labels = Vec::new();
        let mut preview = None;
        let mut seen = HashSet::new();
        for choice in row["selected"].as_array().ok_or("Missing selections")? {
            let index = choice
                .as_u64()
                .filter(|i| *i < 4 && seen.insert(*i))
                .ok_or("Invalid selection")?;
            let option = &q["options"][index as usize];
            labels.push(text(&option["label"])?);
            preview = option["preview"].as_str();
        }
        if !row["other"].is_null() {
            labels.push(text(&row["other"])?);
        }
        if labels.is_empty() || q["multiSelect"] != true && labels.len() != 1 {
            return Err("Invalid number of selections".into());
        }
        let mut line = format!("{}={}", q["question"], json!(labels.join(", ")));
        if let Some(example) = preview.filter(|_| q["multiSelect"] != true) {
            line.push_str(" selected preview:\n");
            line.push_str(example);
        }
        if !row["notes"].is_null() {
            line.push_str(" user notes: ");
            line.push_str(text(&row["notes"])?);
        }
        answers.push(line);
    }
    let message = format!(
        "User has answered your questions: {}. You can now continue with the user's answers in mind.",
        answers.join(", ")
    );
    if message.len() > 65536 {
        return Err("Answers exceed the tool result limit".into());
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn answers_are_bound_to_actual_choices_and_never_accepted_from_the_model() {
        let mut input = json!({"questions":[{"question":"Which?","header":"Choice","options":[{"label":"A","description":"First","preview":"example"},{"label":"B","description":"Second"}]}]});
        let qs = validate(&input).unwrap();
        for invalid in [
            json!(null),
            json!([]),
            json!([{"selected":[2]}]),
            json!([{"selected":[0,1]}]),
            json!([{"selected":[0],"other":"extra"}]),
        ] {
            assert!(result(qs, invalid).is_err());
        }
        assert!(result(qs, json!([{"selected":[0],"notes":"please"}]))
            .unwrap()
            .contains("selected preview:\nexample user notes: please"));
        input["questions"][0]["multiSelect"] = json!(true);
        assert!(result(validate(&input).unwrap(), json!([{"selected":[1],"other":"C"}]))
            .unwrap()
            .contains("B, C"));
        input["answers"] = json!({"Which?":"A"});
        assert!(validate(&input).is_err());
    }
}
