//! Plugin option schema validation, effective value resolution and template expansion.
//! Source: https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src
//! Ported from `utils/plugins/{schemas.ts,pluginOptionsStorage.ts,lspPluginIntegration.ts,mcpbHandler.ts}`
//! and `services/mcp/envExpansion.ts`.

use serde_json::{json, Map, Number, Value};
use std::ops::Range;

type Result<T> = std::result::Result<T, String>;

const MAX_OPTION_LABEL_CHARS: usize = 64;
const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_MISSING_NAMES: usize = 128;
/// Reported instead of a missing name that contains any part of an option value.
const OPTION_VALUE_NAME: &str = "[name inside a plugin option value]";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    String,
    Number,
    Boolean,
    Directory,
    File,
}

impl Kind {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "string" => Some(Self::String),
            "number" => Some(Self::Number),
            "boolean" => Some(Self::Boolean),
            "directory" => Some(Self::Directory),
            "file" => Some(Self::File),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Directory => "directory",
            Self::File => "file",
        }
    }
}

struct FieldSpec {
    key: String,
    kind: Kind,
    title: String,
    description: String,
    required: bool,
    multiple: bool,
    sensitive: bool,
    min: Option<f64>,
    max: Option<f64>,
    options: Vec<String>,
    default: Option<Value>,
}

impl FieldSpec {
    fn label(&self) -> &str {
        if self.title.is_empty() {
            &self.key
        } else {
            &self.title
        }
    }

    /// Declared numeric limits as help text, empty when there are none.
    fn range_help(&self) -> String {
        if self.kind != Kind::Number {
            return String::new();
        }
        match (self.min, self.max) {
            (Some(lo), Some(hi)) => format!("Allowed range: {lo} to {hi}."),
            (Some(lo), None) => format!("Minimum: {lo}."),
            (None, Some(hi)) => format!("Maximum: {hi}."),
            (None, None) => String::new(),
        }
    }
}

fn is_valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn as_object_opt<'a>(value: &'a Value, label: &str) -> Result<Option<&'a Map<String, Value>>> {
    match value {
        Value::Null => Ok(None),
        Value::Object(map) => Ok(Some(map)),
        _ => Err(format!("{label} must be an object or null")),
    }
}

fn opt_bool(obj: &Map<String, Value>, field: &str, key: &str) -> Result<bool> {
    match obj.get(field) {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("Option '{key}' field '{field}' must be a boolean")),
    }
}

fn opt_finite_number(obj: &Map<String, Value>, field: &str, key: &str) -> Result<Option<f64>> {
    match obj.get(field) {
        None => Ok(None),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(v) if v.is_finite() => Ok(Some(v)),
            _ => Err(format!("Option '{key}' field '{field}' must be a finite number")),
        },
        Some(_) => Err(format!("Option '{key}' field '{field}' must be a number")),
    }
}

