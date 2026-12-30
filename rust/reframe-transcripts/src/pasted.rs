//! Unwraps Claude Code's `<pasted_content id="...">...</pasted_content id="...">` blocks.
//! Only a block whose closing tag repeats the opening tag's non-empty id counts; anything else stays literal text,
//! and blocks inside a block stay text.

use std::borrow::Cow;

const OPEN_PREFIX: &str = "<pasted_content id=\"";
const CLOSE_PREFIX: &str = "</pasted_content id=\"";

/// Returns `text` with all valid `<pasted_content id="...">` wrappers removed (no tag or id left).
pub fn plain(text: &str) -> Cow<'_, str> {
    if !text.contains(OPEN_PREFIX) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut literal_start = 0;
    let mut pos = 0;
    let mut matched = false;
    while pos < text.len() {
        let Some(rel) = text[pos..].find(OPEN_PREFIX) else {
            break;
        };
        let open = pos + rel;
        let Some((body_start, body_end, after_close)) = try_match(text, open) else {
            pos = open + OPEN_PREFIX.len();
            continue;
        };
        matched = true;
        out.push_str(&text[literal_start..open]);
        out.push_str(trim_one_newline(&text[body_start..body_end]));
        literal_start = after_close;
        pos = after_close;
    }
    if !matched {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[literal_start..]);
    Cow::Owned(out)
}

/// If `text` (ignoring outer whitespace) is a single `<pasted_content id="...">` block, returns its inner text;
/// otherwise returns `text` unchanged.
pub fn unwrap_single(text: &str) -> &str {
    let trimmed = text.trim();
    if !trimmed.starts_with(OPEN_PREFIX) {
        return text;
    }
    let Some((body_start, body_end, after_close)) = try_match(trimmed, 0) else {
        return text;
    };
    if after_close != trimmed.len() {
        return text;
    }
    trim_one_newline(&trimmed[body_start..body_end])
}

fn try_match(text: &str, open: usize) -> Option<(usize, usize, usize)> {
    let id_start = open + OPEN_PREFIX.len();
    let id_rel = text[id_start..].find("\">")?;
    if id_rel == 0 {
        return None;
    }
    let id = &text[id_start..id_start + id_rel];
    if id.bytes().any(|b| matches!(b, b'"' | b'>' | b'<' | b'\r' | b'\n')) {
        return None;
    }
    let close_tag = format!("{CLOSE_PREFIX}{id}\">");
    let body_start = id_start + id_rel + 2;
    let body_rel = text[body_start..].find(&close_tag)?;
    let body_end = body_start + body_rel;
    let after_close = body_end + close_tag.len();
    Some((body_start, body_end, after_close))
}

fn trim_one_newline(mut body: &str) -> &str {
    if let Some(rest) = body.strip_prefix("\r\n").or_else(|| body.strip_prefix('\n')) {
        body = rest;
    }
    if let Some(rest) = body.strip_suffix("\r\n").or_else(|| body.strip_suffix('\n')) {
        body = rest;
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_matching_blocks_and_leaves_invalid_ones_literal() {
        let single = "<pasted_content id=\"d8d8\">\nhello\nworld\n</pasted_content id=\"d8d8\">";
        assert_eq!(plain(single), "hello\nworld");
        assert_eq!(unwrap_single(single), "hello\nworld");

        let mixed = "before\n<pasted_content id=\"a1\">\npart 1\n</pasted_content id=\"a1\">\nmiddle\n<pasted_content id=\"b2\">\npart 2\n</pasted_content id=\"b2\">\nafter";
        assert_eq!(plain(mixed), "before\npart 1\nmiddle\npart 2\nafter");
        assert_eq!(unwrap_single(mixed), mixed);

        let mismatched = "<pasted_content id=\"a1\">\nhello\n</pasted_content id=\"b2\">";
        assert_eq!(plain(mismatched), mismatched);
        assert_eq!(unwrap_single(mismatched), mismatched);

        let nested = "<pasted_content id=\"outer\">\n<pasted_content id=\"inner\">\nhi\n</pasted_content id=\"inner\">\n</pasted_content id=\"outer\">";
        assert_eq!(
            unwrap_single(nested),
            "<pasted_content id=\"inner\">\nhi\n</pasted_content id=\"inner\">"
        );
    }
}
