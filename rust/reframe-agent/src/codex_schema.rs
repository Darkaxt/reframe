// Ported from OpenClaude's codexShim.ts and schemaSanitizer.ts:
// https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78
use serde_json::{json, Map, Value};

type Schema = Map<String, Value>;
const COMBINATORS: [&str; 3] = ["anyOf", "oneOf", "allOf"];

pub fn tools(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .filter_map(|tool| {
            let name = tool.get("name")?;
            if !truthy(name) {
                return None;
            }
            let description = tool.get("description").filter(|v| !v.is_null());
            let parameters = tool
                .get("input_schema")
                .filter(|v| !v.is_null())
                .map(strip_keywords)
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            Some(json!({
                "type": "function",
                "name": name,
                "description": description.cloned().unwrap_or_else(|| json!("")),
                "parameters": strict(parameters),
                "strict": true,
            }))
        })
        .collect()
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => true,
    }
}

fn strip_keywords(value: &Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.iter().map(strip_keywords).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter_map(|(key, value)| {
                    let stripped = match key.as_str() {
                        "properties" if value.is_object() => {
                            // Property names are not schema keywords.
                            Value::Object(
                                value
                                    .as_object()
                                    .unwrap()
                                    .iter()
                                    .map(|(name, schema)| (name.clone(), strip_keywords(schema)))
                                    .collect(),
                            )
                        }
                        "$comment"
                        | "$schema"
                        | "default"
                        | "else"
                        | "examples"
                        | "format"
                        | "if"
                        | "maxLength"
                        | "maximum"
                        | "minLength"
                        | "minimum"
                        | "multipleOf"
                        | "pattern"
                        | "patternProperties"
                        | "propertyNames"
                        | "then"
                        | "unevaluatedProperties" => return None,
                        _ => strip_keywords(value),
                    };
                    Some((key.clone(), stripped))
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn valid_type(kind: &str) -> bool {
    matches!(
        kind,
        "string" | "number" | "integer" | "boolean" | "object" | "array" | "null"
    )
}

fn is_integer(value: &Value) -> bool {
    value.as_f64().is_some_and(|n| n.fract() == 0.0)
}

fn matches_type(kind: &str, value: &Value) -> bool {
    match kind {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => is_integer(value),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn json_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            // JS Object.is equates integral floats and integers, but distinguishes -0.
            a.as_f64().map(f64::to_bits) == b.as_f64().map(f64::to_bits)
        }
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| json_equal(a, b)),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| json_equal(a, b)))
        }
        _ => a == b,
    }
}

fn allows(schema: &Schema, value: &Value, ignore: &str) -> bool {
    for key in COMBINATORS {
        if let Some(branches) = schema.get(key).and_then(Value::as_array) {
            let mut matching = branches
                .iter()
                .map(|branch| allows(&sanitize(branch.clone()), value, ""));
            return match key {
                "anyOf" => matching.any(|ok| ok),
                "oneOf" => matching.filter(|ok| *ok).take(2).count() == 1,
                _ => matching.all(|ok| ok),
            };
        }
    }
    if ignore != "const" && schema.get("const").is_some_and(|c| !json_equal(c, value)) {
        return false;
    }
    if ignore != "enum"
        && schema
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.iter().any(|item| json_equal(item, value)))
    {
        return false;
    }
    match schema.get("type") {
        Some(Value::String(kind)) => matches_type(kind, value),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .any(|kind| matches_type(kind, value)),
        _ => true,
    }
}

fn map_node(fields: &mut Schema, key: &str, tuple: bool, map: fn(Value) -> Value) {
    if let Some(value) = fields.get_mut(key) {
        if let Value::Array(items) = value {
            *items = std::mem::take(items).into_iter().map(map).collect();
        } else if tuple {
            *value = map(value.take());
        }
    }
}