fn parse_options(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>> {
    let Some(raw) = obj.get("options") else {
        return Ok(Vec::new());
    };
    let arr = raw
        .as_array()
        .ok_or_else(|| format!("Option '{key}' field 'options' must be an array"))?;
    if arr.is_empty() {
        return Err(format!(
            "Option '{key}': at least one option is required when \"options\" is set"
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("Option '{key}' entries in 'options' must be strings"))?;
        let len = s.chars().count();
        if len == 0 || len > MAX_OPTION_LABEL_CHARS {
            return Err(format!(
                "Option '{key}' entries in 'options' must be 1-{MAX_OPTION_LABEL_CHARS} characters"
            ));
        }
        out.push(s.to_owned());
    }
    Ok(out)
}

fn parse_field(key: &str, raw: &Value) -> Result<FieldSpec> {
    if !is_valid_key(key) {
        return Err(format!(
            "Option key '{key}' must be a valid identifier (letters, digits, underscore; no leading digit)"
        ));
    }
    let obj = raw
        .as_object()
        .ok_or_else(|| format!("Option '{key}' schema must be an object"))?;
    for k in obj.keys() {
        if !matches!(
            k.as_str(),
            "type"
                | "title"
                | "description"
                | "required"
                | "default"
                | "multiple"
                | "sensitive"
                | "min"
                | "max"
                | "options"
        ) {
            return Err(format!("Option '{key}' has unknown schema field '{k}'"));
        }
    }
    let kind_str = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Option '{key}' is missing a valid 'type'"))?;
    let kind = Kind::parse(kind_str).ok_or_else(|| format!("Option '{key}' has unsupported type '{kind_str}'"))?;
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Option '{key}' must have a string 'title'"))?
        .to_owned();
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Option '{key}' must have a string 'description'"))?
        .to_owned();
    let required = opt_bool(obj, "required", key)?;
    let multiple = opt_bool(obj, "multiple", key)?;
    let sensitive = opt_bool(obj, "sensitive", key)?;
    let min = opt_finite_number(obj, "min", key)?;
    let max = opt_finite_number(obj, "max", key)?;
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err(format!("Option '{key}' has min greater than max"));
        }
    }
    let options = parse_options(obj, key)?;
    let default = obj.get("default").cloned();

    let spec = FieldSpec {
        key: key.to_owned(),
        kind,
        title,
        description,
        required,
        multiple,
        sensitive,
        min,
        max,
        options,
        default,
    };

    if !spec.options.is_empty() {
        if spec.kind != Kind::String || spec.multiple || spec.sensitive {
            return Err(format!(
                "Option '{key}': \"options\" only applies to a string field that is not \"multiple\" or \"sensitive\""
            ));
        }
        match &spec.default {
            None if !spec.required => {
                return Err(format!(
                    "Option '{key}': a field with \"options\" needs a \"default\" from the list, or \"required\": true"
                ));
            }
            None => {}
            Some(Value::String(s)) if spec.options.iter().any(|o| o == s) => {}
            Some(_) => {
                return Err(format!(
                    "Option '{key}': \"default\" must be one of the values listed in \"options\""
                ));
            }
        }
    }

    if let Some(def) = &spec.default {
        validate_typed_value(&spec, def)?;
    }

    Ok(spec)
}

fn parse_schema(schema: &Value) -> Result<Vec<FieldSpec>> {
    let Some(map) = as_object_opt(schema, "userConfig")? else {
        return Ok(Vec::new());
    };
    let mut specs = Vec::with_capacity(map.len());
    for (key, raw) in map {
        specs.push(parse_field(key, raw)?);
    }
    Ok(specs)
}

fn lookup_stored<'a>(map: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    map.and_then(|m| m.get(key)).filter(|v| !v.is_null())
}

fn is_empty_value(value: &Value) -> bool {
    matches!(value, Value::Null) || matches!(value, Value::String(s) if s.is_empty())
}

fn validate_typed_value(spec: &FieldSpec, value: &Value) -> Result<()> {
    let label = spec.label();
    match spec.kind {
        Kind::String => match value {
            Value::Array(arr) => {
                if !spec.multiple {
                    return Err(format!("{label} must be a string, not an array"));
                }
                if !arr.iter().all(Value::is_string) {
                    return Err(format!("{label} must be an array of strings"));
                }
            }
            Value::String(s) => {
                if !spec.options.is_empty() && !spec.options.iter().any(|o| o == s) {
                    return Err(format!("{label} must be one of the allowed options"));
                }
            }
            _ => return Err(format!("{label} must be a string")),
        },
        Kind::Number => {
            let Some(n) = value.as_f64().filter(|v| v.is_finite()) else {
                return Err(format!("{label} must be a number"));
            };
            if let Some(lo) = spec.min {
                if n < lo {
                    return Err(format!("{label} must be at least {lo}"));
                }
            }
            if let Some(hi) = spec.max {
                if n > hi {
                    return Err(format!("{label} must be at most {hi}"));
                }
            }
        }
        Kind::Boolean => {
            if !value.is_boolean() {
                return Err(format!("{label} must be a boolean"));
            }
        }
        Kind::File | Kind::Directory => {
            if !value.is_string() {
                return Err(format!("{label} must be a path string"));
            }
        }
    }
    Ok(())
}

fn parse_answer_text(spec: &FieldSpec, text: &str) -> Result<Value> {
    let label = spec.label();
    match spec.kind {
        Kind::String if spec.multiple => {
            let parsed: Value =
                serde_json::from_str(text).map_err(|_| format!("{label} must be a JSON array of strings"))?;
            let Some(arr) = parsed.as_array() else {
                return Err(format!("{label} must be a JSON array of strings"));
            };
            if !arr.iter().all(Value::is_string) {
                return Err(format!("{label} must be a JSON array of strings"));
            }
            Ok(parsed)
        }
        Kind::String | Kind::File | Kind::Directory => Ok(Value::String(text.to_owned())),
        Kind::Number => {
            let trimmed = text.trim();
            if let Ok(i) = trimmed.parse::<i64>() {
                return Ok(Value::Number(Number::from(i)));
            }
            let f = trimmed
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("{label} must be a number"))?;
            let num = Number::from_f64(f).ok_or_else(|| format!("{label} must be a number"))?;
            Ok(Value::Number(num))
        }
        Kind::Boolean => match text.trim().to_ascii_lowercase().as_str() {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(format!("{label} must be true or false")),
        },
    }
}

