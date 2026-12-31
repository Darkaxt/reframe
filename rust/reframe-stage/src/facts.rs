use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::body;
use super::checkout::{self, Audit, CheckoutSnapshot, Location};
use super::github::{Gh, Issue};
use super::host::HostServices;
use super::record::{Pending, Record};
use crate::cli_request;

fn run_git(dir: &Path, args: &[&str], timeout_ms: u64) -> Result<Vec<u8>, cli_request::Error> {
    let result = cli_request::run("git", args, Some(dir), Duration::from_millis(timeout_ms), None);
    #[cfg(test)]
    if let Err(error) = &result {
        eprintln!(
            "stage fact git {args:?} in {} (budget {timeout_ms} ms): {error:?}",
            dir.display()
        );
    }
    result
}

pub(crate) fn git(dir: &Path, args: &[&str], timeout_ms: u64) -> Option<String> {
    let output = run_git(dir, args, timeout_ms).ok()?;
    let result = String::from_utf8(output).ok()?.trim().to_owned();
    (!result.is_empty()).then_some(result)
}

fn git_ok(dir: &Path, args: &[&str], timeout_ms: u64) -> bool {
    run_git(dir, args, timeout_ms).is_ok()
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

pub(super) fn capture(entry: &Record, profile: &Path, repo: &str, pending: &mut Pending, host: &dyn HostServices) {
    pending.branch.clear();
    pending.commit.clear();
    pending.audit.clear();
    pending.checkout_snapshot =
        Some(capture_checkout(&entry.checkout, profile, repo, host).unwrap_or(CheckoutSnapshot::Unknown));
}

pub(super) fn captured_head(pending: &Pending) -> Option<&checkout::Head> {
    match pending.checkout_snapshot.as_ref()? {
        CheckoutSnapshot::Verified { head, .. } => Some(head),
        CheckoutSnapshot::Unknown => None,
    }
}

fn capture_checkout(path: &Path, profile: &Path, repo: &str, host: &dyn HostServices) -> Option<CheckoutSnapshot> {
    if !path.is_absolute() {
        return None;
    }
    let location = location(path, repo)?;
    let head = checkout::read_head(|args| git(path, args, 500))?;
    let audit = host
        .stage_verdict(profile, path)
        .or_else(|| host.stage_verdict(profile, location.root()))
        .and_then(|text| {
            let (verdict, revision) = text.split_once(" at ")?;
            if !matches!(verdict, "AUTHORIZE" | "BLOCK" | "HOLD")
                || !(7..=64).contains(&revision.len())
                || !revision.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return None;
            }
            let oid = resolve_commit(path, revision)?;
            git_ok(path, &["merge-base", "--is-ancestor", &oid, &head.oid], 500).then(|| Audit {
                verdict: verdict.to_owned(),
                oid,
            })
        });
    if checkout::read_head(|args| git(path, args, 500)).as_ref() != Some(&head)
        || self::location(path, repo).as_ref() != Some(&location)
    {
        return None;
    }
    Some(CheckoutSnapshot::Verified {
        checkout: path.to_owned(),
        location: Box::new(location),
        head,
        audit,
    })
}

fn location(path: &Path, repo: &str) -> Option<Location> {
    if !path.is_absolute() || !origin(path).is_some_and(|origin| origin.eq_ignore_ascii_case(repo)) {
        return None;
    }
    Location::observe(path)
}

fn resolve_commit(path: &Path, revision: &str) -> Option<String> {
    git(
        path,
        &["rev-parse", "--verify", "-q", &format!("{revision}^{{commit}}")],
        500,
    )
    .filter(|text| checkout::oid(text))
}

/// Snapshot facts must verify in their original worktree, never in the current selection.
fn replay_facts(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &Record,
    pending: &Pending,
    known_ci: Option<&str>,
) -> (String, String, String, String) {
    let Some(CheckoutSnapshot::Verified {
        checkout,
        location: original,
        head,
        audit,
    }) = &pending.checkout_snapshot
    else {
        return Default::default();
    };
    let original = original.as_ref();
    if location(checkout, issue.repo).as_ref() != Some(original)
        || !checkout::oid(&head.oid)
        || resolve_commit(checkout, &head.oid).as_ref() != Some(&head.oid)
    {
        return Default::default();
    }
    let Some(current) = checkout::read_head(|args| git(checkout, args, 500)) else {
        return Default::default();
    };
    let historical = current != *head
        || (entry.checkout != *checkout && location(&entry.checkout, issue.repo).as_ref() != Some(original));
    let branch = if historical {
        String::new()
    } else {
        head.branch().to_owned()
    };
    let mut revision = head.oid[..12].to_owned();
    let mut ci = known_ci
        .unwrap_or_else(|| ci(gh, issue, &head.oid).unwrap_or_default())
        .to_owned();
    let audit = audit
        .as_ref()
        .filter(|audit| {
            matches!(audit.verdict.as_str(), "AUTHORIZE" | "BLOCK" | "HOLD")
                && checkout::oid(&audit.oid)
                && resolve_commit(checkout, &audit.oid).as_ref() == Some(&audit.oid)
        })
        .map(|audit| {
            let stale = if historical || audit.oid != head.oid {
                " (stale)"
            } else {
                ""
            };
            format!("{} at {}{stale}", audit.verdict, audit.oid)
        })
        .unwrap_or_default();
    if historical {
        revision.push_str(" (historical)");
        if !ci.is_empty() {
            ci.push_str(&format!(" at {} (historical)", &head.oid[..12]));
        }
    }
    if location(checkout, issue.repo).as_ref() != Some(original)
        || checkout::read_head(|args| git(checkout, args, 500)).as_ref() != Some(&current)
    {
        return Default::default();
    }
    (branch, revision, ci, audit)
}

pub(super) fn collect(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &Record,
    profile: &Path,
    thread: &str,
    pending: &Pending,
    host: &dyn HostServices,
) -> BTreeMap<String, String> {
    let mut facts = BTreeMap::new();
    facts.insert("Updated".into(), updated(pending.queued_ms));
    let (branch, commit, ci_value, audit) = replay_facts(gh, issue, entry, pending, None);
    // Generated facts are replaced together; an empty value removes any stale line.
    facts.insert("Branch".into(), branch);
    facts.insert("Commit".into(), commit);
    facts.insert("CI".into(), ci_value);
    facts.insert("Audit".into(), audit);
    let task = host
        .stage_task(profile, thread, &entry.issue, &entry.url)
        .unwrap_or_default();
    facts.insert("Scheduled task".into(), task);
    facts
}

/// Recheck after the issue reads, immediately before generating the PATCH body.
pub(super) fn recheck(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &Record,
    pending: &Pending,
    facts: &mut BTreeMap<String, String>,
) {
    if !["Branch", "Commit", "CI", "Audit"]
        .iter()
        .any(|key| facts.get(*key).is_some_and(|text| !text.is_empty()))
    {
        return;
    }
    let previous_ci = facts.get("CI").map(String::as_str).unwrap_or_default();
    let (branch, commit, ci, audit) = replay_facts(
        gh,
        issue,
        entry,
        pending,
        Some(previous_ci.split(" at ").next().unwrap_or_default()),
    );
    for (field, verified) in [("Branch", branch), ("Commit", commit), ("CI", ci), ("Audit", audit)] {
        if let Some(previous) = facts.get_mut(field) {
            if *previous != verified {
                previous.clear();
            }
        }
    }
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
    let iso = crate::time::utc_stamp(ms as f64 / 1000.0);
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
