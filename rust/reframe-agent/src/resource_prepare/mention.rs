//! `@server:uri` in the user's own text, and the context made of what was read for it.
//! Adapted from OpenClaude 2fb88b8 src/utils/attachments.ts:3143 (extractMcpResourceMentions) and
//! src/utils/messages.ts:2907 (mcp_resource).
use super::suggest::hidden;
use crate::process::{
    frame::json::{JsonText, Watch},
    resources::{ReadResourceOutput, ResourceContentBody, ResourceRows},
    RpcError,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

/// JavaScript string units for all attachments of one message together. A larger resource is not attached at all.
pub(super) const CONTEXT_UNITS: usize = 50_000;
const MIME: u64 = 128;
/// A longer mention cannot be typed.
const LONGEST: u64 = 128 * 1024;
/// What may end a sentence around a typed mention. Not a slash or a letter of any script: those belong to the URI.
const PROSE: &[char] = &[
    '.', ',', ';', ':', '!', '?', ')', ']', '}', '>', '\'', '’', '”', '»', '…', '。', '，', '、', '；', '：', '！',
    '？', '）', '】', '」', '』', '》',
];
/// More of them at the end than this are not read as prose.
const PROSE_LENGTH: usize = 8;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Mention {
    pub server: String,
    /// What was typed up to the next space or quote.
    pub uri: String,
}

impl Mention {
    /// What the text can name, longest first: all of it, then with ever less of the punctuation at its end.
    pub(super) fn candidates(&self) -> Vec<&str> {
        let mut found = vec![self.uri.as_str()];
        while let Some(shorter) = found[found.len() - 1].strip_suffix(PROSE) {
            if shorter.is_empty() || found.len() > PROSE_LENGTH {
                break;
            }
            found.push(shorter);
        }
        found
    }
}

/// Resources that were offered for completion and end like a sentence. Text that names one of them always means that
/// one, also after it left the list, and never a shorter neighbour. Kept as hashes for the whole conversation, as a
/// draft can outlive its preparation. An equal hash only costs a fallback.
#[derive(Clone, Default)]
pub(crate) struct Offered(Arc<Mutex<HashSet<u64>>>);

impl Offered {
    fn hash(server: &str, uri: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        (server, uri).hash(&mut hasher);
        hasher.finish()
    }

    pub(super) fn add(&self, rows: &ResourceRows, watch: Watch) -> Result<(), RpcError> {
        for row in rows.iter(watch) {
            let row = row?;
            let (uri, complete) = row.uri.prefix(LONGEST)?;
            if complete && uri.ends_with(PROSE) {
                let mut offered = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                offered.insert(Self::hash(&row.server, &uri));
            }
        }
        Ok(())
    }

    pub(super) fn contains(&self, server: &str, uri: &str) -> bool {
        let offered = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        offered.contains(&Self::hash(server, uri))
    }
}

/// Unique mentions in order. The original always drops all punctuation at the end, so it can never match a URI ending
/// in a slash. Here the listing decides between the `candidates`.
pub(super) fn mentions(text: &str) -> Vec<Mention> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r#"(?:^|\s)@([^\s"]+)"#).expect("valid mention regex"));
    let mut found = Vec::new();
    for token in re.captures_iter(text) {
        let Some((server, uri)) = token[1].split_once(':') else {
            continue;
        };
        let drive = server.len() == 1 && server.as_bytes()[0].is_ascii_alphabetic() && uri.starts_with(['/', '\\']);
        if server.is_empty() || uri.is_empty() || drive {
            continue;
        }
        let mention = Mention {
            server: server.to_owned(),
            uri: uri.to_owned(),
        };
        if !found.contains(&mention) {
            found.push(mention);
        }
    }
    found
}

/// Whether `@label` in a message names exactly this resource and shows every character of it.
pub(super) fn is_exact(label: &str) -> bool {
    let found = mentions(&format!("@{label}"));
    !label.contains(hidden)
        && matches!(found.as_slice(), [one] if label.strip_prefix(one.server.as_str()).and_then(|l| l.strip_prefix(':')) == Some(one.uri.as_str()))
}

/// Why a complete reply was not attached. `Read` errors never contain server text.
fn failure(error: RpcError) -> String {
    match error {
        RpcError::Oversized(_) => too_large(),
        RpcError::Cancelled => "cancelled".into(),
        RpcError::Storage(_) => "temporary storage failed".into(),
        _ => "invalid reply".into(),
    }
}