fn format_ui_value(spec: &FieldSpec, value: Option<&Value>) -> String {
    if spec.sensitive {
        return String::new();
    }
    let Some(v) = value else {
        return String::new();
    };
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Array(_) => serde_json::to_string(v).unwrap_or_default(),
        Value::Object(_) => String::new(),
    }
}

pub(crate) fn fields(schema: &Value, settings: &Value, protected: &Value) -> Result<Vec<Value>> {
    let specs = parse_schema(schema)?;
    let settings_map = as_object_opt(settings, "settings")?;
    let protected_map = as_object_opt(protected, "protected")?;
    let mut out = Vec::with_capacity(specs.len());

    for spec in &specs {
        let current = lookup_stored(protected_map, &spec.key)
            .or_else(|| lookup_stored(settings_map, &spec.key))
            .or(spec.default.as_ref());
        let has_value = current.is_some_and(|v| !is_empty_value(v));
        let value_text = format_ui_value(spec, current.filter(|v| !is_empty_value(v)));

        out.push(json!({
            "key": spec.key,
            "type": spec.kind.as_str(),
            "title": spec.title,
            "description": spec.description,
            "required": spec.required,
            "multiple": spec.multiple,
            "sensitive": spec.sensitive,
            "options": spec.options,
            "range": spec.range_help(),
            "value": value_text,
            "hasValue": has_value,
        }));
    }

    Ok(out)
}

pub(crate) fn values(schema: &Value, settings: &Value, protected: &Value, answers: Option<&Value>) -> Result<Value> {
    let specs = parse_schema(schema)?;
    let settings_map = as_object_opt(settings, "settings")?;
    let protected_map = as_object_opt(protected, "protected")?;
    let answers_map = match answers {
        None => None,
        Some(v) => as_object_opt(v, "answers")?,
    };
    let mut out = Map::with_capacity(specs.len());

    for spec in &specs {
        let current = || {
            lookup_stored(protected_map, &spec.key)
                .or_else(|| lookup_stored(settings_map, &spec.key))
                .or(spec.default.as_ref())
                .cloned()
        };

        let resolved: Option<Value> = match answers_map.and_then(|m| m.get(&spec.key)) {
            None => current(),
            Some(Value::Null) => spec.default.clone(),
            Some(Value::String(s)) => {
                if spec.sensitive && s.is_empty() {
                    current()
                } else if s.is_empty() {
                    None
                } else {
                    Some(parse_answer_text(spec, s)?)
                }
            }
            Some(_) => {
                return Err(format!("{} answer must be text or null", spec.label()));
            }
        };

        match resolved {
            None => {
                if spec.required {
                    return Err(format!("{} is required but not provided", spec.label()));
                }
            }
            Some(ref v) if is_empty_value(v) => {
                if spec.required {
                    return Err(format!("{} is required but not provided", spec.label()));
                }
            }
            Some(v) => {
                validate_typed_value(spec, &v)?;
                out.insert(spec.key.clone(), v);
            }
        }
    }

    Ok(Value::Object(out))
}

fn push_bounded(out: &mut String, piece: &str) -> Result<()> {
    if out.len().saturating_add(piece.len()) > MAX_OUTPUT_BYTES {
        return Err("Expanded value exceeds maximum length".into());
    }
    out.push_str(piece);
    Ok(())
}

fn normalize_plugin_path(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

fn substitute_plugin_vars(text: &str, root: &str, data: &str) -> Result<String> {
    let norm_root = normalize_plugin_path(root);
    let norm_data = if data.is_empty() {
        None
    } else {
        Some(normalize_plugin_path(data))
    };

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        push_bounded(&mut out, &rest[..start])?;
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            push_bounded(&mut out, &rest[start..])?;
            return Ok(out);
        };
        let token = &after[..end];
        if token == "CLAUDE_PLUGIN_ROOT" {
            push_bounded(&mut out, &norm_root)?;
        } else if token == "CLAUDE_PLUGIN_DATA" {
            if let Some(d) = &norm_data {
                push_bounded(&mut out, d)?;
            } else {
                push_bounded(&mut out, &rest[start..start + 2 + end + 1])?;
            }
        } else {
            // Another placeholder: keep scanning inside it, as its fallback may name a plugin directory.
            push_bounded(&mut out, "${")?;
            rest = after;
            continue;
        }
        rest = &after[end + 1..];
    }
    push_bounded(&mut out, rest)?;
    Ok(out)
}

