use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::body;
use super::github::{Gh, Issue};
use super::record::{Pending, Record};
use crate::cli_request;

fn git(dir: &Path, args: &[&str], timeout_ms: u64) -> Option<String> {
    let output = cli_request::run("git", args, Some(dir), Duration::from_millis(timeout_ms), None).ok()?;
    let result = String::from_utf8(output).ok()?.trim().to_owned();
    (!result.is_empty()).then_some(result)
}

fn git_ok(dir: &Path, args: &[&str], timeout_ms: u64) -> bool {
    cli_request::run("git", args, Some(dir), Duration::from_millis(timeout_ms), None).is_ok()
}

pub(super) fn origin(dir: &Path) -> Option<String> {
    if dir.as_os_str().is_empty() {
        return None;
    }
    let url = git(dir, &["remote", "get-url", "origin"], 500)?;
    let path = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))?;
    Some(path.strip_suffix(".git").unwrap_or(path).to_owned())
}

/// The checkout a folder is in: a thread may work in a folder of it.
pub(super) fn root(folder: &Path) -> Option<&Path> {
    folder.ancestors().find(|dir| dir.join(".git").exists())
}

pub(super) fn has_newer_commit(entry: &Record) -> bool {
    has_newer_commit_within(entry, Duration::from_millis(200))
}

/// Starting git alone can take 200 ms, too long for a hook: the branch's own file tells at once whether it moved (a branch
/// that was set back counts too). Git is asked only where that file cannot be read. Both share `timeout`, as the checkout's
/// drive can be slow too; without an answer by then: no.
pub(super) fn has_newer_commit_within(entry: &Record, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let entry = entry.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let newer = if let Some(tip) = branch_tip(&entry) {
            tip != entry.commit
        } else {
            let left = deadline.saturating_duration_since(Instant::now());
            !left.is_zero() && !newer_commit_times(&entry, left).is_empty()
        };
        let _ = tx.send(newer);
    });
    rx.recv_timeout(timeout).unwrap_or(false)
}

/// The commit the stage's branch is at, read from the repository's files (none: a layout only git can read).
pub(super) fn branch_tip(entry: &Record) -> Option<String> {
    // The branch can come from the issue's text: a name git would not take is no path to read.
    if entry.commit.is_empty()
        || !entry.checkout.is_absolute()
        || entry
            .branch
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.contains(['\\', ':']))
    {
        return None;
    }
    let root = root(&entry.checkout)?;
    let dot_git = root.join(".git");
    let own = if dot_git.is_dir() {
        dot_git
    } else {
        let link = std::fs::read_to_string(&dot_git).ok()?;
        root.join(link.trim().strip_prefix("gitdir: ")?)
    };
    let common =
        std::fs::read_to_string(own.join("commondir")).map_or_else(|_| own.clone(), |folder| own.join(folder.trim()));
    let name = format!("refs/heads/{}", entry.branch);
    let oid = if let Ok(text) = std::fs::read_to_string(common.join(&name)) {
        text.trim().to_owned()
    } else {
        BufReader::new(std::fs::File::open(common.join("packed-refs")).ok()?)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| Some(line.strip_suffix(&name)?.strip_suffix(' ')?.to_owned()))?
    };
    (matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())).then_some(oid)
}

/// When the latest commits after the last update were made (seconds since 1970), at most 50.
pub(super) fn newer_commit_times(entry: &Record, timeout: Duration) -> Vec<i64> {
    if entry.branch.is_empty() || entry.commit.is_empty() || entry.checkout.as_os_str().is_empty() {
        return Vec::new();
    }
    let checkout = entry.checkout.clone();
    let range = format!("{}..refs/heads/{}", entry.commit, entry.branch);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let found = git(
            &checkout,
            &["rev-list", "--ancestry-path", "--timestamp", "--max-count=50", &range],
            timeout.as_millis() as u64,
        );
        let _ = tx.send(found);
    });
    let found = rx.recv_timeout(timeout).ok().flatten().unwrap_or_default();
    found
        .lines()
        .filter_map(|line| line.split(' ').next()?.parse().ok())
        .collect()
}

pub(super) fn recover_baseline(entry: &mut Record, repo: &str) {
    let mut branch = None;
    let mut short = None;
    let mut updated_text = None;
    for line in body::current(&entry.body).lines() {
        if let Some((key, value)) = body::key(line) {
            match key {
                "Branch" if !value.is_empty() => branch = Some(value),
                "Commit" if !value.is_empty() => short = Some(value),
                "Updated" if !value.is_empty() => updated_text = Some(value),
                _ => {}
            }
        }
    }
    // Another thread may have updated the stage since this record was written: the issue counts.
    // Only the full commit ID is worth keeping, as the issue has it shortened.
    let known = std::mem::take(&mut entry.commit);
    entry.branch.clear();
    entry.updated_ms = updated_text.and_then(parse_utc_ms).unwrap_or(entry.updated_ms);
    let Some(short) = short else {
        return;
    };
    if short.len() < 7 || !short.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    if !origin(&entry.checkout).is_some_and(|o| o.eq_ignore_ascii_case(repo)) {
        return;
    }
    let spec = format!("{short}^{{commit}}");
    let oid = Some(known)
        .filter(|oid| oid.starts_with(short))
        .or_else(|| git(&entry.checkout, &["rev-parse", "--verify", &spec], 500))
        .filter(|oid| matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()));
    if let Some(oid) = oid {
        entry.branch = branch.unwrap_or_default().to_owned();
        entry.commit = oid;
    }
}

