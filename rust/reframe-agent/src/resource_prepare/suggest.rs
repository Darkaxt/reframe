//! Completion of `@server:uri` from metadata already in memory, for both composers.
//! Adapted from OpenClaude 2fb88b8 src/hooks/unifiedSuggestions.ts. Works on one keystroke: no server, disk or consent.
use super::mention;
use crate::process::resources::rows::{ResourceHint, ResourceIndex};
use serde_json::{json, Value};
use unicode_normalization::char::is_combining_mark;

const MAX_SUGGESTIONS: usize = 15;
const DESCRIPTION_WIDTH: usize = 60;

/// One line without characters that could move or hide other text.
pub(super) fn line(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_whitespace() || !hidden(*c))
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

pub(super) fn hidden(c: char) -> bool {
    c.is_control() || crate::unsafe_plan_char(c) || matches!(c, '\u{200b}' | '\u{2060}' | '\u{feff}')
}

/// Terminal columns of one character.
fn columns(c: char) -> usize {
    match c {
        '\u{200b}'..='\u{200d}' | '\u{fe00}'..='\u{fe0f}' => 0,
        _ if is_combining_mark(c) => 0,
        '\u{1100}'..='\u{115f}'
        | '\u{2e80}'..='\u{303e}'
        | '\u{3041}'..='\u{a4cf}'
        | '\u{ac00}'..='\u{d7a3}'
        | '\u{f900}'..='\u{faff}'
        | '\u{fe30}'..='\u{fe6f}'
        | '\u{ff00}'..='\u{ff60}'
        | '\u{ffe0}'..='\u{ffe6}'
        | '\u{1f300}'..='\u{1f64f}'
        | '\u{1f680}'..='\u{1f6ff}'
        | '\u{1f900}'..='\u{1faff}'
        | '\u{20000}'..='\u{3fffd}' => 2,
        _ => 1,
    }
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().map(columns).sum::<usize>() <= width {
        return text.to_owned();
    }
    let (mut out, mut used) = (String::new(), 0);
    for c in text.chars() {
        used += columns(c);
        if used > width - 1 {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// 0 is an exact match, 1 the worst. None if the characters of `query` do not all occur in order.
fn score(query: &str, text: &str, scattered: bool) -> Option<f64> {
    let text = text.to_lowercase();
    if text == query {
        return Some(0.0);
    }
    if let Some(at) = text.find(query) {
        let word = text[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
        return Some(match (at, word) {
            (0, _) => 0.05,
            (_, true) => 0.15,
            _ => 0.25,
        });
    }
    if !scattered {
        return None;
    }
    let mut wanted = query.chars().peekable();
    let (mut start, mut end, mut length) = (None, 0, 0);
    for (at, c) in text.chars().enumerate() {
        if wanted.next_if_eq(&c).is_some() {
            start.get_or_insert(at);
            end = at + 1;
            length += 1;
        }
    }
    let span = end - start?;
    // Letters spread over a long URI are a coincidence, not a match.
    (wanted.peek().is_none() && length > 1 && span <= length * 4)
        .then(|| 0.4 + 0.4 * (1.0 - length as f64 / span as f64))
}

/// The name counts most, as in the original weights.
fn rank(query: &str, hint: &ResourceHint, label: &str) -> Option<f64> {
    let description = hint.description.as_deref().unwrap_or_default();
    let title = hint.title.as_deref().unwrap_or_default();
    [
        (hint.name.as_str(), 0.0, true),
        (label, 0.02, true),
        (title, 0.05, true),
        (hint.server.as_str(), 0.1, false),
        (description, 0.1, false),
    ]
    .into_iter()
    .filter_map(|(text, penalty, scattered)| Some(score(query, text, scattered)? + penalty))
    .min_by(f64::total_cmp)
}

/// Rows in the index that no typed mention can name exactly: too long, or with spaces, quotes or hidden characters.
pub(super) fn unmentionable(index: &ResourceIndex) -> usize {
    index.hints.iter().filter(|hint| label(hint).is_none()).count()
}

fn label(hint: &ResourceHint) -> Option<String> {
    let label = format!("{}:{}", hint.server, hint.uri.as_ref()?);
    mention::is_exact(&label).then_some(label)
}

/// Up to 15 rows, best first and then in list order. `query` is the text after `@`; empty offers the first rows.
/// `insert` replaces the whole token including its `@`. `score` lets a client merge other sources; lower is better.
pub(super) fn suggestions(index: &ResourceIndex, query: &str) -> Vec<Value> {
    let query = query.trim_start_matches('@').to_lowercase();
    let mut found = Vec::new();
    for hint in &index.hints {
        let Some(label) = label(hint) else {
            continue;
        };
        let score = if query.is_empty() {
            Some(0.0)
        } else {
            rank(&query, hint, &label)
        };
        if let Some(score) = score {
            found.push((score, hint, label));
        }
        if query.is_empty() && found.len() == MAX_SUGGESTIONS {
            break;
        }
    }
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.truncate(MAX_SUGGESTIONS);
    found
        .into_iter()
        .map(|(score, hint, label)| {
            let uri = hint.uri.as_deref().unwrap_or_default();
            let description = [hint.description.as_deref().unwrap_or_default(), &hint.name, uri]
                .into_iter()
                .map(line)
                .find(|text| !text.trim().is_empty())
                .unwrap_or_default();
            json!({
                "kind": "mcp_resource",
                "server": hint.server,
                "uri": uri,
                "insert": format!("@{label} "),
                "label": label,
                "description": truncate(description.trim(), DESCRIPTION_WIDTH),
                "score": score,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(uri: Option<&str>, name: &str, description: Option<&str>) -> ResourceHint {
        ResourceHint {
            server: "docs".into(),
            uri: uri.map(str::to_owned),
            name: name.into(),
            title: None,
            description: description.map(str::to_owned),
            shortened: uri.is_none(),
        }
    }

    fn index(hints: Vec<ResourceHint>) -> ResourceIndex {
        ResourceIndex { hints, omitted: 0 }
    }

    fn labels(index: &ResourceIndex, query: &str) -> Vec<String> {
        let rows = suggestions(index, query).into_iter();
        rows.map(|row| row["label"].as_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn ranking_prefers_names_and_never_offers_a_row_that_cannot_be_submitted_exactly() {
        let index = index(vec![
            hint(Some("x:1"), "Changelog", Some("mentions the release guide")),
            hint(Some("x:2"), "Release guide", None),
            hint(Some("x:with space"), "Release guide spaced", None),
            hint(Some("x:\u{202e}flip"), "Release guide hidden", None),
            hint(None, "Release guide too long", None),
        ]);
        assert_eq!(labels(&index, "release"), ["docs:x:2", "docs:x:1"]);
        assert_eq!(labels(&index, "rlsgde"), ["docs:x:2"]);
        assert_eq!(labels(&index, "docs:x:1"), ["docs:x:1"]);
        assert!(labels(&index, "zebra").is_empty());
        assert_eq!(unmentionable(&index), 3);
    }

    #[test]
    fn an_empty_query_offers_fifteen_rows_with_one_short_description_line() {
        let wide = "界".repeat(40);
        let mut hints = vec![
            hint(Some("x:wide"), "n", Some(&wide)),
            hint(Some("x:lines"), "n", Some("a\nb\u{1b}[2J")),
            hint(Some("x:name"), "fallback", Some("")),
        ];
        hints.extend((0..20).map(|n| hint(Some(&format!("x:{n}")), "n", None)));
        let rows = suggestions(&index(hints), "");
        assert_eq!(rows.len(), MAX_SUGGESTIONS);
        // 29 characters of two columns and the ellipsis: 60 would be split in the middle of a character.
        assert_eq!(rows[0]["description"], format!("{}…", "界".repeat(29)));
        assert_eq!(rows[1]["description"], "a b[2J");
        assert_eq!(rows[2]["description"], "fallback");
        assert_eq!(rows[0]["insert"], "@docs:x:wide ");
    }
}
