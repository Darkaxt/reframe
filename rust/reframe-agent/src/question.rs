//! Interactive questions adapted from https://github.com/Twigpine/openclaude @ 2fb88b8
//! src/tools/AskUserQuestionTool. Only the UI can supply selections or notes.
use serde_json::{json, Map, Value};
use std::collections::HashSet;

const MAX_INPUT_BYTES: usize = 32 * 1024;
const MAX_RESULT_BYTES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewFormat {
    Markdown,
    Html,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuestionKind {
    Choice,
    Text,
    Number,
}

pub fn format() -> PreviewFormat {
    match std::env::var("OPENCLAUDE_QUESTION_PREVIEW_FORMAT")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("html") => PreviewFormat::Html,
        _ => PreviewFormat::Markdown,
    }
}

pub fn schema() -> Value {
    schema_with_preview(Some(format()))
}

pub fn schema_with_preview(preview_format: Option<PreviewFormat>) -> Value {
    let string = json!({"type": "string"});
    let nullable_string = json!({"type": ["string", "null"]});
    let nullable_number = json!({"type": ["number", "null"]});

    let mut option_props = Map::new();
    option_props.insert("label".into(), string.clone());
    option_props.insert("description".into(), string.clone());
    if preview_format.is_some() {
        option_props.insert(
            "preview".into(),
            json!({
                "type": ["string", "null"],
                "description": "Optional preview content for a single-select choice; otherwise null"
            }),
        );
    }
    let option = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["label", "description"],
        "properties": Value::Object(option_props),
    });

    let question = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["question", "header"],
        "properties": {
            "question": string,
            "header": {
                "type": "string",
                "description": "Short chip label (max 12 chars guidance)"
            },
            "kind": {
                "type": ["string", "null"],
                "enum": ["choice", "text", "number", null],
                "description": "Question kind; omitted or null defaults to choice"
            },
            "options": {
                "anyOf": [
                    {
                        "type": "array",
                        "minItems": 2,
                        "maxItems": 4,
                        "items": option
                    },
                    {"type": "null"}
                ],
                "description": "2-4 distinct choices for choice questions; null for text or number"
            },
            "multiSelect": {
                "type": ["boolean", "null"],
                "description": "Allow multiple selections on choice questions; defaults to false"
            },
            "min": nullable_number,
            "max": nullable_number,
            "step": nullable_number,
            "defaultValue": nullable_number,
            "unit": nullable_string
        }
    });

    let metadata = json!({
        "anyOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["source"],
                "properties": {
                    "source": {
                        "type": ["string", "null"],
                        "description": "Optional internal source tag; not shown to user"
                    }
                }
            },
            {"type": "null"}
        ]
    });

    let mut description = String::from(
        "Ask 1-4 distinct questions with short headers (max 12 chars). Put important questions first and split long batches. \
         Default kind is choice (2-4 distinct options; put a recommendation first with (Recommended); Other is supplied automatically; never add filler or Skip; use multiSelect for independent choices). \
         Use kind \"text\" for free text (no options) or \"number\" for numeric input (required finite min/max, optional step/defaultValue/unit, no options). \
         Answers clarify preferences and never approve plans or tool calls.",
    );
    match preview_format {
        Some(PreviewFormat::Markdown) => {
            description
                .push_str(" Optional option.preview supports plain text or Markdown for single-select comparisons.");
        }
        Some(PreviewFormat::Html) => {
            description.push_str(
                " Optional option.preview must be an HTML fragment wrapped in a tag (no html, body, doctype, script, or style).",
            );
        }
        None => {}
    }

    json!({
        "name": "AskUserQuestion",
        "description": description,
        "input_schema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["questions"],
            "properties": {
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 4,
                    "items": question
                },
                "metadata": metadata
            }
        }
    })
}

