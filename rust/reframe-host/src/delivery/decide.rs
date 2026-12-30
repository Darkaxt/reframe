//! Whether an owner may hand out work for a delivery now: decided from its record, the request and the state of the
//! issues in the way.

use serde_json::{json, Value};

use super::book::{key, Book, Open};
use crate::stage::{issue_name, Look};

/// What a request says of deliveries. `delivers` is the delivery's full name.
pub(super) struct Ask<'a> {
    pub delivers: &'a str,
    pub previous: Option<&'a str>,
    pub beside: Option<&'a str>,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Pass {
    /// What changes, for the record.
    pub events: Vec<Value>,
    /// What the user is shown.
    pub lines: Vec<Value>,
    /// For the answer.
    pub notes: Vec<String>,
}

const PREVIOUS: &str = "previous is \"released: <version or commit>\" or \"parked: <reason>\", with a text after the \
                        colon";
const BESIDE: &str =
    "beside is \"owner: <the user's words>\" or \"repair: <the released version and what is broken in \
                      it>\", with a text after the colon";

/// One line of `previous`: the delivery it names, if any, and what is said of it.
#[derive(Debug, PartialEq)]
pub(super) struct Word {
    pub named: Option<String>,
    pub text: String,
}

/// `kind: text` with a text.
fn said(line: &str, kinds: [&str; 2]) -> Option<String> {
    let (kind, text) = line.split_once(':')?;
    let (kind, text) = (kind.trim().to_ascii_lowercase(), text.trim());
    (kinds.contains(&kind.as_str()) && !text.is_empty()).then(|| format!("{kind}: {text}"))
}

pub(super) fn words(previous: Option<&str>) -> Result<Vec<Word>, String> {
    let lines = previous.unwrap_or("").lines().map(str::trim);
    lines
        .filter(|line| !line.is_empty())
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            // "<name> released: ...": the word begins after the name.
            let at = [" released:", " parked:"].iter().filter_map(|w| lower.find(w)).min();
            let (named, rest) = match at {
                Some(at) if said(line, ["released", "parked"]).is_none() => (Some(line[..at].trim()), &line[at..]),
                _ => (None, line),
            };
            let text = said(rest, ["released", "parked"]).ok_or(PREVIOUS)?;
            Ok(Word {
                named: named.map(str::to_owned),
                text,
            })
        })
        .collect()
}

fn exception(beside: Option<&str>) -> Result<Option<String>, String> {
    match beside.map(|text| text.split_whitespace().collect::<Vec<_>>().join(" ")) {
        None => Ok(None),
        Some(text) if text.is_empty() => Ok(None),
        Some(text) => said(&text, ["owner", "repair"]).map(Some).ok_or_else(|| BESIDE.into()),
    }
}

/// What was said for a delivery (empty: not known) and changed nothing: the user is shown it as that.
pub(super) fn unused(delivers: &str, line: &str) -> Value {
    json!({ "kind": "unused", "delivery": "", "for": delivers, "line": line })
}

/// Whether `named` (also `#12` alone) is this delivery.
fn names(named: &str, open: &Open) -> bool {
    let (named, id) = (key(named), key(&open.name));
    named == id || (named.starts_with('#') && id.ends_with(&named))
}

