//! A checkout's own log (`<git folder>/logs/HEAD`): git adds a line for each move of HEAD.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use super::places::Checkout;
use super::record::Operation;

/// Read from the end, twice as much until the time asked for is reached.
const FIRST_READ: u64 = 64 * 1024;

/// A commit made in the checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Made {
    pub commit: String,
    pub before: String,
    pub time: i64,
    pub operation: Operation,
    pub branch: Option<String>,
    /// Of a rebase: the commit HEAD left for it, whose line has the commits it copied.
    pub left: Option<String>,
}

/// The commits made in the checkout since `since`, oldest first. A checkout that is gone took its log with it: then the log
/// of the branch it was on tells.
pub(super) fn made_since(checkout: &Checkout, branch: Option<&str>, since: i64) -> Vec<Made> {
    if let Ok(text) = tail(&checkout.git.join("logs/HEAD"), since) {
        return parse(&text, checkout.branch(), since);
    }
    let Some(branch) = branch.filter(|_| !checkout.git.exists()) else {
        return Vec::new();
    };
    let log = checkout.common.join("logs/refs/heads").join(branch);
    tail(&log, since)
        .map(|text| parse(&text, Some(branch.to_owned()), since))
        .unwrap_or_default()
}

/// The last lines of the log, at least all since `since`.
fn tail(path: &Path, since: i64) -> io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut length = FIRST_READ;
    loop {
        let from = size.saturating_sub(length);
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.by_ref().take(size - from).read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes);
        // The first line is cut.
        let whole = if from == 0 {
            &*text
        } else {
            text.split_once('\n').map_or("", |(_, rest)| rest)
        };
        let reached = whole.lines().find_map(line).is_some_and(|(_, _, time, _)| time < since);
        if from == 0 || reached {
            return Ok(whole.to_owned());
        }
        length *= 2;
    }
}

/// `<old> <new> <name> <mail> <seconds> <zone>\t<message>`
fn line(text: &str) -> Option<(&str, &str, i64, &str)> {
    let (head, message) = text.split_once('\t').unwrap_or((text, ""));
    let (old, rest) = head.split_once(' ')?;
    let (new, who) = rest.split_once(' ')?;
    let time = who.rsplit(' ').nth(1)?.parse().ok()?;
    Some((old, new, time, message))
}

fn parse(text: &str, mut branch: Option<String>, since: i64) -> Vec<Made> {
    let mut made: Vec<Made> = Vec::new();
    // The copies of a rebase whose start was not come to yet.
    let mut copies = 0;
    for (old, new, time, message) in text.lines().rev().filter_map(line) {
        // Read backwards from the branch the checkout is on now.
        if let Some(moved) = message.strip_prefix("checkout: moving from ") {
            let from = moved.split(" to ").next().unwrap_or_default();
            let detached = from.len() >= 40 && from.bytes().all(|b| b.is_ascii_hexdigit());
            branch = (!detached).then(|| from.to_owned());
        }
        if action(message).is_some_and(|(_, step, _)| step == Some("start")) {
            let from = made.len() - std::mem::take(&mut copies);
            for copy in &mut made[from..] {
                copy.left = Some(old.to_owned());
            }
        }
        if time < since || old == new {
            continue;
        }
        if let Some(operation) = operation(message) {
            copies = if operation == Operation::Rebase { copies + 1 } else { 0 };
            made.push(Made {
                commit: new.to_owned(),
                before: old.to_owned(),
                time,
                operation,
                branch: branch.clone(),
                left: None,
            });
        }
    }
    made.reverse();
    made
}

/// Git's own words of a line: the command, its step and what follows.
fn action(message: &str) -> Option<(&str, Option<&str>, &str)> {
    // The address a pull names has a colon too.
    let (action, rest) = message
        .split_once(": ")
        .or_else(|| Some((message.strip_suffix(':')?, "")))?;
    let step = action
        .strip_suffix(')')
        .and_then(|action| action.rsplit_once('('))
        .map(|(_, step)| step);
    Some((action.split(' ').next()?, step, rest))
}

