//! What is told of the record: the audit brief's table, a manager's line in `thread_facts` and the window's numbers.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

use super::record::{self, Author, Classes, Entry, Lines, Operation};
use crate::size_report::git_with;
use crate::thread_facts::format_number;

const DAYS: i64 = 7;
const DAY: i64 = 86_400;
const NOT_KNOWN: &str = "not known";
const GIT_TIME: Duration = Duration::from_secs(10);

/// Changed lines, added plus deleted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct Code {
    pub product: u64,
    pub tests: u64,
}

impl Code {
    fn add(&mut self, lines: &Classes) {
        self.product += lines.product.total();
        self.tests += lines.tests.total();
    }

    fn told(self) -> String {
        format!(
            "{} lines of code and {} of tests",
            format_number(self.product),
            format_number(self.tests)
        )
    }
}

/// What a manager committed itself, and what its workers and service threads did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct Share {
    pub id: String,
    pub own: Code,
    pub others: Code,
}

/// The managers with code of the last 7 days, their own or their threads'.
pub(super) fn shares(entries: &[Entry], now: i64) -> Vec<Share> {
    let mut shares: Vec<Share> = Vec::new();
    for entry in entries {
        let (Some(author), Some(lines)) = (entry.author(), entry.lines) else {
            continue;
        };
        let own = author.role == "manager";
        let counts = entry.time > now - DAYS * DAY
            && entry.operation.is_own_work()
            && lines.product.total() + lines.tests.total() > 0
            && (own || matches!(author.role.as_str(), "worker" | "service thread"));
        if !counts || author.manager.is_empty() {
            continue;
        }
        let at = shares.iter().position(|s| s.id == author.manager).unwrap_or_else(|| {
            shares.push(Share {
                id: author.manager.clone(),
                ..Share::default()
            });
            shares.len() - 1
        });
        let share = &mut shares[at];
        if own {
            share.own.add(&lines);
        } else {
            share.others.add(&lines);
        }
    }
    shares
}

/// `commits.share { }` for the window.
pub(crate) fn share(profile: &Path, now: i64) -> std::io::Result<Value> {
    Ok(json!({ "managers": shares(&record::read(profile, now)?, now) }))
}

/// A manager's line in the answer of `thread_facts`.
pub(crate) fn line(profile: &Path, manager: &str, now: i64) -> String {
    let entries = match record::read(profile, now) {
        Ok(entries) => entries,
        Err(error) => return format!("[Reframe: the record of commits could not be read ({error}).]"),
    };
    let share = shares(&entries, now).into_iter().find(|s| s.id == manager);
    let share = share.unwrap_or_default();
    format!(
        "[Reframe: committed in the last {DAYS} days, lines added and deleted. By this manager itself: {}. By its workers and \
         service threads: {}.]",
        share.own.told(),
        share.others.told()
    )
}

/// The audit brief's part on who committed what in `base..head`.
pub(crate) fn brief(profile: &Path, repo: &Path, base: &str, head: &str) -> Result<String, String> {
    let range = format!("{base}..{head}");
    let args = ["rev-list", "--reverse", "--topo-order", "--end-of-options", &range];
    let out = git_with(repo, &args, None, Instant::now() + GIT_TIME, |mut out| {
        let mut text = String::new();
        out.read_to_string(&mut text).map(|_| text)
    })?
    .map_err(|e| e.to_string())?;
    let range: Vec<&str> = out.lines().collect();
    let entries = record::read(profile, crate::tasks::now_ms() / 1_000).map_err(|e| e.to_string())?;
    Ok(table(&range, &entries, &format!("{}..{}", short(base), short(head))))
}

