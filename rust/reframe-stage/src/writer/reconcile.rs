//! Read-only verification of mixed stores from before native registration. Never sends a legacy receipt.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::args::{Args, Status};
use crate::{body, update, Error, Gh, Issue, Pending, Record};

pub(super) fn conflict(pending: &Pending, reason: &str) -> Error {
    Error::Refused(format!(
        "Legacy stage receipt {} is held ({reason}). Compare its exact remote body, comments and status and reconcile it through the original authority; do not replay it blindly.",
        pending.id
    ))
}

pub(crate) fn complete(gh: &impl Gh, entry: &mut Record, pending: &Pending) -> Result<(), Error> {
    verify(gh, entry, pending).map_err(|error| {
        conflict(
            pending,
            &match error {
                Error::Offline => "GitHub is unavailable; original effects cannot be verified".into(),
                Error::Refused(reason) => reason,
            },
        )
    })
}

fn verify(gh: &impl Gh, entry: &mut Record, pending: &Pending) -> Result<(), Error> {
    let reject = |reason: &str| Error::Refused(reason.into());
    if !pending.started || pending.id.len() != 32 || !pending.id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(reject("no trustworthy started receipt"));
    }
    let args: Args =
        serde_json::from_value(pending.arguments.clone()).map_err(|_| reject("invalid queued arguments"))?;
    args.validate()?;
    if !args.updating() {
        return Err(reject("receipt has no intended update"));
    }
    let issue_name = entry.issue.clone();
    let issue = Issue::parse(&issue_name).ok_or_else(|| reject("invalid selected issue"))?;
    let mut permissions = HashMap::new();
    let metadata = update::load_issue(gh, &issue, entry, &mut permissions)?;
    let text = metadata["body"].as_str().ok_or_else(|| reject("missing issue body"))?;
    let prefix = format!("<!-- reframe-stage:{}:update:", pending.id);
    let mut markers = body::current(text).lines().filter_map(|line| {
        let digest = line.strip_prefix(&prefix)?.strip_suffix(" -->")?;
        (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())).then_some(line)
    });
    let Some(marker) = markers.next() else {
        return Err(reject("exact body receipt was not found"));
    };
    if markers.next().is_some() || issue.overwrote(gh, text, &pending.id)? {
        return Err(reject(
            "body edit provenance is ambiguous or conflicts with another edit",
        ));
    }
    let labels = metadata["labels"]
        .as_array()
        .ok_or_else(|| reject("missing issue labels"))?;
    let has = |name| labels.iter().any(|label| label["name"] == name);
    let blocked = has("stage:blocked");
    let active = has("stage:active");
    let open = metadata["state"] == "open";
    let done = metadata["state"] == "closed"
        && !matches!(metadata["state_reason"].as_str(), Some(reason) if reason != "completed");
    let status_matches = match args.status {
        Some(Status::Active) => open && active && !blocked,
        Some(Status::Blocked) => open && blocked && !active,
        Some(Status::Done) => done && !active && !blocked,
        None => true,
    };
    if !status_matches {
        return Err(reject("remote labels or issue state do not match the intended status"));
    }
    let edits = BTreeMap::from([("Update receipt".to_owned(), marker.to_owned())]);
    if args.update_body(text, &edits, blocked, &pending.captions, pending.criteria.as_deref())? != text {
        return Err(reject("body fields or criterion ticks do not match the queued update"));
    }
    let comments = issue.comments(gh)?;
    let comment_prefix = format!("<!-- reframe-stage:{}:", pending.id);
    if let Some(decision) = &args.decision {
        let expected = format!(
            "**Stage decision:** {} — {}\n\n{comment_prefix}decision -->",
            decision.text, decision.reason
        );
        if !has_comment(gh, &issue, &comments, &expected, &mut permissions)? {
            return Err(reject("the exact trusted decision comment is missing"));
        }
    }
    for (criterion, evidence) in &args.met {
        let expected = format!("**Stage evidence ({criterion}):** {evidence}\n\n{comment_prefix}{criterion} -->");
        if !has_comment(gh, &issue, &comments, &expected, &mut permissions)? {
            return Err(reject("an exact trusted evidence comment is missing"));
        }
    }
    let confirmed = update::load_issue(gh, &issue, entry, &mut permissions)?;
    if ["body", "labels", "state", "state_reason"]
        .iter()
        .any(|key| confirmed[*key] != metadata[*key])
    {
        return Err(reject("the issue changed during verification"));
    }
    update::refresh(gh, &issue, entry, &confirmed, &comments, &mut permissions)
}

fn has_comment(
    gh: &impl Gh,
    issue: &Issue<'_>,
    comments: &[Value],
    expected: &str,
    cache: &mut HashMap<String, bool>,
) -> Result<bool, Error> {
    for comment in comments.iter().filter(|comment| comment["body"] == expected) {
        let login = comment["user"]["login"].as_str().unwrap_or_default();
        if issue.has_write_access(gh, login, comment["author_association"].as_str(), cache)? {
            return Ok(true);
        }
    }
    Ok(false)
}
