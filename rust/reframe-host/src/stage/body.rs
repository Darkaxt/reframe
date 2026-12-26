//! Preserve Markdown outside Reframe's section and explicitly selected criteria.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

const CURRENT: &str = "## Current state";
pub(super) const RECEIPT: &str = "<!-- reframe-stage:";

fn outside_fences(body: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0;
    let mut fence = None;
    body.split_inclusive('\n').filter_map(move |line| {
        let at = offset;
        offset += line.len();
        let text = line.trim();
        if let Some(ch @ ('`' | '~')) = text.chars().next() {
            let run = text.chars().take_while(|&c| c == ch).count();
            if let Some((kind, length)) = fence {
                if kind == ch && run >= length && text[run..].trim().is_empty() {
                    fence = None;
                }
                return None;
            }
            if run >= 3 && (ch == '~' || !text[run..].contains('`')) {
                fence = Some((ch, run));
                return None;
            }
        }
        fence.is_none().then_some((at, line))
    })
}

fn section(body: &str) -> Option<(usize, Range<usize>)> {
    let mut headings = outside_fences(body).filter(|(_, line)| {
        let text = line.trim_start_matches(' ');
        line.len() - text.len() <= 3 && (text.starts_with("## ") || text.starts_with("# "))
    });
    let (start, line) = headings.find(|(_, line)| line.trim() == CURRENT)?;
    Some((
        start,
        start + line.len()..headings.next().map_or(body.len(), |(at, _)| at),
    ))
}

pub(super) fn current(body: &str) -> &str {
    section(body).map_or("", |(_, range)| body[range].trim())
}

pub(super) fn key(line: &str) -> Option<(&str, &str)> {
    line.strip_prefix("**")?
        .split_once(":**")
        .map(|(key, value)| (key, value.trim()))
}

pub(super) fn is_receipt(line: &str) -> bool {
    line.strip_prefix("**Update receipt:** ")
        .unwrap_or(line)
        .starts_with(RECEIPT)
}

pub(super) fn replace(body: &str, updates: &BTreeMap<String, String>, ticks: &BTreeSet<String>) -> String {
    let marked = mark_criteria(body, ticks);
    if updates.is_empty() {
        return marked;
    }
    let nl = if marked.contains("\r\n") { "\r\n" } else { "\n" };
    let mut pending = updates.clone();
    let receipt = pending.remove("Update receipt");
    let mut lines = Vec::new();
    let mut skipping = false;
    for line in current(&marked).lines() {
        if receipt.is_some() && is_receipt(line) {
            continue;
        }
        if let Some((key, _)) = key(line) {
            skipping = false;
            if let Some(value) = pending.remove(key) {
                if !value.is_empty() {
                    lines.push(format!("**{key}:** {value}"));
                }
                skipping = true;
                continue;
            }
        }
        if line.trim().is_empty() || criterion(line).is_some() {
            skipping = false;
        }
        if !skipping {
            lines.push(line.to_owned());
        }
    }
    lines.extend(
        pending
            .into_iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(key, value)| format!("**{key}:** {value}")),
    );
    lines.extend(receipt);
    let text = format!("{CURRENT}{nl}{nl}{}{nl}{nl}", lines.join(nl));
    if let Some((start, range)) = section(&marked) {
        format!("{}{text}{}", &marked[..start], &marked[range.end..])
    } else {
        format!("{text}{marked}")
    }
}

fn criterion(line: &str) -> Option<(usize, &str)> {
    let text = line.trim_start();
    let prefix = text.bytes().take_while(u8::is_ascii_digit).count();
    let item = if prefix > 0 {
        text[prefix..].strip_prefix(['.', ')'])?
    } else {
        text.strip_prefix(['-', '*', '+'])?
    };
    let item = item.strip_prefix([' ', '\t'])?.trim_start().strip_prefix('[')?;
    let mark = line.len() - item.len();
    let checked = item.as_bytes().first()?;
    if !matches!(checked, b' ' | b'x' | b'X') {
        return None;
    }
    let caption = item[1..].strip_prefix(']')?;
    if !caption.is_empty() && !caption.starts_with(char::is_whitespace) {
        return None;
    }
    Some((mark, caption.trim()))
}