fn table(range: &[&str], entries: &[Entry], name: &str) -> String {
    let known: HashMap<&str, &Entry> = entries.iter().map(|e| (e.commit.as_str(), e)).collect();
    let within: HashSet<&str> = range.iter().copied().collect();
    let mut rows = Vec::new();
    let mut totals: Vec<(String, Classes)> = Vec::new();
    let mut unknown = Vec::new();
    for commit in range {
        let mut next = known.get(commit).copied();
        if next.and_then(Entry::author).is_none() {
            unknown.push(short(commit));
        }
        // An amend has only what it changed: the commits it replaced are part of the work too.
        let mut replaced = None;
        let mut seen = HashSet::new();
        while let Some(entry) = next.filter(|e| seen.insert(e.commit.as_str())) {
            rows.push(row(entry, replaced));
            // A copy counts here when the commit it copies does not.
            let twice = entry.source.as_deref().is_some_and(|source| within.contains(source));
            if let Some(lines) = entry.lines.filter(|_| entry.operation != Operation::Squash && !twice) {
                let role = entry.author().map_or(NOT_KNOWN, |a| a.role.as_str());
                match totals.iter_mut().find(|(r, _)| r == role) {
                    Some((_, sum)) => sum.add(&lines),
                    None => totals.push((role.to_owned(), lines)),
                }
            }
            replaced = Some(entry.commit.as_str());
            next = entry.replaces.as_deref().and_then(|c| known.get(c).copied());
        }
    }
    let mut out = format!(
        "Who committed what in {name}, from Reframe's record: the thread whose command made each commit, not who typed its \
         lines. Own lines only, added and deleted: a merge has what differs from git's own merge, an amend what it changed.\n"
    );
    if !rows.is_empty() {
        out.push_str(
            "\n| Commit | Committed by | Operation | Code | Tests | Text | Version | Excluded |\n|---|---|---|---|---|---|---|---|\n",
        );
        for row in &rows {
            out.push_str(row);
        }
        out.push('\n');
    }
    for (role, lines) in &totals {
        out.push_str(&format!(
            "- Total, {role}: code {}, tests {}, text {}, version {}, excluded {}\n",
            told(lines.product),
            told(lines.tests),
            told(lines.text),
            told(lines.version),
            told(lines.excluded)
        ));
    }
    out.push_str(&format!("- Not known: {} of {} commits", unknown.len(), range.len()));
    if !unknown.is_empty() {
        out.push_str(&format!(
            " ({}): made outside Reframe's threads or before the record, or by one of several threads",
            unknown.join(", ")
        ));
    }
    out.push('.');
    out
}

fn row(entry: &Entry, replaced_by: Option<&str>) -> String {
    let who = |a: &Author| {
        let name: String = a.name.replace(['|', '\n', '\r'], " ").chars().take(60).collect();
        let inner = if a.inner { ", an inner agent" } else { "" };
        format!("{name} ({}{inner})", a.role)
    };
    let by = match entry.threads.as_slice() {
        [] => NOT_KNOWN.to_owned(),
        [one] => who(one),
        several => format!(
            "{NOT_KNOWN}: {}",
            several.iter().map(who).collect::<Vec<_>>().join(" or ")
        ),
    };
    let mut operation = entry.operation.label().to_owned();
    if entry.operation.is_copy() {
        let source = entry.source.as_deref().map_or("a commit not in the record", short);
        operation.push_str(&format!(" of {source}"));
    } else if entry.operation == Operation::Squash {
        operation.push_str(", nobody's own work");
    }
    let commit = match replaced_by {
        Some(new) => format!("{}, replaced by {}", short(&entry.commit), short(new)),
        None => short(&entry.commit).to_owned(),
    };
    let lines = match &entry.lines {
        Some(lines) => [lines.product, lines.tests, lines.text, lines.version, lines.excluded]
            .map(told)
            .join(" | "),
        None => "not measured | | | | ".into(),
    };
    format!("| {commit} | {by} | {operation} | {lines} |\n")
}

fn told(lines: Lines) -> String {
    match lines {
        Lines(0, 0) => "0".into(),
        Lines(added, deleted) => format!("+{added} -{deleted}"),
    }
}