/// `workers` tells of a delivery (its key) which workers it has; `issue` reads an issue, and is asked only for one that
/// is in the way.
pub(super) fn decide(
    book: &Book,
    ask: &Ask<'_>,
    workers: &dyn Fn(&str) -> String,
    issue: &mut dyn FnMut(&str) -> Result<Look, String>,
    now_ms: i64,
) -> Result<Pass, String> {
    let words = words(ask.previous)?;
    let beside = exception(ask.beside)?;
    let wanted = key(ask.delivers);
    let is_open = book.find(&wanted).is_some();
    let in_way: Vec<&Open> = if is_open {
        book.repairs_before(&wanted)
    } else {
        book.open.iter().collect()
    };
    let mut pass = Pass::default();
    // What previous ends: first the lines that name a delivery.
    let mut ended: Vec<(&Open, &Word)> = Vec::new();
    for word in &words {
        let mut others = book.open.iter().filter(|open| key(&open.name) != wanted);
        let named = word
            .named
            .as_ref()
            .and_then(|named| others.find(|open| names(named, open)));
        if let Some(open) = named.filter(|open| !ended.iter().any(|(other, _)| other.name == open.name)) {
            ended.push((open, word));
        }
    }
    let rest = in_way
        .iter()
        .filter(|open| !ended.iter().any(|(other, _)| other.name == open.name));
    let mut left: Vec<(&Open, Option<Result<Look, String>>)> = rest.map(|open| (*open, None)).collect();
    // Then the issues that are closed; one without a name says enough of a single delivery.
    let unnamed = words.iter().find(|word| word.named.is_none());
    let mut closed: Vec<&Open> = Vec::new();
    if left.len() != 1 || unnamed.is_none() {
        left.retain_mut(|(open, look)| {
            *look = issue_name(&open.name).map(|name| issue(&name));
            let is_closed = matches!(look, Some(Ok(look)) if look.closed);
            if is_closed {
                closed.push(*open);
            }
            !is_closed
        });
    }
    // Then the line without a name, when one delivery remains.
    if let (Some(word), [(open, _)]) = (unnamed, left.as_slice()) {
        ended.push((*open, word));
        left.clear();
    }
    for word in &words {
        let Some((ends, _)) = ended.iter().find(|(_, by)| std::ptr::eq(*by, word)) else {
            // As it was said, with the name it gave.
            let line = match &word.named {
                Some(named) => format!("{named} {}", word.text),
                None => word.text.clone(),
            };
            pass.notes.push(format!(
                "previous (\"{line}\") ended nothing: it names no other delivery that is open."
            ));
            pass.lines.push(unused(ask.delivers, &line));
            continue;
        };
        pass.events
            .push(json!({ "event": "ended", "delivery": ends.name, "word": word.text }));
        pass.lines
            .push(json!({ "kind": "ended", "delivery": ends.name, "for": ask.delivers, "line": word.text }));
    }
    for open in &closed {
        pass.events
            .push(json!({ "event": "ended", "delivery": open.name, "word": "its issue is closed" }));
    }
    if beside.is_none() && !left.is_empty() {
        // All that is still open, also what previous would have ended: a refused request ends nothing.
        let still: Vec<Still> = in_way
            .iter()
            .filter_map(|&open| {
                let by = ended.iter().find(|(other, _)| other.name == open.name);
                let said = by.map(|(_, word)| word.text.as_str());
                let at = left.iter().position(|(other, _)| other.name == open.name);
                let look = at.and_then(|at| left[at].1.as_ref());
                (said.is_some() || at.is_some()).then_some(Still { open, said, look })
            })
            .collect();
        let mut text = refusal(ask.delivers, is_open, in_way.len() > 1, &still, workers, now_ms);
        if !words.is_empty() {
            text.push_str("\nNothing of this request's previous was recorded.");
        }
        return Err(text);
    }
    if !is_open {
        pass.events.push(json!({ "event": "opened", "delivery": ask.delivers }));
        pass.notes.push(format!(
            "With this, {} is your open delivery; another one waits until it has ended. If Reframe tells you that it could \
             not do this, nothing has changed.",
            ask.delivers
        ));
    }
    if let Some(line) = beside {
        if left.is_empty() {
            pass.notes
                .push("beside was not needed: no other delivery was in the way.".into());
            pass.lines.push(unused(ask.delivers, &line));
        } else {
            let kind = if line.starts_with("repair") { "repair" } else { "owner" };
            let gone = |open: &Open| {
                let mut all = ended.iter().map(|(open, _)| *open).chain(closed.iter().copied());
                all.any(|other| other.name == open.name)
            };
            let others = book.open.iter().filter(|open| kind == "repair" && !gone(open));
            let over: Vec<String> = others.map(|open| key(&open.name)).filter(|id| *id != wanted).collect();
            let names: Vec<&str> = left.iter().map(|(open, _)| open.name.as_str()).collect();
            pass.events.push(
                json!({ "event": "exception", "delivery": ask.delivers, "kind": kind, "over": over, "word": line }),
            );
            pass.lines
                .push(json!({ "kind": kind, "delivery": ask.delivers, "for": names.join(", "), "line": line }));
        }
    }
    Ok(pass)
}

