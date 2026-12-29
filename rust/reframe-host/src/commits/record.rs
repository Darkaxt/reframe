//! `<profile>/commits.jsonl`: one line per commit a thread made, with the thread as it was at that moment.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::thread_facts::{exclusive, replace};

const FILE: &str = "commits.jsonl";
const DAY: i64 = 86_400;
/// Older entries are not read, and go when the file is rewritten.
pub(super) const KEPT_DAYS: i64 = 180;
/// The file is rewritten when its first line is this much too old: once a week, not at each commit.
const SLACK_DAYS: i64 = 7;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Operation {
    #[default]
    Commit,
    Merge,
    Amend,
    CherryPick,
    Rebase,
    Squash,
}

impl Operation {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Operation::Commit => "commit",
            Operation::Merge => "merge",
            Operation::Amend => "amend",
            Operation::CherryPick => "cherry-pick",
            Operation::Rebase => "rebase",
            Operation::Squash => "squash",
        }
    }

    pub(crate) fn is_copy(self) -> bool {
        matches!(self, Operation::CherryPick | Operation::Rebase)
    }

    /// Whether its lines are work done in it: a copy was counted at its source, a squash is what others committed.
    pub(crate) fn is_own_work(self) -> bool {
        matches!(self, Operation::Commit | Operation::Merge | Operation::Amend)
    }
}

/// Added and deleted lines.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Lines(pub u64, pub u64);

impl Lines {
    pub(crate) fn total(self) -> u64 {
        self.0 + self.1
    }

