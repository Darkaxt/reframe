//! Which commit a cherry-pick or rebase copied, as far as the record and git tell. Two threads can make the same change,
//! also in repositories that have nothing to do with each other: then it is not known, and nobody gets it.

use std::path::Path;
use std::time::{Duration, Instant};

use super::measure::ask;
use super::places::Checkout;
use super::record::{Entry, Operation};

const BUDGET: Duration = Duration::from_secs(20);
/// What `git cherry-pick -x` writes.
const PICKED: &str = "(cherry picked from commit ";

/// `left`: the commit HEAD left for a rebase (log.rs).
pub(super) fn of<'a>(checkout: &Checkout, copy: &Entry, left: Option<&str>, known: &'a [Entry]) -> Option<&'a Entry> {
    let patch = copy.patch.as_ref()?;
    let git = Git {
        folder: &checkout.common,
        until: Instant::now() + BUDGET,
    };
    // The newest first.
    let mut same: Vec<&Entry> = known
        .iter()
        .rev()
        .filter(|entry| entry.patch.as_ref() == Some(patch) && entry.commit != copy.commit)
        .filter(|entry| entry.repository.eq_ignore_ascii_case(&copy.repository) || git.has(&entry.commit))
        .collect();
    if same.is_empty() {
        return None;
    }
    if let Some(named) = git.picked_from(copy) {
        return same.into_iter().find(|entry| entry.commit == named);
    }
    if let Some(left) = left {
        let in_line: Vec<&Entry> = same.iter().copied().filter(|e| git.leads_to(&e.commit, left)).collect();
        if !in_line.is_empty() {
            same = in_line;
        }
    }
    // One that was amended to another of them is not what was copied.
    let replaced: Vec<&str> = same.iter().filter_map(|entry| entry.replaces.as_deref()).collect();
    same.retain(|entry| !replaced.contains(&entry.commit.as_str()));
    let threads = |entry: &Entry| -> Vec<String> { entry.threads.iter().map(|a| a.thread.clone()).collect() };
    let first = *same.first()?;
    same.iter()
        .all(|entry| threads(entry) == threads(first))
        .then_some(first)
}

struct Git<'a> {
    folder: &'a Path,
    until: Instant,
}

impl Git<'_> {
    /// Whether the repository has the commit: another clone's, fetched.
    fn has(&self, commit: &str) -> bool {
        let commit = format!("{commit}^{{commit}}");
        ask(self.folder, &["cat-file", "-e", &commit], None, self.until).is_ok()
    }

    fn leads_to(&self, commit: &str, tip: &str) -> bool {
        ask(
            self.folder,
            &["merge-base", "--is-ancestor", commit, tip],
            None,
            self.until,
        )
        .is_ok()
    }

    /// The commit a `cherry-pick -x` names, the last one of several.
    fn picked_from(&self, copy: &Entry) -> Option<String> {
        if copy.operation != Operation::CherryPick {
            return None;
        }
        let args = ["show", "-s", "--no-show-signature", "--format=%B", &copy.commit];
        let said = ask(self.folder, &args, None, self.until).ok()?;
        let said = String::from_utf8_lossy(&said);
        let named = |line: &str| Some(line.trim().strip_prefix(PICKED)?.strip_suffix(')')?.to_owned());
        said.lines().rev().find_map(named)
    }
}