fn value_to_substitution_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Array(arr) => arr
            .iter()
            .map(value_to_substitution_string)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => value.to_string(),
    }
}

/// Also returns the byte ranges of the output that came from option values.
fn substitute_user_config(text: &str, values: &Map<String, Value>) -> Result<(String, Vec<Range<usize>>)> {
    let mut out = String::with_capacity(text.len());
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${user_config.") {
        push_bounded(&mut out, &rest[..start])?;
        let after = &rest[start + "${user_config.".len()..];
        let Some(end) = after.find('}') else {
            push_bounded(&mut out, &rest[start..])?;
            return Ok((out, spans));
        };
        let key = &after[..end];
        if key.is_empty() {
            push_bounded(&mut out, &rest[start..start + "${user_config.".len() + end + 1])?;
        } else {
            let val = values
                .get(key)
                .filter(|v| !v.is_null())
                .ok_or_else(|| format!("Missing required user configuration value: {key}"))?;
            let from = out.len();
            push_bounded(&mut out, &value_to_substitution_string(val))?;
            if out.len() > from {
                spans.push(from..out.len());
            }
        }
        rest = &after[end + 1..];
    }
    push_bounded(&mut out, rest)?;
    Ok((out, spans))
}

/// Placeholders inside option values still expand, as at the pin, but a name that includes any part of
/// an option value (`option_spans`) is never reported: the value may be sensitive.
fn expand_env_vars(
    text: &str,
    option_spans: &[Range<usize>],
    env: impl Fn(&str) -> Option<String>,
    missing: &mut Vec<String>,
) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        push_bounded(&mut out, &rest[..start])?;
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            push_bounded(&mut out, &rest[start..])?;
            return Ok(out);
        };
        let content = &after[..end];
        if content.is_empty() {
            push_bounded(&mut out, "${}")?;
        } else {
            let (var_name, default_val) = match content.find(":-") {
                None => (content, None),
                Some(idx) => (&content[..idx], Some(&content[idx + 2..])),
            };
            match env(var_name) {
                Some(val) if !val.is_empty() || default_val.is_none() => {
                    push_bounded(&mut out, &val)?;
                }
                _ => {
                    if let Some(def) = default_val {
                        push_bounded(&mut out, def)?;
                    } else {
                        let from = text.len() - rest.len() + start;
                        let to = from + 2 + var_name.len();
                        let name = if option_spans.iter().any(|s| s.start < to && from < s.end) {
                            OPTION_VALUE_NAME
                        } else {
                            var_name
                        };
                        if !missing.iter().any(|m| m == name) && missing.len() < MAX_MISSING_NAMES {
                            missing.push(name.to_owned());
                        }
                        push_bounded(&mut out, &rest[start..start + 2 + end + 1])?;
                    }
                }
            }
        }
        rest = &after[end + 1..];
    }
    push_bounded(&mut out, rest)?;
    Ok(out)
}