fn is_unsafe_char(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || matches!(
            c,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

fn safe_text(value: &Value) -> Result<&str, String> {
    value
        .as_str()
        .filter(|v| !v.trim().is_empty() && !v.chars().any(is_unsafe_char))
        .ok_or_else(|| "Expected nonempty safe display text".into())
}

fn question_kind(q: &Map<String, Value>) -> Result<QuestionKind, String> {
    match q.get("kind") {
        None | Some(Value::Null) => Ok(QuestionKind::Choice),
        Some(Value::String(s)) if s == "choice" => Ok(QuestionKind::Choice),
        Some(Value::String(s)) if s == "text" => Ok(QuestionKind::Text),
        Some(Value::String(s)) if s == "number" => Ok(QuestionKind::Number),
        _ => Err("Invalid question kind".into()),
    }
}

fn finite_number(value: &Value) -> Result<f64, String> {
    value
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| "Expected finite number".into())
}

fn on_step(val: f64, min: f64, step: f64) -> bool {
    let diff = val - min;
    let ratio = diff / step;
    if !diff.is_finite() || !ratio.is_finite() {
        return false;
    }
    let nearest = ratio.round();
    (ratio - nearest).abs() <= 1e-9
}

pub fn validate_html_preview(preview: &str) -> Result<(), String> {
    let lower = preview.to_ascii_lowercase();
    for forbidden in ["<html", "<body", "<!doctype"] {
        if has_tag_prefix(&lower, forbidden) {
            return Err("HTML preview must be a fragment, not a full document".into());
        }
    }
    for forbidden in ["<script", "<style"] {
        if has_tag_prefix(&lower, forbidden) {
            return Err("HTML preview must not contain script or style tags".into());
        }
    }
    if !has_html_element(&lower) {
        return Err("HTML preview must contain an HTML element tag".into());
    }
    Ok(())
}

fn has_tag_prefix(lower: &str, needle: &str) -> bool {
    let tag = &needle[1..];
    let bytes = lower.as_bytes();
    let mut i = 0;
    while let Some(pos) = lower[i..].find('<') {
        let start = i + pos + 1;
        let rest = lower[start..].trim_start();
        if let Some(after) = rest.strip_prefix(tag) {
            let next = after.as_bytes().first().copied();
            if next.is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'-' && b != b'_') {
                return true;
            }
        }
        if start >= bytes.len() {
            break;
        }
        i = start;
    }
    false
}

fn has_html_element(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphabetic() {
            if let Some(end) = lower[i + 2..].find('>') {
                if i + 2 + end < bytes.len() {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

pub fn validate(input: &Value) -> Result<&[Value], String> {
    validate_with_preview(input, Some(format()))
}

pub fn validate_with_preview(input: &Value, preview_format: Option<PreviewFormat>) -> Result<&[Value], String> {
    if input.to_string().len() > MAX_INPUT_BYTES {
        return Err("Input exceeds 32 KiB limit".into());
    }
    let obj = input.as_object().ok_or("Expected object with questions")?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "questions" | "metadata") {
            return Err("Supply only questions and optional metadata; the UI supplies answers".into());
        }
    }
    if let Some(meta) = obj.get("metadata").filter(|v| !v.is_null()) {
        let m = meta.as_object().ok_or("Invalid metadata object")?;
        for (k, v) in m {
            if k != "source" {
                return Err("Unexpected metadata field".into());
            }
            if !v.is_null() {
                safe_text(v)?;
            }
        }
    }
    let questions = obj
        .get("questions")
        .and_then(Value::as_array)
        .filter(|a| (1..=4).contains(&a.len()))
        .ok_or("Expected 1-4 questions")?;

    let mut seen_questions = HashSet::new();
    for q in questions {
        validate_question(q, &mut seen_questions, preview_format)?;
    }
    Ok(questions)
}

fn validate_question<'a>(
    q: &'a Value,
    seen_questions: &mut HashSet<&'a str>,
    preview_format: Option<PreviewFormat>,
) -> Result<(), String> {
    let obj = q.as_object().ok_or("Expected question object")?;
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "question"
                | "header"
                | "kind"
                | "options"
                | "multiSelect"
                | "min"
                | "max"
                | "step"
                | "defaultValue"
                | "unit"
        ) {
            return Err("Unexpected question field".into());
        }
    }
    let q_text = safe_text(obj.get("question").unwrap_or(&Value::Null))?;
    safe_text(obj.get("header").unwrap_or(&Value::Null))?;
    if !seen_questions.insert(q_text) {
        return Err("Expected distinct questions".into());
    }
    match question_kind(obj)? {
        QuestionKind::Choice => validate_choice_question(obj, q_text, preview_format),
        QuestionKind::Text => validate_text_question(obj),
        QuestionKind::Number => validate_number_question(obj),
    }
}