fn id(caption: &str) -> Option<&str> {
    let token = caption.split_whitespace().next()?.trim_matches(['`', '*', ':']);
    let letters = token.bytes().take_while(u8::is_ascii_alphabetic).count();
    let rest = &token[letters..];
    let digits = rest.strip_prefix('-').unwrap_or(rest);
    (letters > 0
        && digits
            .split('.')
            .all(|segment| !segment.is_empty() && segment.bytes().all(|c| c.is_ascii_digit())))
    .then_some(token)
}

pub(super) fn is_criterion(line: &str) -> bool {
    criterion(line).is_some()
}

fn criteria_lines(body: &str) -> impl Iterator<Item = (usize, String, &str, bool)> {
    outside_fences(body)
        .filter_map(|(start, line)| {
            let (mark, caption) = criterion(line)?;
            Some((start + mark, caption, line.as_bytes()[mark] == b' '))
        })
        .enumerate()
        .map(|(position, (at, caption, open))| {
            let key = id(caption).map_or_else(|| format!("#{}", position + 1), str::to_owned);
            (at, key, caption, open)
        })
}

pub(super) fn criteria(body: &str) -> impl Iterator<Item = (String, &str, bool)> {
    criteria_lines(body).map(|(_, id, caption, open)| (id, caption, open))
}

fn mark_criteria(body: &str, ticks: &BTreeSet<String>) -> String {
    let mut result = body.to_owned();
    for (at, id, _, open) in criteria_lines(body) {
        if open && ticks.contains(&id) {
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
    }

    #[test]
    fn recognizes_nested_and_positional_criteria_including_in_state_except_fences() {
        let body = "- [x] `AC-3` ordered\n## Objective\n    + [ ] no explicit identifier\n## Current state\n- [ ] counted\n## Other\n```\n- [ ] ignored\n```\n1. [ ] **XY22.4:** ordered\n";
        let criteria = criteria(body).map(|(id, _, open)| (id, open)).collect::<Vec<_>>();
        assert_eq!(
            criteria,
            [
                (String::from("AC-3"), false),
                (String::from("#2"), true),
                (String::from("#3"), true),
                (String::from("XY22.4"), true)
            ]
        );
        assert!(replace(body, &BTreeMap::new(), &BTreeSet::from(["#2".into()])).contains("+ [x] no explicit"));
        assert!(replace(body, &BTreeMap::new(), &BTreeSet::from(["#3".into()])).contains("- [x] counted"));
    }

    #[test]
    fn replacing_field_in_state_never_removes_checkbox_line() {
        let body = "## Current state\n\n**Next:** old\n- [ ] R1 keep me\n";
        let updated = replace(body, &BTreeMap::from([("Next".into(), "new".into())]), &BTreeSet::new());
        assert!(updated.contains("**Next:** new"));
        assert!(updated.contains("- [ ] R1 keep me"));
    }

    #[test]
    fn replaces_multiline_values_removes_empty_fields_and_hides_receipt() {
        let body = "## Current state\n\n**Next:** old\ncontinuation\n**Done:** old\nold too\n\npreserve prose\n**Update receipt:** <!-- reframe-stage:old -->\n\n## Objective\n- [ ] R1 One thing\n";
        let updated = replace(
            body,
            &BTreeMap::from([
                ("Next".into(), "read".into()),
                ("Done".into(), "".into()),
                ("Update receipt".into(), "<!-- reframe-stage:new -->".into()),
            ]),
            &BTreeSet::new(),
        );
        assert_eq!(
            current(&updated),
            "**Next:** read\n\npreserve prose\n<!-- reframe-stage:new -->"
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
