//! Server text of any length in small segments: decoded, sanitized or escaped, and cut only between characters.
use crate::process::resources::partially_sanitize_unicode;
use regex::Regex;
use serde_json::Value;
use std::{
    io::{ErrorKind, Read},
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};

/// Small enough that no NFKC expansion of a segment reaches the limit of the normalizer.
const SEGMENT: usize = 8 * 1024;

pub(super) fn active(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".into());
    }
    Ok(())
}

/// Hands on the source as text. `cut` says how much of the decoded text may go now; the rest waits for more.
fn segments(
    mut source: impl Read,
    cancel: &AtomicBool,
    cut: impl Fn(&str) -> usize,
    mut sink: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let (mut held, mut chunk) = (Vec::new(), vec![0; SEGMENT]);
    loop {
        active(cancel)?;
        let count = match source.read(&mut chunk) {
            Ok(count) => count,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("Could not read MCP text: {e}")),
        };
        held.extend_from_slice(&chunk[..count]);
        let text = match std::str::from_utf8(&held) {
            Ok(text) => text,
            // A character cut by the end of this read.
            Err(e) if e.error_len().is_none() && count > 0 => {
                std::str::from_utf8(&held[..e.valid_up_to()]).map_err(|e| e.to_string())?
            }
            Err(_) => return Err("MCP text is not UTF-8".into()),
        };
        let end = if count == 0 { text.len() } else { cut(text) };
        if end > 0 {
            sink(&text[..end])?;
            held.drain(..end);
        }
        if count == 0 {
            return Ok(());
        }
    }
}

/// Characters that never combine with what stands before them, so normalizing both sides separately gives the
/// same text as normalizing the whole.
fn starts_segment(c: char) -> bool {
    c.is_ascii()
        || matches!(c, '\u{400}'..='\u{481}' | '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fa}'
            | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}')
}

fn boundary(text: &str) -> usize {
    match text.rfind(starts_segment) {
        Some(at) if at > 0 => at,
        // No such character in a whole segment. A cut anywhere still removes every dangerous character and can
        // at worst leave one accent uncombined.
        _ if text.len() >= SEGMENT => text.len(),
        _ => 0,
    }
}

/// `recursivelySanitizeUnicode` of the pinned original for a string of any length.
pub(super) fn sanitize(
    source: impl Read,
    cancel: &AtomicBool,
    mut sink: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    segments(source, cancel, boundary, |text| {
        // ASCII is already normalized and contains none of the removed characters.
        if text.is_ascii() {
            return sink(text);
        }
        sink(&partially_sanitize_unicode(text)?)
    })
}

/// A URI stays exact, because the model needs it for a later read. Invisible, control and text-direction
/// characters are written as `\u{..}`, so none of them can disguise it.
pub(super) fn identifier(
    source: impl Read,
    cancel: &AtomicBool,
    mut sink: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    static HIDDEN: OnceLock<Regex> = OnceLock::new();
    let hidden = HIDDEN.get_or_init(|| Regex::new(r"\p{C}").expect("valid Unicode category C regex"));
    segments(source, cancel, str::len, |text| sink(&escape(hidden, text)))
}

/// For a terminal or a text view: like `identifier`, but lines and tabs stay.
pub(super) fn displayable(text: &str) -> String {
    static HIDDEN: OnceLock<Regex> = OnceLock::new();
    let hidden = HIDDEN.get_or_init(|| Regex::new(r"[\p{C}&&[^\n\t]]").expect("valid Unicode category C regex"));
    escape(hidden, text)
}

fn escape(hidden: &Regex, text: &str) -> String {
    let escaped = |found: &regex::Captures| found[0].escape_unicode().to_string();
    hidden.replace_all(text, escaped).into_owned()
}

/// The inside of a JSON string.
pub(super) fn quoted(text: &str) -> String {
    let json = Value::from(text).to_string();
    json[1..json.len() - 1].to_owned()
}

/// At most `limit` bytes from the start, cut between characters, and whether that is everything.
pub(super) fn prefix(source: impl Read, limit: usize) -> Result<(String, bool), String> {
    let mut bytes = Vec::new();
    source
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read the MCP result: {e}"))?;
    let complete = bytes.len() <= limit;
    bytes.truncate(limit);
    let valid = match std::str::from_utf8(&bytes) {
        Ok(text) => text.len(),
        Err(e) if e.error_len().is_none() && !complete => e.valid_up_to(),
        Err(_) => return Err("MCP result is not UTF-8".into()),
    };
    bytes.truncate(valid);
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    Ok((text, complete))
}

/// `formatFileSize` of the pinned original.
pub(super) fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64;
    for unit in ["KB", "MB"] {
        value /= 1024.0;
        let rounded = format!("{value:.1}");
        // Compared after rounding, so 1048575 bytes are 1MB and not 1024KB.
        if rounded != "1024.0" && value < 1024.0 {
            return format!("{}{unit}", rounded.trim_end_matches(".0"));
        }
    }
    format!("{:.1}", value / 1024.0).trim_end_matches(".0").to_owned() + "GB"
}