fn validate_choice_question(
    obj: &Map<String, Value>,
    q_text: &str,
    preview_format: Option<PreviewFormat>,
) -> Result<(), String> {
    if obj.get("multiSelect").is_some_and(|v| !v.is_null() && !v.is_boolean()) {
        return Err("Expected boolean multiSelect".into());
    }
    for field in ["min", "max", "step", "defaultValue", "unit"] {
        if obj.get(field).is_some_and(|v| !v.is_null()) {
            return Err("Numeric constraints are only valid for number questions".into());
        }
    }
    let options = obj
        .get("options")
        .and_then(Value::as_array)
        .ok_or("Expected 2-4 choices")?;
    if !(2..=4).contains(&options.len()) {
        return Err("Expected 2-4 choices; single-option questions are not shown".into());
    }
    let mut labels = HashSet::new();
    for opt in options {
        let opt_obj = opt.as_object().ok_or("Expected option object")?;
        for key in opt_obj.keys() {
            if !matches!(key.as_str(), "label" | "description" | "preview") {
                return Err("Unexpected option field".into());
            }
        }
        let label = safe_text(opt_obj.get("label").unwrap_or(&Value::Null))?;
        if !labels.insert(label) || label.trim().eq_ignore_ascii_case("other") {
            return Err("Expected distinct options excluding Other".into());
        }
        safe_text(opt_obj.get("description").unwrap_or(&Value::Null))?;
        if let Some(preview_val) = opt_obj.get("preview").filter(|v| !v.is_null()) {
            let preview = safe_text(preview_val)?;
            if preview_format == Some(PreviewFormat::Html) {
                validate_html_preview(preview)
                    .map_err(|e| format!("Option \"{label}\" in question \"{q_text}\": {e}"))?;
            }
        }
    }
    Ok(())
}

fn validate_text_question(obj: &Map<String, Value>) -> Result<(), String> {
    for field in ["options", "multiSelect", "min", "max", "step", "defaultValue", "unit"] {
        if obj.get(field).is_some_and(|v| !v.is_null()) {
            return Err("Text questions must not include options or numeric constraints".into());
        }
    }
    Ok(())
}

fn validate_number_question(obj: &Map<String, Value>) -> Result<(), String> {
    for field in ["options", "multiSelect"] {
        if obj.get(field).is_some_and(|v| !v.is_null()) {
            return Err("Number questions must not include options or multiSelect".into());
        }
    }
    let min = finite_number(obj.get("min").unwrap_or(&Value::Null))?;
    let max = finite_number(obj.get("max").unwrap_or(&Value::Null))?;
    if min > max {
        return Err("Number min must not exceed max".into());
    }
    let step = match obj.get("step") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = finite_number(v)?;
            if s <= 0.0 {
                return Err("Number step must be positive".into());
            }
            Some(s)
        }
    };
    if let Some(dv) = obj.get("defaultValue").filter(|v| !v.is_null()) {
        let val = finite_number(dv)?;
        if val < min || val > max {
            return Err("Number defaultValue out of range".into());
        }
        if let Some(s) = step {
            if !on_step(val, min, s) {
                return Err("Number defaultValue is not on step from min".into());
            }
        }
    }
    if let Some(u) = obj.get("unit").filter(|v| !v.is_null()) {
        safe_text(u)?;
    }
    Ok(())
}

