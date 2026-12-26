//! Preserve Markdown outside Reframe's section and explicitly selected criteria.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

const CURRENT: &str = "## Current state";

fn headings(body: &str) -> Vec<(usize, usize, &str)> {
    let mut offset = 0;
    let mut fence = None;
    let mut headings = Vec::new();
    for raw in body.split_inclusive('\n') {
        let start = offset;
        offset += raw.len();
        let line = raw.trim_end();
        let text = line.trim_start_matches(' ');
        if line.len() - text.len() > 3 {
            continue;
        }
        if let Some(ch @ ('`' | '~')) = text.chars().next() {
            let run = text.chars().take_while(|&c| c == ch).count();
            if let Some((kind, length)) = fence {
                if kind == ch && run >= length && text[run..].trim().is_empty() {
                    fence = None;
                }
                continue;
            } else if run >= 3 && (ch == '~' || !text[run..].contains('`')) {
                fence = Some((ch, run));
                continue;
            }
        }
        if fence.is_none() && (text.starts_with("## ") || text.starts_with("# ")) {
            headings.push((start, offset, text));
        }
    }
    headings
}

fn section(body: &str, name: &str) -> Option<(usize, Range<usize>)> {
    let headings = headings(body);
    let idx = headings.iter().position(|&(_, _, heading)| heading == name)?;
    let (start, content, _) = headings[idx];
    let end = headings.get(idx + 1).map_or(body.len(), |heading| heading.0);
    Some((start, content..end))
}

pub(super) fn current(body: &str) -> &str {
    section(body, CURRENT).map_or("", |(_, range)| body[range].trim())
}

pub(super) fn replace(body: &str, updates: &BTreeMap<String, String>, ticks: &BTreeSet<String>) -> String {
    let marked = mark_criteria(body, ticks);
    if updates.is_empty() {
        return marked;
    }
    let nl = if marked.contains("\r\n") { "\r\n" } else { "\n" };
    let mut pending = updates.clone();
    let mut lines = Vec::new();
    for line in current(&marked).lines() {
        if let Some((key, _)) = line.strip_prefix("**").and_then(|line| line.split_once(":**")) {
            if let Some(value) = pending.remove(key) {
                lines.push(format!("**{key}:** {value}"));
                continue;
            }
        }
        lines.push(line.to_owned());
    }
    lines.extend(pending.into_iter().map(|(key, value)| format!("**{key}:** {value}")));
    let text = format!("{CURRENT}{nl}{nl}{}{nl}{nl}", lines.join(nl));
    if let Some((start, range)) = section(&marked, CURRENT) {
        format!("{}{text}{}", &marked[..start], &marked[range.end..])
    } else {
        format!("{text}{marked}")
    }
}

fn criterion(line: &str) -> Option<(usize, &str)> {
    // Only checklist items whose first word is a requirement ID, e.g. R2.5.
    let line_start = line.trim_start_matches(' ');
    let indent = line.len() - line_start.len();
    if indent > 3 {
        return None;
    }
    let item = line_start
        .strip_prefix("- [")
        .or_else(|| line_start.strip_prefix("* ["))?;
    let (mark, caption) = item.split_once("] ")?;
    if !matches!(mark, " " | "x" | "X") {
        return None;
    }
    let id = caption.split_whitespace().next()?.trim_matches('`');
    let rest = id.strip_prefix('R')?;
    if rest
        .split('.')
        .all(|segment| !segment.is_empty() && segment.bytes().all(|c| c.is_ascii_digit()))
    {
        Some((indent + 3, id))
    } else {
        None
    }
}

fn criteria_lines(body: &str) -> impl Iterator<Item = (usize, &str, bool)> {
    let range = section(body, "## Criteria").map_or(0..0, |(_, range)| range);
    let mut offset = range.start;
    let mut fence = None;
    body[range].split_inclusive('\n').filter_map(move |line| {
        let start = offset;
        offset += line.len();
        let text = line.trim();
        if let Some(ch @ ('`' | '~')) = text.chars().next() {
            let run = text.chars().take_while(|&c| c == ch).count();
            if let Some((kind, len)) = fence {
                if ch == kind && run >= len && text[run..].trim().is_empty() {
                    fence = None;
                }
                return None;
            } else if run >= 3 {
                fence = Some((ch, run));
                return None;
            }
        }
        if fence.is_some() {
            return None;
        }
        let (mark, id) = criterion(line)?;
        Some((start + mark, id, line.as_bytes()[mark] == b' '))
    })
}

pub(super) fn criteria(body: &str) -> impl Iterator<Item = (&str, bool)> {
    criteria_lines(body).map(|(_, id, open)| (id, open))
}

fn mark_criteria(body: &str, ticks: &BTreeSet<String>) -> String {
    let mut result = body.to_owned();
    for (at, id, open) in criteria_lines(body) {
        if open && ticks.contains(id) {
            result.replace_range(at..at + 1, "x");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_exact_fields_and_criteria_without_touching_examples_or_crlf() {
        let body = "## Objective\r\n```md\r\n## Current state\r\nexample\r\n```\r\n## Current state\r\n\r\n**Next:** old\r\n**Done:** preserve\r\n\r\n## Criteria\r\n- [ ] R2.1 real\r\n~~~md\r\n- [ ] R2.1 example\r\n~~~\r\n- [ ] R2.10 other\r\n";
        let updated = replace(
            body,
            &BTreeMap::from([("Next".into(), "new".into())]),
            &BTreeSet::from(["R2.1".into()]),
        );
        assert_eq!(
            updated,
            body.replace("**Next:** old", "**Next:** new")
                .replace("[ ] R2.1 real", "[x] R2.1 real")
        );
        assert_eq!(
            criteria(&updated).collect::<Vec<_>>(),
            vec![("R2.1", false), ("R2.10", true)]
        );
    }

    #[test]
    fn adds_missing_state_without_rewriting_existing_body() {
        let body = "## Objective\nSomething\n\n## Criteria\n- [ ] R1 An item\n";
        let updated = replace(
            body,
            &BTreeMap::from([("Next".into(), "read".into())]),
            &BTreeSet::new(),
        );
        assert!(updated.ends_with(body));
        assert_eq!(current(&updated), "**Next:** read");
    }
}