pub(super) fn capture(entry: &Record, repo: &str, pending: &mut Pending) {
    if origin(&entry.checkout).is_some_and(|origin| origin.eq_ignore_ascii_case(repo)) {
        pending.checkout = entry.checkout.clone();
        capture_with(pending, |args| git(&entry.checkout, args, 500));
    }
}

pub(super) fn capture_with(pending: &mut Pending, mut run_git: impl FnMut(&[&str]) -> Option<String>) {
    let valid_oid = |oid: &String| matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit());
    let branch = run_git(&["symbolic-ref", "--short", "-q", "HEAD"]).unwrap_or_default();
    let commit = run_git(&["rev-parse", "HEAD"]).filter(valid_oid).unwrap_or_default();
    // Re-read symbolic HEAD after the commit so branch and commit are one consistent observation:
    // if HEAD switched (even to another branch at the same commit), do not attach the commit to either.
    let branch_after = run_git(&["symbolic-ref", "--short", "-q", "HEAD"]).unwrap_or_default();
    let commit_after = run_git(&["rev-parse", "HEAD"]).filter(valid_oid).unwrap_or_default();
    if !commit.is_empty() && commit == commit_after {
        pending.commit = commit;
        if !branch.is_empty() && branch == branch_after {
            pending.branch = branch;
        }
    }
}

pub(super) fn collect(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &Record,
    profile: &Path,
    thread: &str,
    pending: &Pending,
) -> BTreeMap<String, String> {
    let mut facts = BTreeMap::new();
    facts.insert("Updated".into(), updated(pending.queued_ms));
    let (branch, commit, ci_value) = if let Some(short) = pending.commit.get(..12) {
        (
            pending.branch.clone(),
            short.to_owned(),
            ci(gh, issue, &pending.commit).unwrap_or_default().to_owned(),
        )
    } else {
        (String::new(), String::new(), String::new())
    };
    // Generated facts are replaced together; an empty value removes any stale line.
    facts.insert("Branch".into(), branch);
    facts.insert("Commit".into(), commit);
    facts.insert("CI".into(), ci_value);
    let audit = if pending.commit.is_empty() || pending.checkout.as_os_str().is_empty() {
        String::new()
    } else {
        origin(&pending.checkout)
            .filter(|o| o.eq_ignore_ascii_case(issue.repo))
            .filter(|_| {
                let commit = format!("{}^{{commit}}", pending.commit);
                git(&pending.checkout, &["rev-parse", "--verify", "-q", &commit], 500).as_deref()
                    == Some(pending.commit.as_str())
            })
            .and_then(|_| crate::audit::stage_verdict(profile, &pending.checkout))
            // The folder may have held another repository, or the verdict may be for another line of history or a newer commit.
            .filter(|verdict| {
                let head = verdict.rsplit(' ').next().unwrap_or_default();
                let commit = format!("{head}^{{commit}}");
                !head.is_empty()
                    && head.bytes().all(|b| b.is_ascii_hexdigit())
                    && git(&pending.checkout, &["rev-parse", "--verify", "-q", &commit], 500).is_some_and(|audited| {
                        git_ok(
                            &pending.checkout,
                            &["merge-base", "--is-ancestor", &audited, &pending.commit],
                            500,
                        )
                    })
            })
            .unwrap_or_default()
    };
    facts.insert("Audit".into(), audit);
    let task = crate::tasks::stage_task(&profile.join("tasks"), thread, &entry.issue, &entry.url).unwrap_or_default();
    facts.insert("Scheduled task".into(), task);
    facts
}

fn ci(gh: &impl Gh, issue: &Issue<'_>, commit: &str) -> Option<&'static str> {
    let pages = gh
        .json(
            &[
                "api",
                "--paginate",
                "--slurp",
                &format!("repos/{}/commits/{commit}/check-runs?per_page=100", issue.repo),
            ],
            None,
        )
        .ok()?;
    let runs: Vec<&Value> = pages
        .as_array()?
        .iter()
        .filter_map(|page| page["check_runs"].as_array())
        .flatten()
        .collect();
    if runs.is_empty() {
        return None;
    }
    Some(if runs.iter().any(|run| run["conclusion"] == "failure") {
        "failure"
    } else if runs.iter().any(|run| run["status"] != "completed") {
        "pending"
    } else if runs
        .iter()
        .all(|run| matches!(run["conclusion"].as_str(), Some("success" | "neutral" | "skipped")))
    {
        "success"
    } else {
        "not successful"
    })
}

fn updated(ms: i64) -> String {
    let iso = crate::audit::utc_stamp(ms as f64 / 1000.0);
    format!(
        "{}-{}-{} {}:{} UTC",
        &iso[..4],
        &iso[4..6],
        &iso[6..8],
        &iso[9..11],
        &iso[11..13]
    )
}

fn parse_utc_ms(text: &str) -> Option<i64> {
    let text = text.trim().strip_suffix(" UTC")?;
    let (date, time) = text.split_once(' ')?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hour, minute) = time.split_once(':')?;
    let hour: i64 = hour.parse().ok()?;
    let minute: i64 = minute.parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + hour * 3_600 + minute * 60) * 1_000)
}
