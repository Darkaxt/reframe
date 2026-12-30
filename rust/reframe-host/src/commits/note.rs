//! The note a manager gets for code it committed itself.

use super::record::{Entry, Operation};

/// One note stands for a piece of work: until this long without another such commit.
const QUIET_SECONDS: i64 = 86_400;
/// Resolving a merge's conflicts is a manager's work: up to this many own lines.
const RESOLVED_LINES: u64 = 20;
const MAX_FILES: usize = 5;
const MAX_FILE_CHARS: usize = 100;

/// Whether a manager did in this commit what is a worker's part.
fn is_own_code(entry: &Entry) -> bool {
    let Some(lines) = entry
        .lines
        .filter(|_| entry.author().is_some_and(|a| a.role == "manager"))
    else {
        return false;
    };
    let own = lines.product.total() + lines.tests.total();
    match entry.operation {
        Operation::Commit | Operation::Amend => own > 0,
        Operation::Merge => own > RESOLVED_LINES,
        Operation::CherryPick | Operation::Rebase | Operation::Squash => false,
    }
}

/// The thread to tell and its note, when this commit is the first such one of its piece of work. `code`: its files.
pub(super) fn due(before: &[Entry], entry: &Entry, code: &[String]) -> Option<(String, String)> {
    if !is_own_code(entry) {
        return None;
    }
    let author = entry.author()?;
    let goes_on = before.iter().any(|e| {
        e.author().is_some_and(|a| a.thread == author.thread)
            && e.repository == entry.repository
            && e.branch == entry.branch
            && (entry.time - QUIET_SECONDS..=entry.time).contains(&e.time)
            && is_own_code(e)
    });
    (!goes_on).then(|| (author.thread.clone(), text(entry, author.inner, code)))
}

fn text(entry: &Entry, inner: bool, code: &[String]) -> String {
    let lines = entry.lines.unwrap_or_default();
    let mut names: Vec<String> = code
        .iter()
        .take(MAX_FILES)
        .map(|path| {
            let skip = path.chars().count().saturating_sub(MAX_FILE_CHARS);
            path.chars().skip(skip).collect()
        })
        .collect();
    if code.len() > MAX_FILES {
        names.push(format!("{} more", code.len() - MAX_FILES));
    }
    format!(
        "[Reframe: code committed by a manager. {who} committed {commit} to {branch} of {repository}: {product} changed \
         lines of code and {tests} of tests, in {files}.\n\
         The manager skill, \"Check yourself\": before each edit to product code, tests or scripts, is this merging, or is \
         there an `Own work:` line for it? If neither, stop, commit or save what is there, and hand the rest over. If you \
         find out afterwards that you did a worker's part, tell the owner which one and why.\n\
         If you gave the owner the `Own work:` line for this part already, there is nothing to do. Otherwise hand the \
         rest of it over; or, only if one of the skill's two reasons is a fact (the effort ladder ended on this part, or no \
         provider can take it before it is needed), give the owner the line now: `Own work: <part> - <reason> - \
         <evidence>`. Reframe tells this once for a piece of work.]",
        who = if inner { "An inner agent of yours" } else { "You" },
        commit = entry.commit.get(..10).unwrap_or(&entry.commit),
        branch = entry.branch.as_deref().unwrap_or("no branch"),
        repository = entry.repository.rsplit('/').next().unwrap_or_default(),
        product = lines.product.total(),
        tests = lines.tests.total(),
        files = names.join(", "),
    )
}