fn parse_reply(reply: &Value, planning: bool) -> Result<(&str, &[Value]), String> {
    if reply.is_null() {
        return Err("User declined to answer questions".into());
    }
    if let Some(rows) = reply.as_array() {
        return Ok(("submit", rows));
    }
    let obj = reply.as_object().ok_or("User declined or did not finish answering")?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "outcome" | "rows") {
            return Err("Unexpected reply field".into());
        }
    }
    let outcome = obj
        .get("outcome")
        .and_then(Value::as_str)
        .filter(|o| matches!(*o, "submit" | "chat" | "finish" | "more"))
        .ok_or("Invalid reply outcome")?;
    if outcome == "finish" && !planning {
        return Err("Finish planning is only available in plan mode".into());
    }
    let rows = obj.get("rows").and_then(Value::as_array).ok_or("Missing reply rows")?;
    Ok((outcome, rows))
}

fn parse_images(row: &Map<String, Value>, all_images: &mut Vec<Value>) -> Result<Vec<usize>, String> {
    let Some(val) = row.get("images").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or("Expected images array")?;
    let mut markers = Vec::with_capacity(arr.len());
    for item in arr {
        let s = safe_text(item)?;
        all_images.push(Value::String(s.to_string()));
        markers.push(all_images.len());
    }
    Ok(markers)
}

