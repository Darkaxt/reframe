use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use super::github::{Gh, Issue};
use super::record::Record;
use crate::cli_request;

fn git(dir: &Path, args: &[&str], timeout_ms: u64) -> Option<String> {
    let output = cli_request::run("git", args, Some(dir), Duration::from_millis(timeout_ms)).ok()?;
    let result = String::from_utf8(output).ok()?.trim().to_owned();
    (!result.is_empty()).then_some(result)
}

pub(super) fn origin(dir: &Path) -> Option<String> {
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
        95,
    )
    .is_some()
}

pub(super) fn collect(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &mut Record,
    profile: &Path,
    thread: &str,
    now: i64,
) -> BTreeMap<String, String> {
    let mut facts = BTreeMap::new();
    entry.branch.clear();
    entry.commit.clear();
    entry.updated_ms = now;
    entry.reminded = false;
    facts.insert("Updated".into(), crate::audit::utc_stamp(now as f64 / 1000.0));
    if origin(&entry.checkout).is_some_and(|origin| origin.eq_ignore_ascii_case(issue.repo)) {
        let snapshot = git(
            &entry.checkout,
            &["--no-optional-locks", "status", "--porcelain=v2", "--branch", "-uno"],
            500,
        )
        .unwrap_or_default();
        entry.branch = snapshot
            .lines()
            .find_map(|line| line.strip_prefix("# branch.head "))
            .filter(|branch| *branch != "(detached)")
            .unwrap_or_default()
            .into();
        entry.commit = snapshot
            .lines()
            .find_map(|line| line.strip_prefix("# branch.oid "))
            .filter(|oid| oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or_default()
            .into();
        if !entry.branch.is_empty() {
            facts.insert("Branch".into(), entry.branch.clone());
        }
        if let Some(short) = entry.commit.get(..12) {
            facts.insert("Commit".into(), short.to_owned());
            if let Ok(check) = gh.json(
                &[
                    "api",
                    &format!("repos/{}/commits/{}/check-runs?per_page=100", issue.repo, entry.commit),
                ],
                None,
            ) {
                if let Some(runs) = check["check_runs"].as_array().filter(|runs| !runs.is_empty()) {
                    let ci = if runs.iter().any(|run| run["conclusion"] == "failure") {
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
                    };
                    facts.insert("CI".into(), ci.into());
                }
            }
        }
    }
    if let Some(verdict) = crate::audit::stage_verdict(profile, &entry.checkout) {
        facts.insert("Audit".into(), verdict);
    }
    if let Some(task) = crate::tasks::stage_task(&profile.join("tasks"), thread, &entry.issue, &entry.url) {
        facts.insert("Scheduled task".into(), task);
    }
    facts
}
