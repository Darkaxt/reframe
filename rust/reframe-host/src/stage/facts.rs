use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use super::github::{Gh, Issue};
use super::record::{Pending, Record};
use crate::cli_request;

fn git(dir: &Path, args: &[&str], timeout_ms: u64) -> Option<String> {
    let output = cli_request::run("git", args, Some(dir), Duration::from_millis(timeout_ms), None).ok()?;
    let result = String::from_utf8(output).ok()?.trim().to_owned();
    (!result.is_empty()).then_some(result)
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

pub(super) fn has_newer_commit(entry: &Record) -> bool {
    if entry.branch.is_empty() || entry.commit.is_empty() {
        return false;
    }
    let range = format!("{}..refs/heads/{}", entry.commit, entry.branch);
    git(
        &entry.checkout,
        &["rev-list", "--ancestry-path", "--max-count=1", &range],
        200,
    )
    .is_some()
}

pub(super) fn capture(entry: &Record, repo: &str, pending: &mut Pending) {
    if origin(&entry.checkout).is_some_and(|origin| origin.eq_ignore_ascii_case(repo)) {
        pending.branch = git(&entry.checkout, &["symbolic-ref", "--short", "-q", "HEAD"], 500).unwrap_or_default();
        pending.commit = git(&entry.checkout, &["rev-parse", "HEAD"], 500)
            .filter(|oid| matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or_default();
        // If the checkout changed under us, do not attach the commit to an unverified branch.
        if !pending.branch.is_empty() {
            let branch = format!("refs/heads/{}", pending.branch);
            if git(&entry.checkout, &["rev-parse", "--verify", &branch], 500).as_deref()
                != Some(pending.commit.as_str())
            {
                pending.branch.clear();
            }
        }
    }
}

pub(super) fn collect(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &mut Record,
    profile: &Path,
    thread: &str,
    pending: &Pending,
) -> BTreeMap<String, String> {
    let mut facts = BTreeMap::new();
    entry.branch.clone_from(&pending.branch);
    entry.commit.clone_from(&pending.commit);
    entry.updated_ms = pending.queued_ms;
    entry.reminded = false;
    facts.insert("Updated".into(), updated(pending.queued_ms));
    // The three belong together: an empty value removes the line an earlier commit left.
    if let Some(short) = entry.commit.get(..12) {
        facts.insert("Branch".into(), entry.branch.clone());
        facts.insert("Commit".into(), short.to_owned());
        facts.insert("CI".into(), ci(gh, issue, &entry.commit).unwrap_or_default().into());
    }
    if let Some(verdict) = crate::audit::stage_verdict(profile, &entry.checkout) {
        facts.insert("Audit".into(), verdict);
    }
    if let Some(task) = crate::tasks::stage_task(&profile.join("tasks"), thread, &entry.issue, &entry.url) {
        facts.insert("Scheduled task".into(), task);
    }
    facts
}

fn ci(gh: &impl Gh, issue: &Issue<'_>, commit: &str) -> Option<&'static str> {
    let check = gh
        .json(
            &[
                "api",
                &format!("repos/{}/commits/{commit}/check-runs?per_page=100", issue.repo),
            ],
            None,
        )
        .ok()?;
    let runs = check["check_runs"].as_array().filter(|runs| !runs.is_empty())?;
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