fn format_image_markers(markers: &[usize]) -> String {
    markers
        .iter()
        .map(|n| format!("[image #{n}]"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn process_choice_row(
    q: &Map<String, Value>,
    row: &Map<String, Value>,
    all_images: &mut Vec<Value>,
) -> Result<(String, Option<Value>, Vec<usize>), String> {
    for key in row.keys() {
        if !matches!(key.as_str(), "selected" | "other" | "notes" | "images") {
            return Err("Unexpected choice reply field".into());
        }
    }
    let options = q
        .get("options")
        .and_then(Value::as_array)
        .ok_or("Missing question options")?;
    let multi = q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false);
    let has_preview = options.iter().any(|o| o.get("preview").is_some_and(|v| !v.is_null()));
    let selected = row
        .get("selected")
        .and_then(Value::as_array)
        .ok_or("Missing selections")?;

    let mut labels = Vec::new();
    let mut seen = HashSet::new();
    let mut derived_preview: Option<&str> = None;
    for choice in selected {
        let idx = choice
            .as_u64()
            .filter(|i| (*i as usize) < options.len() && seen.insert(*i))
            .ok_or("Invalid selection")? as usize;
        let opt = &options[idx];
        labels.push(safe_text(&opt["label"])?.to_string());
        derived_preview = opt.get("preview").and_then(Value::as_str);
    }

    let other = match row.get("other") {
        None | Some(Value::Null) => None,
        Some(v) => Some(safe_text(v)?.trim().to_string()),
    };
    if !multi && has_preview && other.is_some() {
        return Err("Preview single-select questions require choosing an option, not Other".into());
    }
    if let Some(ref o) = other {
        labels.push(o.clone());
    }

    let markers = parse_images(row, all_images)?;
    if labels.is_empty() && !markers.is_empty() {
        if !multi && has_preview {
            return Err("Preview single-select questions require choosing an option, not Other".into());
        }
        labels.push("[Other: attached image]".to_string());
    }
    if labels.is_empty() || (!multi && labels.len() != 1) {
        return Err("Invalid number of selections".into());
    }

    let preview = if !multi && selected.len() == 1 && other.is_none() {
        derived_preview.map(str::to_string)
    } else {
        None
    };
    let notes = match row.get("notes") {
        None | Some(Value::Null) => None,
        Some(v) => Some(safe_text(v)?.trim().to_string()),
    };

    let annotation = if preview.is_some() || notes.is_some() {
        let mut ann = Map::new();
        if let Some(p) = preview {
            ann.insert("preview".into(), Value::String(p));
        }
        if let Some(n) = notes {
            ann.insert("notes".into(), Value::String(n));
        }
        Some(Value::Object(ann))
    } else {
        None
    };

    Ok((labels.join(", "), annotation, markers))
}

fn process_text_row(row: &Map<String, Value>, all_images: &mut Vec<Value>) -> Result<(String, Vec<usize>), String> {
    for key in row.keys() {
        if !matches!(key.as_str(), "value" | "images") {
            return Err("Unexpected text reply field".into());
        }
    }
    let val = safe_text(row.get("value").unwrap_or(&Value::Null))?.trim().to_string();
    let markers = parse_images(row, all_images)?;
    Ok((val, markers))
}

fn process_number_row(
    q: &Map<String, Value>,
    row: &Map<String, Value>,
    all_images: &mut Vec<Value>,
) -> Result<(String, Vec<usize>), String> {
    for key in row.keys() {
        if !matches!(key.as_str(), "value" | "images") {
            return Err("Unexpected number reply field".into());
        }
    }
    let raw = safe_text(row.get("value").unwrap_or(&Value::Null))?.trim();
    let num: f64 = raw.parse().map_err(|_| "Invalid numeric answer")?;
    if !num.is_finite() {
        return Err("Numeric answer must be finite".into());
    }
    let min = finite_number(q.get("min").unwrap_or(&Value::Null))?;
    let max = finite_number(q.get("max").unwrap_or(&Value::Null))?;
    if num < min || num > max {
        return Err("Numeric answer out of range".into());
    }
    if let Some(step_val) = q.get("step").filter(|v| !v.is_null()) {
        let step = finite_number(step_val)?;
        if step <= 0.0 || !on_step(num, min, step) {
            return Err("Numeric answer is not on step from min".into());
        }
    }
    let markers = parse_images(row, all_images)?;
    let display = match q.get("unit").and_then(Value::as_str) {
        Some(unit) => format!("{raw} {}", unit.trim()),
        None => raw.to_string(),
    };
    Ok((display, markers))
}

pub fn answer(questions: &[Value], reply: Value, planning: bool) -> Result<Value, String> {
    let (outcome, rows) = parse_reply(&reply, planning)?;
    if rows.len() != questions.len() {
        return Err("Reply row count must match question count".into());
    }

    let mut answers_map = Map::new();
    let mut annotations_map = Map::new();
    let mut all_images = Vec::new();
    let mut lines = Vec::with_capacity(questions.len());

    for (q_val, row_val) in questions.iter().zip(rows) {
        let q = q_val.as_object().ok_or("Invalid question")?;
        let q_text = safe_text(q.get("question").unwrap_or(&Value::Null))?;
        if row_val.is_null() {
            lines.push(format!("{}=(unanswered)", json!(q_text)));
            continue;
        }
        let row = row_val.as_object().ok_or("Expected reply row object")?;
        let (ans_str, annotation, markers) = match question_kind(q)? {
            QuestionKind::Choice => process_choice_row(q, row, &mut all_images)?,
            QuestionKind::Text => {
                let (v, m) = process_text_row(row, &mut all_images)?;
                (v, None, m)
            }
            QuestionKind::Number => {
                let (v, m) = process_number_row(q, row, &mut all_images)?;
                (v, None, m)
            }
        };

        let mut line = format!("{}={}", json!(q_text), json!(ans_str));
        if let Some(ann) = annotation {
            if let Some(preview) = ann.get("preview").and_then(Value::as_str) {
                line.push_str(" selected preview:\n");
                line.push_str(preview);
            }
            if let Some(notes) = ann.get("notes").and_then(Value::as_str) {
                line.push_str(" user notes: ");
                line.push_str(notes);
            }
            annotations_map.insert(q_text.to_string(), ann);
        }
        if !markers.is_empty() {
            line.push_str(" attached images: ");
            line.push_str(&format_image_markers(&markers));
        }
        answers_map.insert(q_text.to_string(), Value::String(ans_str));
        lines.push(line);
    }

    let joined = lines.join(", ");
    let text = match outcome {
        "submit" => format!(
            "User has answered your questions: {joined}. You can now continue with the user's answers in mind."
        ),
        "chat" => format!(
            "User chose to chat about your questions: {joined}. Clarify with the user before proceeding; this is not approval."
        ),
        "finish" => format!(
            "User chose to skip the interview and finish planning: {joined}. Proceed to draft the plan; this is not approval."
        ),
        "more" => format!(
            "User requested more questions before doing work: {joined}. Ask follow-up clarifying questions before proceeding."
        ),
        _ => unreachable!(),
    };
    if text.len() > MAX_RESULT_BYTES {
        return Err("Answers exceed the tool result limit".into());
    }

    Ok(json!({
        "outcome": outcome,
        "text": text,
        "answers": Value::Object(answers_map),
        "annotations": Value::Object(annotations_map),
        "images": Value::Array(all_images),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice_question() -> Value {
        json!({
            "question": "Which?",
            "header": "Choice",
            "options": [
                {"label": "A", "description": "First", "preview": "example"},
                {"label": "B", "description": "Second"}
            ]
        })
    }

    fn plain_choice_question() -> Value {
        json!({
            "question": "Color?",
            "header": "Color",
            "options": [
                {"label": "Red", "description": "Warm"},
                {"label": "Blue", "description": "Cool"}
            ]
        })
    }

    fn assert_strict_schema_recursive(node: &Value) {
        let Some(obj) = node.as_object() else {
            return;
        };
        if obj.get("type").and_then(Value::as_str) == Some("object") {
            assert_eq!(obj.get("additionalProperties"), Some(&json!(false)));
            let props = obj
                .get("properties")
                .and_then(Value::as_object)
                .expect("object must have properties");
            assert!(!props.is_empty(), "no empty dynamic objects");
            let req = obj
                .get("required")
                .and_then(Value::as_array)
                .expect("object must have required");
            assert_eq!(req.len(), props.len());
            for key in props.keys() {
                assert!(req.iter().any(|v| v.as_str() == Some(key.as_str())));
            }
            for child in props.values() {
                assert_strict_schema_recursive(child);
            }
        }
        if let Some(items) = obj.get("items") {
            assert_strict_schema_recursive(items);
        }
        for comb in ["anyOf", "oneOf", "allOf"] {
            if let Some(branches) = obj.get(comb).and_then(Value::as_array) {
                for branch in branches {
                    assert_strict_schema_recursive(branch);
                }
            }
        }
    }

    #[test]
    fn strict_codex_schema_transform_is_valid_with_nullable_fields() {
        for fmt in [None, Some(PreviewFormat::Markdown), Some(PreviewFormat::Html)] {
            let tool = schema_with_preview(fmt);
            let transformed = crate::codex_schema::tools(&[tool]);
            assert_eq!(transformed.len(), 1);
            let params = &transformed[0]["parameters"];
            assert_eq!(transformed[0]["strict"], json!(true));
            assert_strict_schema_recursive(params);
            assert!(params["properties"].get("answers").is_none());
            assert!(params["properties"].get("annotations").is_none());
            let meta_branches = params["properties"]["metadata"]["anyOf"].as_array().unwrap();
            assert_eq!(meta_branches[0]["additionalProperties"], json!(false));
            assert_eq!(meta_branches[0]["required"], json!(["source"]));
            let q_props = &params["properties"]["questions"]["items"]["properties"];
            let opt_branches = q_props["options"]["anyOf"].as_array().unwrap();
            assert_eq!(opt_branches[0]["items"]["additionalProperties"], json!(false));
        }
        assert!(schema_with_preview(None)["description"]
            .as_str()
            .unwrap()
            .find("option.preview")
            .is_none());
        assert!(schema_with_preview(Some(PreviewFormat::Html))["description"]
            .as_str()
            .unwrap()
            .contains("HTML fragment"));
    }

    #[test]
    fn validate_rejects_model_answers_bounds_control_and_bidi_chars() {
        let mut input = json!({"questions": [choice_question()]});
        assert!(validate(&input).is_ok());

        input["metadata"] = json!({"source": "remember"});
        assert!(validate(&input).is_ok());

        let mut forged = input.clone();
        forged["answers"] = json!({"Which?": "A"});
        assert!(validate(&forged).is_err());

        let mut forged_ann = input.clone();
        forged_ann["annotations"] = json!({"Which?": {"notes": "hi"}});
        assert!(validate(&forged_ann).is_err());

        let mut oversize = json!({"questions": [choice_question()]});
        oversize["questions"][0]["options"][0]["description"] = Value::String("x".repeat(33 * 1024));
        assert!(validate(&oversize).is_err());

        let mut bidi = json!({"questions": [choice_question()]});
        bidi["questions"][0]["question"] = json!("Safe?\u{202E}evil");
        assert!(validate(&bidi).is_err());

        let mut ctrl = json!({"questions": [choice_question()]});
        ctrl["questions"][0]["header"] = json!("Bad\u{0007}");
        assert!(validate(&ctrl).is_err());

        let single_opt = json!({
            "questions": [{
                "question": "Only one?",
                "header": "One",
                "options": [{"label": "A", "description": "Only"}]
            }]
        });
        assert!(validate(&single_opt).unwrap_err().contains("not shown"));
    }

    #[test]
    fn validate_html_preview_checks_fragments_and_blocks_unsafe_tags() {
        let make = |p: &str| {
            json!({
                "questions": [{
                    "question": "Layout?",
                    "header": "Layout",
                    "options": [
                        {"label": "Card", "description": "Card layout", "preview": p},
                        {"label": "List", "description": "List layout"}
                    ]
                }]
            })
        };
        assert!(validate_with_preview(&make("<div>Hello</div>"), Some(PreviewFormat::Html)).is_ok());
        for bad in [
            "<html><body>hi</body></html>",
            "<!DOCTYPE html><div>x</div>",
            "<div><script>alert(1)</script></div>",
            "<div><style>body{}</style></div>",
            "plain text without tags",
        ] {
            let err = validate_with_preview(&make(bad), Some(PreviewFormat::Html)).unwrap_err();
            assert!(err.contains("Card") && err.contains("Layout?"));
        }
    }

    #[test]
    fn validate_text_and_number_questions_and_reply_boundaries() {
        let input = json!({
            "questions": [
                {"question": "Name?", "header": "Name", "kind": "text", "options": null},
                {
                    "question": "Threads?",
                    "header": "Count",
                    "kind": "number",
                    "min": 0.0,
                    "max": 1.0,
                    "step": 0.1,
                    "defaultValue": 0.3,
                    "unit": "sec"
                }
            ]
        });
        let qs = validate(&input).unwrap();

        let bad_num_opts = json!({
            "questions": [{"question": "N?", "header": "N", "kind": "number", "min": 1, "max": 2, "options": []}]
        });
        assert!(validate(&bad_num_opts).is_err());

        let bad_step_default = json!({
            "questions": [{"question": "N?", "header": "N", "kind": "number", "min": 0, "max": 10, "step": 2, "defaultValue": 3}]
        });
        assert!(validate(&bad_step_default).is_err());

        // No implied default for blank number value; out-of-range and off-step rejected.
        for bad_val in ["", "   ", "1.1", "-0.1", "0.25", "NaN", "inf"] {
            assert!(answer(qs, json!([{"value": "ok"}, {"value": bad_val}]), false).is_err());
        }

        let ok = answer(
            qs,
            json!([{"value": "Alice"}, {"value": "0.3", "images": ["YWJj"]}]),
            false,
        )
        .unwrap();
        assert_eq!(ok["outcome"], json!("submit"));
        assert_eq!(ok["answers"]["Name?"], json!("Alice"));
        assert_eq!(ok["answers"]["Threads?"], json!("0.3 sec"));
        assert_eq!(ok["images"], json!(["YWJj"]));
        assert!(ok["text"].as_str().unwrap().contains("[image #1]"));

        // Regression: large min must not loosen step tolerance or accept nonfinite ratios.
        let large_min = json!({
            "questions": [{
                "question": "Offset?",
                "header": "Offset",
                "kind": "number",
                "min": 1e9,
                "max": 1e9 + 10.0,
                "step": 1.0
            }]
        });
        let lqs = validate(&large_min).unwrap();
        assert!(answer(lqs, json!([{"value": "1000000000.5"}]), false).is_err());
        assert!(answer(lqs, json!([{"value": "1000000001"}]), false).is_ok());

        let huge_span = json!({
            "questions": [{
                "question": "Huge?",
                "header": "Huge",
                "kind": "number",
                "min": -1e308,
                "max": 1e308,
                "step": 1.0
            }]
        });
        let hqs = validate(&huge_span).unwrap();
        assert!(answer(hqs, json!([{"value": "1e308"}]), false).is_err());
    }

    #[test]
    fn answer_enforces_outcomes_unanswered_rows_derived_preview_and_images() {
        let mut input = json!({"questions": [choice_question()]});
        let qs = validate(&input).unwrap();

        // Retained regressions: null decline, empty/out-of-bounds/duplicate/extra selections, blank Other.
        for invalid in [
            json!(null),
            json!([]),
            json!([{"selected": [2]}]),
            json!([{"selected": [0, 1]}]),
            json!([{"selected": [0, 0]}]),
            json!([{"selected": [0], "other": "extra"}]),
            json!([{"selected": [], "other": "   "}]),
            json!([{"selected": [0], "preview": "forged"}]),
            json!([{"selected": [], "notes": "just a note"}]),
        ] {
            assert!(answer(qs, invalid, true).is_err());
        }

        // Q4: Preview single-select requires choosing an actual option, not Other or image-only Other.
        assert!(answer(qs, json!([{"selected": [], "other": "custom"}]), false).is_err());
        assert!(answer(qs, json!([{"selected": [], "images": ["aW1nMQ=="]}]), false).is_err());

        // Finish only allowed while planning.
        assert!(answer(qs, json!({"outcome": "finish", "rows": [null]}), false).is_err());
        let fin = answer(qs, json!({"outcome": "finish", "rows": [null]}), true).unwrap();
        assert_eq!(fin["outcome"], json!("finish"));
        assert!(fin["text"].as_str().unwrap().contains("(unanswered)"));

        // Derived preview + notes.
        let sub = answer(qs, json!([{"selected": [0], "notes": "please"}]), false).unwrap();
        assert_eq!(sub["annotations"]["Which?"]["preview"], json!("example"));
        assert_eq!(sub["annotations"]["Which?"]["notes"], json!("please"));
        assert!(sub["text"]
            .as_str()
            .unwrap()
            .contains("selected preview:\nexample user notes: please"));

        // Q6: Image-only Other on non-preview choice question + chat outcome; blank Other rejected.
        let plain_input = json!({"questions": [plain_choice_question()]});
        let plain_qs = validate(&plain_input).unwrap();
        assert!(answer(plain_qs, json!([{"selected": [], "other": "  "}]), false).is_err());
        let img_only = answer(
            plain_qs,
            json!({"outcome": "chat", "rows": [{"selected": [], "images": ["aW1nMQ=="]}]}),
            false,
        )
        .unwrap();
        assert_eq!(img_only["outcome"], json!("chat"));
        assert_eq!(img_only["answers"]["Color?"], json!("[Other: attached image]"));
        assert_eq!(img_only["images"], json!(["aW1nMQ=="]));
        assert!(img_only["text"].as_str().unwrap().contains("[image #1]"));

        // Multi-select + Other + more outcome.
        input["questions"][0]["multiSelect"] = json!(true);
        let qs_multi = validate(&input).unwrap();
        let more = answer(
            qs_multi,
            json!({"outcome": "more", "rows": [{"selected": [1], "other": "C"}]}),
            false,
        )
        .unwrap();
        assert_eq!(more["outcome"], json!("more"));
        assert_eq!(more["answers"]["Which?"], json!("B, C"));
        assert!(more["annotations"].as_object().unwrap().is_empty());
    }
}