// The caller strips keywords across the entire tree before either normalization pass.
fn sanitize(value: Value) -> Schema {
    let Value::Object(mut fields) = value else {
        return Schema::new();
    };
    match fields.get_mut("type") {
        Some(Value::String(kind)) if !valid_type(kind) => {
            fields.remove("type");
        }
        Some(Value::Array(kinds)) => {
            let mut filtered = Vec::new();
            for kind in std::mem::take(kinds) {
                if kind.as_str().is_some_and(valid_type) && !filtered.contains(&kind) {
                    filtered.push(kind);
                }
            }
            match filtered.len() {
                0 => {
                    fields.remove("type");
                }
                1 => {
                    fields.insert("type".into(), filtered.pop().unwrap());
                }
                _ => *kinds = filtered,
            }
        }
        _ => {}
    }
    if let Some(Value::Object(props)) = fields.get_mut("properties") {
        for schema in props.values_mut() {
            *schema = Value::Object(sanitize(schema.take()));
        }
        if let Some(Value::Array(required)) = fields.get("required") {
            let props = fields["properties"].as_object().unwrap();
            let filtered = required
                .iter()
                .filter(|v| v.as_str().is_some_and(|s| props.contains_key(s)))
                .cloned()
                .collect();
            fields.insert("required".into(), Value::Array(filtered));
        }
    }
    map_node(&mut fields, "items", true, |node| Value::Object(sanitize(node)));
    for key in COMBINATORS {
        map_node(&mut fields, key, false, |node| Value::Object(sanitize(node)));
    }
    if let Some(Value::Array(items)) = fields.get("enum") {
        let filtered: Vec<_> = items
            .iter()
            .filter(|item| allows(&fields, item, "enum"))
            .cloned()
            .collect();
        if filtered.is_empty() {
            fields.remove("enum");
        } else {
            fields.insert("enum".into(), Value::Array(filtered));
        }
    }
    if fields
        .get("const")
        .is_some_and(|value| !allows(&fields, value, "const"))
    {
        fields.remove("const");
    }
    fields
}

fn ensure_type(schema: &mut Schema) {
    if schema
        .get("type")
        .is_some_and(|v| v.is_string() || v.as_array().is_some_and(|a| !a.is_empty()))
        || schema.get("$ref").is_some_and(Value::is_string)
    {
        return;
    }
    let kind = if schema.get("properties").is_some_and(|v| v.is_object() || v.is_array()) {
        "object"
    } else if schema.contains_key("items") {
        "array"
    } else if COMBINATORS
        .iter()
        .any(|key| schema.get(*key).is_some_and(Value::is_array))
    {
        return;
    } else {
        let infer = |sample: &Value, integers: bool| match sample {
            Value::String(_) => Some("string"),
            Value::Bool(_) => Some("boolean"),
            Value::Number(_) if integers => Some("integer"),
            Value::Number(_) => Some("number"),
            _ => None,
        };
        schema
            .get("enum")
            .and_then(Value::as_array)
            .and_then(|values| infer(values.first()?, values.iter().all(is_integer)))
            .or_else(|| schema.get("const").and_then(|v| infer(v, is_integer(v))))
            .unwrap_or("string")
    };
    schema.insert("type".into(), json!(kind));
}

