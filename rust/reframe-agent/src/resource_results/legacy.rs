//! `String(toolResult)` of OpenClaude 2fb88b8 src/services/mcp/client.ts:4359–4365, with JavaScript's own rules.
use super::output::BlockWriter;
use super::text::{prefix, sanitize};
use crate::process::frame::json::{Json, Watch, ITEM_LIMIT};

/// Writes strings of any length as they are decoded. Nothing inside an object is read, as in JavaScript.
pub(super) fn string(value: &Json, out: &mut BlockWriter, watch: Watch) -> Result<(), String> {
    if let Some(text) = value.text() {
        return sanitize(text.reader(), watch.cancel, |part| out.text(part));
    }
    if let Some(flag) = value.boolean() {
        return out.text(if flag { "true" } else { "false" });
    }
    if value.is_null() {
        return out.text("null");
    }
    if value.is_object() {
        return out.text("[object Object]");
    }
    if !value.is_array() {
        let (digits, complete) = prefix(value.reader(), ITEM_LIMIT as usize)?;
        if !complete {
            return Err("MCP number is too long".into());
        }
        return out.text(&number(digits.parse().map_err(|_| "Invalid MCP number")?));
    }
    for (index, item) in value.items(watch).enumerate() {
        let item = item.map_err(|e| e.into_string())?;
        if index > 0 {
            out.text(",")?;
        }
        // Only here is null empty.
        if !item.is_null() {
            string(&item, out, watch)?;
        }
    }
    Ok(())
}

/// ECMAScript Number::toString.
pub(super) fn number(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    if value.is_infinite() {
        return format!("{sign}Infinity");
    }
    // The shortest digits that give the same number, as in JavaScript.
    let shortest = format!("{:e}", value.abs());
    let (digits, exponent) = shortest.split_once('e').unwrap_or((shortest.as_str(), "0"));
    let digits = digits.replace('.', "");
    let exponent: i32 = exponent.parse().unwrap_or_default();
    // Digits before the decimal point.
    let whole = exponent + 1;
    let count = digits.len() as i32;
    let text = match whole {
        1..=21 if count <= whole => digits + &"0".repeat((whole - count) as usize),
        1..=21 => format!("{}.{}", &digits[..whole as usize], &digits[whole as usize..]),
        -5..=0 => format!("0.{}{digits}", "0".repeat(-whole as usize)),
        _ => {
            let (first, rest) = digits.split_at(1);
            let point = if rest.is_empty() { "" } else { "." };
            format!("{first}{point}{rest}e{exponent:+}")
        }
    };
    format!("{sign}{text}")
}