pub(crate) fn expand(
    text: &str,
    root: &str,
    data: &str,
    values: &Value,
    env: impl Fn(&str) -> Option<String>,
    missing: &mut Vec<String>,
) -> Result<String> {
    if text.len() > MAX_INPUT_BYTES {
        return Err("Template exceeds maximum length".into());
    }
    let values_map = as_object_opt(values, "values")?;
    let step1 = substitute_plugin_vars(text, root, data)?;
    let (step2, option_spans) = match values_map {
        Some(map) => substitute_user_config(&step1, map)?,
        None => (step1, Vec::new()),
    };
    expand_env_vars(&step2, &option_spans, env, missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_schema() -> Value {
        json!({
            "mode": {
                "type": "string",
                "title": "Mode",
                "description": "Execution mode",
                "options": ["fast", "strict"],
                "default": "fast"
            },
            "token": {
                "type": "string",
                "title": "API Token",
                "description": "Synthetic secret",
                "sensitive": true,
                "required": true
            },
            "tags": {
                "type": "string",
                "title": "Tags",
                "description": "Extra tags",
                "multiple": true,
                "default": ["alpha", "beta"]
            },
            "port": {
                "type": "number",
                "title": "Port",
                "description": "Listen port",
                "min": 1024,
                "max": 65535,
                "default": 8080
            },
            "enabled": {
                "type": "boolean",
                "title": "Enabled",
                "description": "Enable feature",
                "default": false
            },
            "config_file": {
                "type": "file",
                "title": "Config File",
                "description": "Path to config"
            },
            "work_dir": {
                "type": "directory",
                "title": "Work Dir",
                "description": "Working directory"
            }
        })
    }

    #[test]
    fn fields_masks_sensitive_and_formats_multiple() {
        let schema = sample_schema();
        let settings = json!({ "mode": "strict", "port": 9000 });
        let protected = json!({ "token": "synthetic-secret-value" });
        let ui = fields(&schema, &settings, &protected).unwrap();

        assert_eq!(ui.len(), 7);
        assert_eq!(ui[0]["key"], "mode");
        assert_eq!(ui[0]["value"], "strict");
        assert_eq!(ui[0]["hasValue"], true);
        assert_eq!(ui[0]["options"], json!(["fast", "strict"]));

        assert_eq!(ui[1]["key"], "token");
        assert_eq!(ui[1]["sensitive"], true);
        assert_eq!(ui[1]["value"], "");
        assert_eq!(ui[1]["hasValue"], true);

        assert_eq!(ui[2]["key"], "tags");
        assert_eq!(ui[2]["multiple"], true);
        assert_eq!(ui[2]["value"], "[\"alpha\",\"beta\"]");
        assert_eq!(ui[2]["hasValue"], true);
    }

    #[test]
    fn fields_carry_ranges_and_leave_a_required_choice_unset() {
        let schema = json!({
            "mode": {"type": "string", "title": "Mode", "description": "", "options": ["fast", "strict"], "required": true},
            "low": {"type": "number", "title": "Low", "description": "", "min": 0.5},
            "port": {"type": "number", "title": "Port", "description": "", "min": 1024, "max": 65535},
            "top": {"type": "number", "title": "Top", "description": "", "max": 9}
        });
        let ui = fields(&schema, &Value::Null, &Value::Null).unwrap();
        let field = |key: &str| ui.iter().find(|f| f["key"] == key).unwrap();
        assert_eq!(field("mode")["value"], "");
        assert_eq!(field("mode")["hasValue"], false);
        assert_eq!(field("mode")["range"], "");
        assert_eq!(field("low")["range"], "Minimum: 0.5.");
        assert_eq!(field("port")["range"], "Allowed range: 1024 to 65535.");
        assert_eq!(field("top")["range"], "Maximum: 9.");

        let answer = |mode: &str| values(&schema, &Value::Null, &Value::Null, Some(&json!({ "mode": mode })));
        assert!(answer("").unwrap_err().contains("Mode is required"));
        assert_eq!(answer("strict").unwrap()["mode"], "strict");
        let saved = fields(&schema, &json!({ "mode": "strict" }), &Value::Null).unwrap();
        assert!(saved.iter().any(|f| f["key"] == "mode" && f["value"] == "strict"));
    }

    #[test]
    fn values_precedence_reset_and_sensitive_retention() {
        let schema = sample_schema();
        let settings = json!({ "mode": "strict", "port": 9000, "token": "old-plaintext" });
        let protected = json!({ "token": "synthetic-protected" });
        let answers = json!({
            "token": "",
            "mode": null,
            "port": "4000",
            "enabled": "true",
            "tags": "[\"one\",\"two\"]",
            "config_file": "cfg.toml",
            "work_dir": "work"
        });

        let resolved = values(&schema, &settings, &protected, Some(&answers)).unwrap();
        assert_eq!(resolved["token"], "synthetic-protected");
        assert_eq!(resolved["mode"], "fast");
        assert_eq!(resolved["port"], 4000);
        assert_eq!(resolved["enabled"], true);
        assert_eq!(resolved["tags"], json!(["one", "two"]));
        assert_eq!(resolved["config_file"], "cfg.toml");
        assert_eq!(resolved["work_dir"], "work");
    }

    #[test]
    fn schema_and_value_validation_reject_invalid_inputs() {
        let bad_options = json!({
            "bad": {
                "type": "string",
                "title": "Bad",
                "description": "Invalid options",
                "options": ["a"]
            }
        });
        assert!(fields(&bad_options, &Value::Null, &Value::Null).is_err());

        let schema = sample_schema();
        let protected = json!({ "token": "synthetic-secret-123" });
        let bad_port = json!({ "port": "99" });
        assert!(values(&schema, &Value::Null, &protected, Some(&bad_port)).is_err());

        let bad_mode = json!({ "mode": "invalid" });
        assert!(values(&schema, &Value::Null, &protected, Some(&bad_mode)).is_err());

        let err = values(&schema, &Value::Null, &Value::Null, None).unwrap_err();
        assert!(err.contains("API Token"));
        assert!(!err.contains("synthetic-secret"));
    }

    #[test]
    fn expand_runs_plugin_user_config_then_env_with_dedup_missing() {
        let vals = json!({ "mode": "strict", "token": "synthetic-tok" });
        let mut missing = Vec::new();
        let out = expand(
            "${CLAUDE_PLUGIN_ROOT}/bin --data=${CLAUDE_PLUGIN_DATA} --mode=${user_config.mode} --a=${EMPTY:-a:-b} --b=${MISSING_A} --c=${MISSING_A} --d=${MISSING_B}",
            r"C:\plugins\demo",
            r"C:\data\demo",
            &vals,
            |name| match name {
                "EMPTY" => Some(String::new()),
                _ => None,
            },
            &mut missing,
        )
        .unwrap();

        let expected_root = if cfg!(windows) {
            "C:/plugins/demo"
        } else {
            r"C:\plugins\demo"
        };
        let expected_data = if cfg!(windows) { "C:/data/demo" } else { r"C:\data\demo" };
        assert_eq!(
            out,
            format!(
                "{expected_root}/bin --data={expected_data} --mode=strict --a=a:-b --b=${{MISSING_A}} --c=${{MISSING_A}} --d=${{MISSING_B}}"
            )
        );
        assert_eq!(missing, vec!["MISSING_A", "MISSING_B"]);
    }

    #[test]
    fn expand_never_reports_option_contents_as_missing_names() {
        let run = |template: &str, token: &str| {
            let mut missing = Vec::new();
            let env = |name: &str| (name == "HOME_DIR").then(|| "home".to_owned());
            let out = expand(
                template,
                "/root",
                "/data",
                &json!({ "token": token }),
                env,
                &mut missing,
            )
            .unwrap();
            (out, missing)
        };
        let hidden = vec![OPTION_VALUE_NAME.to_owned()];

        // A whole placeholder in the value, then names formed across either edge of the value.
        let (out, missing) = run("${user_config.token}", "a${synthetic-secret}b");
        assert_eq!((out.as_str(), &missing), ("a${synthetic-secret}b", &hidden));
        assert_eq!(run("${user_config.token}-tail}", "a${synthetic-secret").1, hidden);
        assert_eq!(run("${PRE_${user_config.token}}", "synthetic-secret").1, hidden);

        // Template names are still reported, and placeholders in a value still expand.
        let (out, missing) = run("${user_config.token}/${ABSENT}", "${HOME_DIR}");
        assert_eq!(out, "home/${ABSENT}");
        assert_eq!(missing, vec!["ABSENT"]);
        let (out, missing) = run("${ABSENT:-${user_config.token}}", "synthetic-secret");
        assert_eq!(out, "synthetic-secret");
        assert!(missing.is_empty());
    }

    #[test]
    fn expand_resolves_plugin_directories_inside_a_fallback() {
        let mut missing = Vec::new();
        let text = "${ABSENT:-${CLAUDE_PLUGIN_ROOT}/bin}";
        let out = expand(text, "/root", "/data", &Value::Null, |_| None, &mut missing).unwrap();
        assert_eq!(out, "/root/bin");
        assert!(missing.is_empty());
    }

    #[test]
    fn expand_errors_on_missing_user_config_and_bounds() {
        let vals = json!({ "known": "synthetic-secret" });
        let mut missing = Vec::new();
        let err = expand(
            "${user_config.unknown}",
            "/root",
            "/data",
            &vals,
            |_| None,
            &mut missing,
        )
        .unwrap_err();
        assert!(err.contains("unknown"));
        assert!(!err.contains("synthetic-secret"));

        let huge = "a".repeat(MAX_INPUT_BYTES + 1);
        assert!(expand(&huge, "/root", "/data", &vals, |_| None, &mut missing).is_err());
    }
}