/// "2026-12-30 01:12 UTC (3 h ago)".
fn since(at_ms: i64, now_ms: i64) -> String {
    let stamp = crate::audit::utc_stamp(at_ms as f64 / 1000.0);
    format!(
        "{}-{}-{} {}:{} UTC ({} ago)",
        &stamp[..4],
        &stamp[4..6],
        &stamp[6..8],
        &stamp[9..11],
        &stamp[11..13],
        crate::quota::format_duration((now_ms - at_ms) as f64 / 1000.0)
    )
}

const SHOWN_CRITERIA: usize = 10;

fn criteria(left: &[String]) -> String {
    if left.is_empty() {
        return " Its issue has no unticked criterion.".into();
    }
    let shown = left.iter().take(SHOWN_CRITERIA).map(|caption| {
        let short: String = caption.chars().take(120).collect();
        let more = if short.len() < caption.len() { "…" } else { "" };
        format!("\n  - {short}{more}")
    });
    let more = left.len().saturating_sub(SHOWN_CRITERIA);
    let more = if more > 0 {
        format!("\n  - and {more} more")
    } else {
        String::new()
    };
    format!(" Left in its issue:{}{more}", shown.collect::<String>())
}

/// A delivery that is still open after a refusal: what previous said of it, and its issue where it was read.
struct Still<'a> {
    open: &'a Open,
    said: Option<&'a str>,
    look: Option<&'a Result<Look, String>>,
}

/// `several`: more than one was in the way, also when only one is left. The next request looks at all of them again, so
/// the lines to send name theirs.
fn refusal(
    delivers: &str,
    waits: bool,
    several: bool,
    left: &[Still<'_>],
    workers: &dyn Fn(&str) -> String,
    now_ms: i64,
) -> String {
    let mut text = if waits {
        format!("A repair goes first; until it has ended there is no new work for {delivers}.")
    } else {
        format!("One delivery at a time: {delivers} waits until your open one has ended.")
    };
    for Still { open, look, .. } in left {
        text.push_str(&format!(
            "\n{} is open since {}. {}",
            open.name,
            since(open.since, now_ms),
            workers(&key(&open.name))
        ));
        match look {
            Some(Ok(look)) => text.push_str(&criteria(&look.left)),
            Some(Err(why)) => text.push_str(&format!(" Its issue could not be read ({why}), so it counts as open.")),
            None => {}
        }
    }
    let names: Vec<String> = left.iter().map(|still| format!("\"{}\"", still.open.name)).collect();
    let names = names.join(" or ");
    let ended = if !several {
        "If it has ended, ask again with previous: \"released: <version or commit>\" or \"parked: <reason>\"; the user \
         is shown it."
            .to_owned()
    } else {
        let line = |still: &Still<'_>| {
            let said = still.said.unwrap_or("released: <version or commit>");
            format!("\n  {} {said}", still.open.name)
        };
        format!(
            "If {} ended, ask again with this in previous (\"parked: <reason>\" for one that is put aside); the user is \
             shown it:{}",
            if left.len() == 1 { "it has" } else { "all of them have" },
            left.iter().map(line).collect::<String>()
        )
    };
    text.push_str(&format!(
        "\nIf this work is a part of it (a part, a test, an audit fix, also one with an issue of its own), ask again with \
         delivers: {names}.\n{ended}\nOnly if the user asked \
         for both: beside: \"owner: <his words>\". If something already released is broken: beside: \"repair: <the \
         version and what is broken in it>\"."
    ));
    text
}
