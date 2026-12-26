//! OpenClaude 2fb88b8 WebFetchTool/preapproved.ts: raw Markdown eligibility, never consent.
use super::*;
use html5gum::{DefaultEmitter, Token, Tokenizer};

pub(super) fn trusted(url: &str) -> bool {
    let path = url
        .strip_prefix("https://")
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();
    // Ambiguous encoded paths and parent segments must go through extraction.
    if path.contains('%') || path.split('/').any(|s| matches!(s, "." | "..")) {
        return false;
    }
    include_str!("documentation.txt").lines().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
    })
}

// Tokenize instead of building a DOM. Don't execute scripts, load subresources or follow links.
pub(super) fn convert(html: &str, cancel: &AtomicBool) -> Result<String> {
    let mut emitter = DefaultEmitter::<()>::default();
    emitter.naively_switch_states(true);
    let mut out = String::new();
    let mut skip = None;
    let mut link = None;
    let mut pre = false;
    for token in Tokenizer::new_with_emitter(html, emitter) {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        if out.len() > 4 * MAX_TEXT {
            break;
        }
        let token = token.map_err(|_| "HTML read failed")?;
        if let Some(name) = &skip {
            if matches!(&token,Token::EndTag(tag) if &tag.name==name) {
                skip = None;
            }
            continue;
        }
        match token {
            Token::StartTag(tag) => match tag.name.0.as_slice() {
                b"title" | b"script" | b"style" | b"template" | b"noscript" | b"svg" => {
                    if !tag.self_closing {
                        skip = Some(tag.name)
                    }
                }
                b"p" | b"div" | b"br" | b"tr" | b"section" => out.push('\n'),
                b"td" | b"th" => out.push_str(" | "),
                b"li" => out.push_str("\n- "),
                [b'h', level @ b'1'..=b'6'] => {
                    out.push('\n');
                    out.push_str(&"#".repeat((level - b'0') as usize));
                    out.push(' ');
                }
                b"pre" => {
                    pre = true;
                    out.push_str("\n```\n");
                }
                b"code" if !pre => out.push('`'),
                b"strong" | b"b" => out.push_str("**"),
                b"em" | b"i" => out.push('*'),
                b"a" => {
                    if let Some(href) = tag.attributes.get(b"href".as_slice()) {
                        link = Some(String::from_utf8_lossy(href).into_owned());
                        out.push('[');
                    }
                }
                b"img" => {
                    if let Some(alt) = tag.attributes.get(b"alt".as_slice()) {
                        out.push_str(&String::from_utf8_lossy(alt));
                    }
                }
                _ => {}
            },
            Token::EndTag(tag) => match tag.name.0.as_slice() {
                b"a" => {
                    if let Some(url) = link.take() {
                        out.push_str("](");
                        out.push_str(&url);
                        out.push(')');
                    }
                }
                b"pre" => {
                    pre = false;
                    out.push_str("\n```\n");
                }
                b"code" if !pre => out.push('`'),
                b"strong" | b"b" => out.push_str("**"),
                b"em" | b"i" => out.push('*'),
                b"p" | b"div" | b"li" | b"tr" | [b'h', b'1'..=b'6'] => out.push('\n'),
                _ => {}
            },
            Token::String(s) => {
                let text = String::from_utf8_lossy(&s);
                if pre {
                    out.push_str(&text);
                } else {
                    for c in text.chars() {
                        if !c.is_whitespace() {
                            out.push(c);
                        } else if !out.ends_with([' ', '\n']) {
                            out.push(' ');
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out.trim().to_owned())
}
