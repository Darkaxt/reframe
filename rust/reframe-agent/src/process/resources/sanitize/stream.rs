//! The display text of a template field of any length, in bounded memory. Equal to sanitizing the whole field and
//! cutting the result, as `templateText` in OpenClaude 2fb88b8 src/services/mcp/pagination.ts does.
use super::partially_sanitize_unicode;
use crate::process::frame::storage_error;
use crate::process::rpc::RpcError;
use std::io::{ErrorKind, Read};
use unicode_normalization::char::canonical_combining_class;

const UTF16_CAP: usize = 2048;
const CHUNK: usize = 4096;
/// More marks of one class than can compose with a single character.
const SPARE: u8 = 16;
/// Marks that can still be within the cap, even if some of them compose.
const KEEP: usize = UTF16_CAP + SPARE as usize;

/// Reads until the result is full or the field ends. `check` runs before every read.
pub(super) fn project(
    mut reader: impl Read,
    mut check: impl FnMut() -> Result<(), RpcError>,
) -> Result<String, RpcError> {
    let malformed = || RpcError::MalformedFrame("invalid UTF-8 in MCP text".into());
    let (mut label, mut buffer, mut filled) = (Label::default(), [0u8; CHUNK], 0usize);
    while !label.full {
        check()?;
        // At most three bytes of a character are left from the last round, so there is always room.
        let count = match reader.read(&mut buffer[filled..]) {
            Ok(count) => count,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(storage_error(e)),
        };
        if count == 0 {
            if filled > 0 {
                return Err(malformed());
            }
            return Ok(label.finish());
        }
        filled += count;
        let valid = match std::str::from_utf8(&buffer[..filled]) {
            Ok(text) => text.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => return Err(malformed()),
        };
        let text = std::str::from_utf8(&buffer[..valid]).map_err(|_| malformed())?;
        label.push(text).map_err(RpcError::Invalid)?;
        buffer.copy_within(valid..filled, 0);
        filled -= valid;
    }
    Ok(label.finish())
}

#[derive(Default)]
struct Label {
    /// Final text, never above the cap.
    out: String,
    units: usize,
    full: bool,
    /// Sanitized text that later input can still change: the last starter and the marks behind it.
    pending: String,
}

impl Label {
    fn push(&mut self, text: &str) -> Result<(), String> {
        self.pending.push_str(text);
        let clean = partially_sanitize_unicode(&self.pending)?;
        // Normalization works from left to right: marks are never moved across a starter, and a starter that could
        // join the one before it has already done so. Nothing that follows changes what is before the last starter.
        let mut chars = clean.char_indices().rev();
        let last = chars.find(|(_, c)| canonical_combining_class(*c) == 0);
        let (settled, open) = clean.split_at(last.map_or(0, |(at, _)| at));
        self.settle(settled);
        self.pending = thin(open);
        Ok(())
    }

    fn settle(&mut self, text: &str) {
        for c in text.chars() {
            let c = if c.is_control() { ' ' } else { c };
            if self.full || self.units + c.len_utf16() > UTF16_CAP {
                self.full = true;
                return;
            }
            self.out.push(c);
            self.units += c.len_utf16();
            self.full = self.units == UTF16_CAP;
        }
    }

    fn finish(mut self) -> String {
        let pending = std::mem::take(&mut self.pending);
        self.settle(&pending);
        self.out
    }
}

/// Bounds an endless run of marks, which is already sorted by class. A mark is dropped only if it is behind the cap
/// and enough marks of its class are before it: then it can neither compose nor move forward.
fn thin(run: &str) -> String {
    let mut seen = [0u8; 256];
    run.chars()
        .enumerate()
        .filter(|(at, c)| {
            let seen = &mut seen[usize::from(canonical_combining_class(*c))];
            *seen = seen.saturating_add(1);
            *at < KEEP || *seen <= SPARE
        })
        .map(|(_, c)| c)
        .collect()
}
