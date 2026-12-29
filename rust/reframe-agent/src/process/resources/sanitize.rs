//! Validation, Unicode NFKC sanitization and projection for MCP resources and templates.
//! Adapted from OpenClaude 2fb88b8 src/services/mcp/pagination.ts and src/utils/sanitization.ts.
use super::super::frame::json::{Json, JsonText, Watch};
use super::content::{optional_text, required_text};
use super::rows::Annotations;
use super::{ResourceAnnotations, ResourceTemplateEntry, RpcError, TEMPLATE_SERVER_BYTE_LIMIT};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

mod stream;
#[cfg(test)]
mod tests;

const MAX_SANITIZE_ITERATIONS: usize = 10;
/// For one call. A template field of any length goes through `stream` in small parts.
const MAX_NFKC_UTF16: usize = 256 * 1024;

fn category_c_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\p{C}").expect("valid Unicode category C regex"))
}

fn dangerous_unicode_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[\p{Cf}\p{Co}\p{Cn}\u{200B}-\u{200F}\u{202A}-\u{202E}\u{2066}-\u{2069}\u{FEFF}\u{E000}-\u{F8FF}]")
            .expect("valid Unicode sanitization regex")
    })
}

pub(super) fn has_unsafe_category_c(text: &str) -> bool {
    category_c_regex().is_match(text)
}

fn nfkc_normalize(input: &str) -> Result<String, String> {
    if input.encode_utf16().nth(MAX_NFKC_UTF16).is_some() {
        return Err("Unicode NFKC input exceeded size limit".into());
    }
    let (mut out, mut units) = (String::with_capacity(input.len()), 0);
    // One character can become 18, so the result is measured while it is collected.
    for c in input.nfkc() {
        units += c.len_utf16();
        if units > MAX_NFKC_UTF16 {
            return Err("Unicode NFKC expansion exceeded size limit".into());
        }
        out.push(c);
    }
    Ok(out)
}

pub(crate) fn partially_sanitize_unicode(input: &str) -> Result<String, String> {
    let re = dangerous_unicode_regex();
    let mut current = input.to_owned();
    for _ in 0..MAX_SANITIZE_ITERATIONS {
        let normalized = nfkc_normalize(&current)?;
        let next = re.replace_all(&normalized, "");
        if next == current {
            return Ok(current);
        }
        current = next.into_owned();
    }
    Err("Unicode sanitization reached maximum iterations".into())
}

#[cfg(test)]
pub(super) fn template_text(text: &str) -> Result<String, String> {
    stream::project(text.as_bytes(), || Ok(())).map_err(RpcError::into_string)
}

/// The display text of a field of any length. Only as much of it is read as the short result needs.
fn template_field(field: &JsonText, watch: Watch) -> Result<String, RpcError> {
    stream::project(field.reader(), || watch.check())
}

/// ISO 8601 date and time with a zone, as the MCP SDK schema requires. Seconds are optional.
pub(super) fn is_timestamp(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(concat!(
            r"\A([0-9]{4})-([0-9]{2})-([0-9]{2})T(?:[01][0-9]|2[0-3]):[0-5][0-9](?::[0-5][0-9](?:\.[0-9]+)?)?",
            r"(?:Z|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])\z"
        ))
        .expect("valid timestamp regex")
    });
    let Some(parts) = re.captures(text) else {
        return false;
    };
    let (Ok(year), Ok(month), Ok(day)) = (parts[1].parse(), parts[2].parse::<u8>(), parts[3].parse()) else {
        return false;
    };
    time::Month::try_from(month).is_ok_and(|month| time::Date::from_calendar_date(year, month, day).is_ok())
}

pub(super) fn project_template(server: &str, item: &Json, watch: Watch) -> Result<ResourceTemplateEntry, RpcError> {
    let invalid = |message: &str| Err(RpcError::Invalid(message.into()));
    if !item.is_object() {
        return invalid("Invalid MCP resource template item");
    }
    let keys = ["uriTemplate", "name", "title", "description", "mimeType", "annotations"];
    let [uri_template, name, title, description, mime_type, annotations] = item.fields(keys, watch)?;
    // Longer than all templates of a server may be together.
    let uri_template = required_text(uri_template, "uriTemplate")?.within(TEMPLATE_SERVER_BYTE_LIMIT as u64)?;
    if uri_template.is_empty() {
        return invalid("Empty MCP field: uriTemplate");
    }
    if has_unsafe_category_c(&uri_template) || has_unsafe_category_c(server) {
        return invalid("Unsafe MCP resource template identifier");
    }
    let optional = |field, key| -> Result<Option<String>, RpcError> {
        let text = optional_text(field, key)?;
        text.map(|text| template_field(&text, watch)).transpose()
    };
    Ok(ResourceTemplateEntry {
        server: server.to_owned(),
        uri_template,
        name: template_field(&required_text(name, "name")?, watch)?,
        title: optional(title, "title")?,
        description: optional(description, "description")?,
        mime_type: optional(mime_type, "mimeType")?,
        annotations: match Annotations::parse(annotations, watch)? {
            Some(annotations) => Some(template_annotations(annotations, watch)?),
            None => None,
        },
    })
}

fn template_annotations(annotations: Annotations, watch: Watch) -> Result<ResourceAnnotations, RpcError> {
    let mut audience = annotations.audience.as_ref().map(|_| Vec::new());
    if let (Some(roles), Some(all)) = (&mut audience, annotations.audience) {
        for role in all.items(watch) {
            // `"user",` is the shortest entry of the projected list.
            if roles.len() > TEMPLATE_SERVER_BYTE_LIMIT / 7 {
                return Err(RpcError::Oversized("MCP template audience is too long".into()));
            }
            roles.push(required_text(Some(role?), "audience")?.within(16)?);
        }
    }
    Ok(ResourceAnnotations {
        audience,
        priority: annotations.priority,
        last_modified: annotations.last_modified,
    })
}

fn annotations_to_json(annotations: &ResourceAnnotations) -> Value {
    let mut obj = Map::new();
    if let Some(audience) = &annotations.audience {
        obj.insert("audience".into(), json!(audience));
    }
    if let Some(priority) = &annotations.priority {
        obj.insert("priority".into(), json!(priority));
    }
    if let Some(last_modified) = &annotations.last_modified {
        obj.insert("lastModified".into(), json!(last_modified));
    }
    Value::Object(obj)
}

pub(crate) fn template_to_json(entry: &ResourceTemplateEntry) -> Value {
    let mut obj = Map::new();
    obj.insert("server".into(), json!(entry.server));
    obj.insert("uriTemplate".into(), json!(entry.uri_template));
    obj.insert("name".into(), json!(entry.name));
    if let Some(title) = &entry.title {
        obj.insert("title".into(), json!(title));
    }
    if let Some(desc) = &entry.description {
        obj.insert("description".into(), json!(desc));
    }
    if let Some(mime) = &entry.mime_type {
        obj.insert("mimeType".into(), json!(mime));
    }
    if let Some(annotations) = &entry.annotations {
        obj.insert("annotations".into(), annotations_to_json(annotations));
    }
    Value::Object(obj)
}