fn too_large() -> String {
    format!("too large for what is left of the {CONTEXT_UNITS} characters for attachments; nothing of it was attached")
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The complete text of one reply between two unguessable marks, or an error and nothing. Subtracts its size from
/// `left`. Binary parts are only named and never decoded, saved or attached.
pub(super) fn render(
    output: &ReadResourceOutput,
    uri: &str,
    name: &str,
    left: &mut usize,
    watch: Watch,
) -> Result<String, String> {
    let mark = uuid::Uuid::new_v4().simple().to_string();
    let source = format!(
        "server {} uri {} name {}",
        Value::from(output.server.as_str()),
        Value::from(uri),
        Value::from(name)
    );
    let mut body = String::new();
    let (mut texts, mut binaries) = (0, 0);
    let within = |text: &JsonText, limit: usize| text.within(limit as u64).map_err(failure);
    for part in output.contents.iter(watch) {
        let part = part.map_err(failure)?;
        match part.body {
            ResourceContentBody::Text(text) => {
                // At most three bytes for one unit, so this never refuses a text that fits.
                body.push_str(&within(&text, *left * 3)?);
                body.push('\n');
                texts += 1;
            }
            ResourceContentBody::Blob(_) => {
                let mime = match &part.mime_type {
                    Some(mime) => mime.prefix(MIME).map_err(failure)?.0,
                    None => "application/octet-stream".into(),
                };
                body.push_str(&format!("[Binary content: {}]\n", super::suggest::line(&mime)));
                binaries += 1;
            }
        }
        if units(&body) > *left {
            return Err(too_large());
        }
    }
    let (head, tail) = match (texts, binaries) {
        (0, 0) => ("", "(No content)"),
        (0, _) => ("", "Only the types of the binary parts are shown. Their content was not attached."),
        (_, 0) => (
            "Full contents of resource:\n",
            "Do NOT read this resource again unless you think it may have changed, since you already have the full contents.",
        ),
        _ => (
            "Full text of resource:\n",
            "Do NOT read this resource again for its text unless you think it may have changed. Binary parts are only named; their content was not attached.",
        ),
    };
    let text = format!("[MCP resource {mark}: {source}]\n{head}{body}[End of MCP resource {mark}]\n{tail}\n");
    *left = left.checked_sub(units(&text)).ok_or_else(too_large)?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(String, String)> {
        let rows = mentions(text).into_iter();
        rows.map(|m| (m.server, m.uri)).collect()
    }

    #[test]
    fn paths_quotes_and_plain_words_are_never_resources() {
        for text in [
            r#"@"C:\Users\me\file.txt""#,
            r"@C:\Users\me\file.txt",
            "@c:/Users/me/file.txt",
            r#"@"/Users/foo/my file.ts""#,
            "@/Users/foo/bar.ts",
            r#"@"/tmp/weird:name.txt""#,
            "mail me@host:22 now",
            "@name @: @a: @:b",
        ] {
            assert_eq!(found(text), [], "{text}");
        }
    }

    #[test]
    fn a_mention_keeps_later_colons_and_drops_only_sentence_punctuation() {
        let row = |server: &str, uri: &str| (server.to_owned(), uri.to_owned());
        assert_eq!(
            found("please check @server:res here\n@a-b:x:y/1 @server:res, @d:file:///dir/ @server:res"),
            [
                row("server", "res"),
                row("a-b", "x:y/1"),
                row("server", "res,"),
                row("d", "file:///dir/"),
            ]
        );
        for (uri, expected) in [
            ("res", &["res"][..]),
            ("res.)", &["res.)", "res.", "res"][..]),
            ("res。", &["res。", "res"][..]),
            ("dir/", &["dir/"][..]),
            ("dir/,", &["dir/,", "dir/"][..]),
            ("café", &["café"][..]),
            ("a#", &["a#"][..]),
            ("...", &["...", "..", "."][..]),
        ] {
            let mention = Mention {
                server: "s".into(),
                uri: uri.into(),
            };
            assert_eq!(mention.candidates(), expected, "{uri}");
        }
        assert!(is_exact("d:file:///dir/"));
        for label in ["d:a b", "d:a\"b", "C:/x", "d:", "d:a\u{202e}b"] {
            assert!(!is_exact(label), "{label}");
        }
    }
}