fn strict(value: Value) -> Value {
    let mut schema = sanitize(value);
    ensure_type(&mut schema);
    if schema.get("type").and_then(Value::as_str) == Some("object") {
        let properties: Schema = match schema.remove("properties") {
            Some(Value::Object(properties)) => properties
                .into_iter()
                .filter_map(|(name, child)| {
                    let child = strict(child);
                    // Closed empty objects (e.g. dynamic records) are omitted from both lists.
                    let empty = child["type"] == "object"
                        && child["additionalProperties"] == false
                        && child["properties"].as_object().is_some_and(Map::is_empty);
                    (!empty).then_some((name, child))
                })
                .collect(),
            _ => Schema::new(),
        };
        schema.insert("additionalProperties".into(), json!(false));
        schema.insert("required".into(), json!(properties.keys().collect::<Vec<_>>()));
        schema.insert("properties".into(), Value::Object(properties));
    }
    map_node(&mut schema, "items", true, strict);
    for key in COMBINATORS {
        map_node(&mut schema, key, false, strict);
    }
    for key in ["$defs", "definitions"] {
        if let Some(Value::Object(definitions)) = schema.get_mut(key) {
            for definition in definitions.values_mut() {
                *definition = strict(definition.take());
            }
        }
    }
    Value::Object(schema)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_named_tools_and_defaults_missing_parameters() {
        assert_eq!(
            tools(&[
                json!({}),
                json!({"name":""}),
                json!({"name":"ToolSearch", "input_schema":null})
            ]),
            vec![json!({
                "type":"function", "name":"ToolSearch", "description":"", "strict":true,
                "parameters":{"type":"object", "properties":{}, "required":[], "additionalProperties":false}
            })]
        );
    }

    #[test]
    fn requires_remaining_properties_in_order_and_strips_validator_keywords() {
        let converted = tools(&[json!({"name":"Grep", "description":"Search", "input_schema":{
            "type":"object", "required":["gone", "pattern"], "additionalProperties":true,
            "properties":{
                "pattern":{"type":"string", "pattern":"abc", "minLength":1},
                "path":{"type":"string", "format":"uri"},
                "answers":{"type":"object", "additionalProperties":{"type":"string"}}
            }
        }})]);
        assert_eq!(
            converted[0],
            json!({
                "type":"function", "name":"Grep", "description":"Search", "strict":true,
                "parameters":{"type":"object", "required":["pattern", "path"], "additionalProperties":false,
                    "properties":{"pattern":{"type":"string"}, "path":{"type":"string"}}}
            })
        );
    }

    #[test]
    fn normalizes_types_enum_and_const_before_inferring_missing_types() {
        assert_eq!(
            strict(strip_keywords(&json!({"properties":{
                "value":{"description":"Any JSON"},
                "level":{"type":["bad", "integer", "integer", false], "enum":[false, 0, 1.0, 1.5], "default":false},
                "ratio":{"enum":[1, 1.5]},
                "flag":{"const":true},
                "bad":{"type":"string", "const":1},
                "union":{"type":["string", "null", "bad"], "enum":[false, "yes", null]},
                "combo":{"oneOf":[{"type":"integer"}, {"type":"number"}], "enum":[1, 1.5]}
            }}))),
            json!({"type":"object", "additionalProperties":false,
                "required":["value", "level", "ratio", "flag", "bad", "union", "combo"],
                "properties":{
                    "value":{"type":"string", "description":"Any JSON"},
                    "level":{"type":"integer", "enum":[0, 1.0]},
                    "ratio":{"type":"number", "enum":[1, 1.5]},
                    "flag":{"type":"boolean", "const":true},
                    "bad":{"type":"string"},
                    "union":{"type":["string", "null"], "enum":["yes", null]},
                    "combo":{"oneOf":[{"type":"integer"}, {"type":"number"}], "enum":[1.5]}
                }
            })
        );
    }

    #[test]
    fn normalizes_items_combinators_and_definitions_without_typing_refs() {
        for key in ["$defs", "definitions"] {
            let reference = format!("#/{key}/Address");
            let converted = tools(&[json!({"name":"Address", "input_schema":{
                "properties":{"addresses":{"items":[{"$ref": &reference}, {"anyOf":[{}, {"type":"integer"}]}]}},
                (key):{"Address":{"properties":{"zip":{}}}, "Empty":{"type":"object", "required":["missing"]}}
            }})]);
            let schema = &converted[0]["parameters"];
            assert_eq!(
                schema["properties"]["addresses"],
                json!({"type":"array", "items":[
                    {"$ref": reference}, {"anyOf":[{"type":"string"}, {"type":"integer"}]}
                ]})
            );
            assert_eq!(
                schema[key]["Address"],
                json!({"type":"object", "additionalProperties":false,
                "required":["zip"], "properties":{"zip":{"type":"string"}}})
            );
            assert_eq!(
                schema[key]["Empty"],
                json!({"type":"object", "additionalProperties":false,
                "required":[], "properties":{}})
            );
        }
    }
}