/// What made the commit; None for a move to one that was there. Only git's own words count, never the commit's message.
fn operation(message: &str) -> Option<Operation> {
    let (action, step, rest) = action(message)?;
    match (action, step) {
        ("commit", Some("merge")) => Some(Operation::Merge),
        ("commit", Some("amend")) => Some(Operation::Amend),
        ("commit", Some("cherry-pick")) => Some(Operation::CherryPick),
        ("commit", Some("rebase")) => Some(Operation::Rebase),
        ("commit" | "revert", _) => Some(Operation::Commit),
        ("cherry-pick", _) if rest.trim() == "fast-forward" => None,
        // A patch from elsewhere is a copy too.
        ("cherry-pick" | "am", _) => Some(Operation::CherryPick),
        ("rebase" | "pull", Some("start" | "finish" | "abort" | "reset" | "skip" | "exec")) => None,
        ("rebase" | "pull", Some("squash" | "fixup")) => Some(Operation::Squash),
        ("rebase", Some("merge")) => Some(Operation::Merge),
        ("rebase" | "pull", Some(_)) => Some(Operation::Rebase),
        ("merge" | "pull", None) if rest.trim_start().starts_with("Merge made by") => Some(Operation::Merge),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_s_own_words_tell_what_made_a_commit() {
        use Operation::*;
        for (message, expected) in [
            ("commit: Merge made by hand", Some(Commit)),
            ("commit (initial): x", Some(Commit)),
            ("commit (merge): x", Some(Merge)),
            ("commit (amend): x", Some(Amend)),
            ("commit (cherry-pick): x", Some(CherryPick)),
            ("revert: Revert \"x\"", Some(Commit)),
            ("merge topic: Merge made by the 'ort' strategy.", Some(Merge)),
            ("merge topic: Fast-forward", None),
            ("pull origin main: Merge made by the 'ort' strategy.", Some(Merge)),
            ("pull origin main: Fast-forward", None),
            (
                "pull https://example.invalid/x: Merge made by the 'ort' strategy.",
                Some(Merge),
            ),
            ("commit:", Some(Commit)),
            ("pull --rebase origin main (pick): x", Some(Rebase)),
            ("cherry-pick: x", Some(CherryPick)),
            ("cherry-pick: fast-forward", None),
            ("rebase (start): checkout main", None),
            ("rebase (pick): x", Some(Rebase)),
            ("rebase (continue): x", Some(Rebase)),
            ("rebase (fixup): x", Some(Squash)),
            ("rebase (finish): returning to refs/heads/topic", None),
            ("reset: moving to HEAD~1", None),
            ("checkout: moving from main to topic", None),
            ("", None),
        ] {
            assert_eq!(operation(message), expected, "{message}");
        }
    }

    #[test]
    fn each_commit_has_the_branch_it_was_made_on() {
        let (a, b, c, d) = ("a".repeat(40), "b".repeat(40), "c".repeat(40), "d".repeat(40));
        let who = "A B <a@example.invalid>";
        let text = format!(
            "{a} {b} {who} 100 +0100\tcommit: old\n{b} {c} {who} 200 +0100\tcommit: one\n\
             {c} {c} {who} 201 +0100\tcheckout: moving from main to topic\n{c} {d} {who} 202 -0500\tcommit: two\n\
             {d} {a} {who} 203 +0100\tcheckout: moving from topic to {a}\n{a} {b} {who} 204 +0100\tcommit: three\n"
        );
        let found = parse(&text, None, 200);
        let short: Vec<_> = found.iter().map(|m| (m.time, m.branch.as_deref())).collect();
        assert_eq!(short, [(200, Some("main")), (202, Some("topic")), (204, None)]);
        assert_eq!((found[1].before.as_str(), found[1].commit.as_str()), (&*c, &*d));
    }

    #[test]
    fn a_rebase_tells_which_commit_it_left() {
        let (a, b, c, d) = ("a".repeat(40), "b".repeat(40), "c".repeat(40), "d".repeat(40));
        let who = "A B <a@example.invalid>";
        // It started before the time asked for: a conflict was resolved since.
        let text = format!(
            "{a} {b} {who} 100 +0100\trebase (start): checkout main\n{b} {c} {who} 200 +0100\trebase (pick): one\n\
             {c} {d} {who} 201 +0100\trebase (continue): two\n{d} {d} {who} 202 +0100\trebase (finish): returning to x\n\
             {d} {a} {who} 203 +0100\tcommit: three\n"
        );
        let left: Vec<_> = parse(&text, None, 200).into_iter().map(|m| m.left).collect();
        assert_eq!(left, [Some(a.clone()), Some(a), None]);
    }
}