    pub(crate) fn add(&mut self, other: Lines) {
        self.0 += other.0;
        self.1 += other.1;
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Classes {
    pub product: Lines,
    pub tests: Lines,
    pub text: Lines,
    pub version: Lines,
    pub excluded: Lines,
}

impl Classes {
    pub(crate) fn add(&mut self, other: &Classes) {
        self.product.add(other.product);
        self.tests.add(other.tests);
        self.text.add(other.text);
        self.version.add(other.version);
        self.excluded.add(other.excluded);
    }
}

/// A thread whose command may have made the commit, copied when it was made: the thread may be gone when it is read.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Author {
    pub thread: String,
    pub name: String,
    pub role: String,
    /// The thread that opened it.
    pub opener: String,
    /// The manager above it, itself for a manager.
    pub manager: String,
    pub provider: String,
    pub conversation: String,
    /// An inner agent of the thread ran the command.
    pub inner: bool,
    /// Its command names a git operation that makes commits.
    pub named: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Entry {
    /// Unix seconds, from the checkout's log.
    pub time: i64,
    /// The folder the repository's checkouts share.
    pub repository: String,
    pub checkout: String,
    pub branch: Option<String>,
    pub commit: String,
    pub parents: Vec<String>,
    pub operation: Operation,
    /// The commit an amend replaces.
    pub replaces: Option<String>,
    /// The commit a cherry-pick or rebase copies, when the record has it.
    pub source: Option<String>,
    /// The same for the same change on another base (patch.rs).
    pub patch: Option<String>,
    /// One thread made it. Several: each may have, so it is not known. None: a copy of a commit that is not known.
    pub threads: Vec<Author>,
    /// None when git could not tell.
    pub lines: Option<Classes>,
}

impl Entry {
    pub(crate) fn author(&self) -> Option<&Author> {
        match self.threads.as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }
}

fn file(profile: &Path) -> PathBuf {
    profile.join(FILE)
}

/// The record, oldest first. A commit that two hosts wrote down for a thread of theirs each has both, unless only one of
/// them named the operation. None older than its time, though the file may still have it.
pub(crate) fn read(profile: &Path, now: i64) -> io::Result<Vec<Entry>> {
    let bytes = match std::fs::read(file(profile)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut entries: Vec<Entry> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for line in bytes.split(|&b| b == b'\n') {
        let Ok(entry) = serde_json::from_slice::<Entry>(line) else {
            continue;
        };
        if entry.time < now - KEPT_DAYS * DAY {
            continue;
        }
        match at.get(&entry.commit) {
            Some(&first) => merge(&mut entries[first].threads, entry.threads),
            None => {
                at.insert(entry.commit.clone(), entries.len());
                entries.push(entry);
            }
        }
    }
    for entry in &mut entries {
        if entry.threads.iter().filter(|author| author.named).count() == 1 {
            entry.threads.retain(|author| author.named);
        }
    }
    Ok(entries)
}

fn merge(threads: &mut Vec<Author>, more: Vec<Author>) {
    for author in more {
        if !threads.iter().any(|known| known.thread == author.thread) {
            threads.push(author);
        }
    }
}

/// Adds a line with one write, so lines of two hosts never mix. The lock only keeps a rewrite out.
pub(super) fn append(profile: &Path, entry: &Entry, now: i64) -> io::Result<()> {
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    // Without the lock the line is still written whole.
    let _alone = exclusive(profile);
    if _alone.is_ok() {
        let _ = prune(profile, now);
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(file(profile))?
        .write_all(&line)
}

/// Drops the lines past their time once the first one is a week past it. The caller holds the lock.
fn prune(profile: &Path, now: i64) -> io::Result<()> {
    let time = |line: &[u8]| serde_json::from_slice::<Entry>(line).map(|entry| entry.time);
    let mut first = Vec::new();
    match std::fs::File::open(file(profile)) {
        Ok(file) => BufReader::new(file).read_until(b'\n', &mut first)?,
        Err(_) => return Ok(()),
    };
    if first.is_empty() || time(&first).is_ok_and(|time| time >= now - (KEPT_DAYS + SLACK_DAYS) * DAY) {
        return Ok(());
    }
    let bytes = std::fs::read(file(profile))?;
    let kept: Vec<u8> = bytes
        .split_inclusive(|&b| b == b'\n')
        .filter(|line| time(line).is_ok_and(|time| time >= now - KEPT_DAYS * DAY))
        .flatten()
        .copied()
        .collect();
    replace(&file(profile), &kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(commit: &str, thread: &str, time: i64) -> Entry {
        Entry {
            time,
            commit: commit.into(),
            threads: vec![Author {
                thread: thread.into(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn two_hosts_append_whole_lines_and_a_commit_of_both_is_not_known() {
        let profile = super::super::tests::Folder::new();
        std::thread::scope(|scope| {
            for host in ["a", "b"] {
                let profile = &profile.0;
                scope.spawn(move || {
                    for n in 0..40 {
                        append(profile, &entry(&format!("{host}{n}"), host, 1_000), 1_000).unwrap();
                    }
                });
            }
        });
        append(&profile.0, &entry("a0", "b", 1_000), 1_000).unwrap();
        let entries = read(&profile.0, 1_000).unwrap();
        assert_eq!(entries.len(), 80);
        let both = entries.iter().find(|e| e.commit == "a0").unwrap();
        assert_eq!((both.threads.len(), both.author()), (2, None));
        // The other host's thread only ran something there.
        let mut made = entry("a1", "c", 1_000);
        made.threads[0].named = true;
        append(&profile.0, &made, 1_000).unwrap();
        let decided = read(&profile.0, 1_000).unwrap();
        let decided = decided.iter().find(|e| e.commit == "a1").unwrap();
        assert_eq!(decided.threads, made.threads);
        assert!(entries
            .iter()
            .filter(|e| e.commit != "a0")
            .all(|e| e.author().is_some()));
    }

    #[test]
    fn old_entries_are_not_read_and_leave_the_file_once_a_week() {
        let profile = super::super::tests::Folder::new();
        let commits = |now: i64| -> Vec<String> {
            append(&profile.0, &entry(&format!("at{}", now / DAY), "a", now), now).unwrap();
            read(&profile.0, now).unwrap().into_iter().map(|e| e.commit).collect()
        };
        let lines = || std::fs::read_to_string(file(&profile.0)).unwrap().lines().count();
        commits(DAY);
        commits(5 * DAY);
        assert_eq!(commits(181 * DAY), ["at1", "at5", "at181"], "to the day");
        assert_eq!(commits(182 * DAY), ["at5", "at181", "at182"]);
        // Also when nothing is added any more.
        assert_eq!(read(&profile.0, 361 * DAY).unwrap().len(), 2);
        assert!(read(&profile.0, 400 * DAY).unwrap().is_empty());
        assert_eq!(commits(187 * DAY), ["at181", "at182", "at187"]);
        assert_eq!(lines(), 5, "not yet a week over");
        assert_eq!(commits(189 * DAY), ["at181", "at182", "at187", "at189"]);
        assert_eq!(lines(), 4);
    }
}