fn short(commit: &str) -> &str {
    commit.get(..10).unwrap_or(commit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(commit: char, role: &str, operation: Operation, code: u64) -> Entry {
        Entry {
            time: 100 * DAY,
            commit: commit.to_string().repeat(40),
            operation,
            threads: vec![Author {
                thread: role.into(),
                name: format!("The | {role}"),
                role: role.into(),
                manager: "m".into(),
                ..Author::default()
            }],
            lines: Some(Classes {
                product: Lines(code, 1),
                tests: Lines(2, 0),
                ..Classes::default()
            }),
            ..Entry::default()
        }
    }

    #[test]
    fn the_brief_tells_who_committed_each_part() {
        let id = |c: char| c.to_string().repeat(40);
        let mut amend = entry('b', "manager", Operation::Amend, 5);
        amend.replaces = Some(id('a'));
        let mut copy = entry('c', "worker", Operation::Rebase, 7);
        copy.source = Some(id('9'));
        let mut twice = entry('d', "worker", Operation::CherryPick, 7);
        twice.source = Some(id('c'));
        let mut both = entry('e', "worker", Operation::Commit, 3);
        both.threads.extend(entry('e', "manager", Operation::Commit, 0).threads);
        let entries = [
            entry('a', "worker", Operation::Commit, 100),
            amend,
            copy,
            twice,
            both,
            entry('f', "manager", Operation::Squash, 900),
        ];
        let range: Vec<String> = "bcdef0".chars().map(id).collect();
        let range: Vec<&str> = range.iter().map(String::as_str).collect();
        let text = table(&range, &entries, "x..y");
        for part in [
            "| bbbbbbbbbb | The   manager (manager) | amend | +5 -1 | +2 -0 | 0 | 0 | 0 |",
            "| aaaaaaaaaa, replaced by bbbbbbbbbb | The   worker (worker) | commit | +100 -1 |",
            "| rebase of 9999999999 |",
            "| cherry-pick of cccccccccc |",
            "not known: The   worker (worker) or The   manager (manager)",
            "| squash, nobody's own work |",
            "- Total, manager: code +5 -1, tests +2 -0,",
            "- Total, worker: code +107 -2, tests +4 -0,",
            "- Total, not known: code +3 -1,",
            "- Not known: 2 of 6 commits (eeeeeeeeee, 0000000000):",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        assert!(!text.contains("20 lines"));
    }

    #[test]
    fn every_commit_of_a_long_range_is_named() {
        let range: Vec<String> = (0..130).map(|n| format!("{n:010}{}", "0".repeat(30))).collect();
        let made = |n: usize| Entry {
            commit: range[n].clone(),
            ..entry('0', if n == 99 { "manager" } else { "worker" }, Operation::Commit, 1)
        };
        let entries: Vec<Entry> = (0..100).map(made).collect();
        let range: Vec<&str> = range.iter().map(String::as_str).collect();
        let text = table(&range, &entries, "x..y");
        assert_eq!(text.matches("The   worker (worker) | commit |").count(), 99);
        assert!(
            text.contains("| 0000000099 | The   manager (manager) | commit | +1 -1 |"),
            "{text}"
        );
        let unknown = text.split("- Not known: 30 of 130 commits (").nth(1).unwrap();
        for commit in &range[100..] {
            assert!(unknown.contains(short(commit)), "{commit}");
        }
    }

    #[test]
    fn a_share_is_of_the_last_days_and_of_own_work() {
        let now = 100 * DAY + 5;
        let mut old = entry('1', "manager", Operation::Commit, 50);
        old.time = now - DAYS * DAY;
        let entries = [
            old,
            entry('2', "manager", Operation::Commit, 70),
            entry('3', "manager", Operation::Merge, 1),
            entry('4', "worker", Operation::Commit, 1_000),
            entry('5', "service thread", Operation::Amend, 8),
            entry('6', "worker", Operation::Rebase, 500),
            entry('7', "reviewer", Operation::Commit, 500),
            entry('8', "manager", Operation::Squash, 500),
        ];
        let code = |product, tests| Code { product, tests };
        let expected = Share {
            id: "m".into(),
            own: code(73, 4),
            others: code(1_010, 4),
        };
        assert_eq!(shares(&entries, now), [expected]);

        let profile = super::super::tests::Folder::new();
        for entry in &entries {
            record::append(&profile.0, entry, now).unwrap();
        }
        assert_eq!(
            share(&profile.0, now).unwrap(),
            json!({ "managers": [
                { "id": "m", "own": { "product": 73, "tests": 4 }, "others": { "product": 1010, "tests": 4 } },
            ] })
        );
        let told = line(&profile.0, "m", now);
        assert!(told.contains("itself: 73 lines of code and 4 of tests."), "{told}");
        assert!(
            told.contains("service threads: 1,010 lines of code and 4 of tests."),
            "{told}"
        );
        assert!(line(&profile.0, "x", now).contains("itself: 0 lines"));
    }
}
