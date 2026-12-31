use super::index::Step;
use serde_json::{json, Value};
use std::io;

// Worst-case JSON quoting expansion is six bytes per raw byte. Keep enough
// space for page metadata as well as an extra scalar at the fragment boundary.
const FRAGMENT_BYTES: usize = 8 * 1024;
type Continuation = Option<(usize, usize)>;

pub(super) fn project(
    step: &Step<'_>,
    number: usize,
    part: usize,
    offset: usize,
) -> Result<(Value, Continuation), String> {
    let (field, value) = match (part, step.kind, step.result) {
        (0, "tool", _) => ("toolUse", step.body),
        (0, "toolResult", _) | (1, "tool", Some(_)) => ("toolResult", step.result.unwrap_or(step.body)),
        (0, "retry", _) => ("retry", step.body),
        (0, "error", _) => ("error", step.body),
        (0, _, _) => ("content", step.body),
        _ => return Err("Invalid replay detail part".into()),
    };
    let plain = if field == "content" {
        value.as_str().or_else(|| {
            if value["type"] == "text" && value.as_object().is_some_and(|obj| obj.len() == 2) {
                value["text"].as_str()
            } else {
                None
            }
        })
    } else {
        None
    };
    let (text, complete) = match plain {
        Some(text) => slice_text(text, offset)?,
        None => slice_json(value, offset)?,
    };
    let next = if !complete {
        Some((part, offset + text.len()))
    } else if part == 0 && step.result.is_some() {
        Some((1, 0))
    } else {
        None
    };
    Ok((
        json!({"step": number, "part": part, "field": field, "encoding": if plain.is_some() { "text" } else { "json" },
        "offset": offset, "text": text, "complete": complete}),
        next,
    ))
}

fn slice_text(text: &str, offset: usize) -> Result<(String, bool), String> {
    if !text.is_char_boundary(offset) || (offset != 0 && offset == text.len()) {
        return Err("Invalid replay detail offset".into());
    }
    let mut end = text.len().min(offset + FRAGMENT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Ok((text[offset..end].to_owned(), end == text.len()))
}

fn slice_json(value: &Value, offset: usize) -> Result<(String, bool), String> {
    struct Window {
        skip: usize,
        bytes: Vec<u8>,
        stopped: bool,
    }
    impl io::Write for Window {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let skipped = data.len().min(self.skip);
            self.skip -= skipped;
            let rest = &data[skipped..];
            let remaining = FRAGMENT_BYTES - self.bytes.len();
            self.bytes.extend_from_slice(&rest[..rest.len().min(remaining)]);
            if rest.len() > remaining {
                self.stopped = true;
                return Err(io::Error::other("replay window filled"));
            }
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut window = Window {
        skip: offset,
        bytes: Vec::new(),
        stopped: false,
    };
    if let Err(e) = serde_json::to_writer(&mut window, value) {
        if !window.stopped {
            return Err(e.to_string());
        }
    }
    if window.skip != 0 || window.bytes.is_empty() {
        return Err("Invalid replay detail offset".into());
    }
    if let Err(e) = std::str::from_utf8(&window.bytes) {
        if !window.stopped || e.error_len().is_some() {
            return Err("Invalid replay detail offset".into());
        }
        window.bytes.truncate(e.valid_up_to());
    }
    let text = String::from_utf8(window.bytes).map_err(|e| e.to_string())?;
    Ok((text, !window.stopped))
}
