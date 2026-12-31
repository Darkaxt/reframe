use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

use super::args::{Args, Status};
use super::github::{is_gone, Gh, Issue};
use super::guard;
use super::record::{ObservedCriterion, Pending, Record};
use crate::cli_request::Error;

pub(super) fn load_issue(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &mut Record,
    perms: &mut HashMap<String, bool>,
) -> Result<Value, Error> {
    let metadata = match issue.read(gh) {
        Err(error) => {
            if is_gone(&error) {
                no_stage(entry);
            }
            return Err(error);
        }
        Ok(metadata) => metadata,
    };
    if let Err(error) = validate_stage_metadata(&metadata) {
        no_stage(entry);
        return Err(error);
    }
    let author = metadata["user"]["login"].as_str().unwrap_or_default();
    let association = metadata["author_association"].as_str();
    if !issue.has_write_access(gh, author, association, perms)? {
        no_stage(entry);
        return Err(Error::Refused(
            "Stage issue author does not have write access to the repository".into(),
        ));
    }
    Ok(metadata)
}

/// GitHub answered that the issue can no longer be used: neither open nor completed.
fn no_stage(entry: &mut Record) {
    (entry.open, entry.closed) = (false, false);
}

fn validate_stage_metadata(metadata: &Value) -> Result<(), Error> {
    if !metadata["labels"]
        .as_array()
        .is_some_and(|labels| labels.iter().any(|label| label["name"] == "stage"))
        || !metadata["milestone"].is_object()
    {
        return Err(Error::Refused(
            "A stage issue must have the stage label and belong to a milestone".into(),
        ));
    }
    Ok(())
}

fn cache_issue(entry: &mut Record, metadata: &Value) {
    entry.title = metadata["title"].as_str().unwrap_or_default().into();
    entry.url = metadata["html_url"].as_str().unwrap_or_default().into();
    entry.open = metadata["state"] == "open";
    let dropped = matches!(metadata["state_reason"].as_str(), Some("not_planned" | "duplicate"));
    entry.closed = metadata["state"] == "closed" && !dropped;
    entry.blocked = metadata["labels"]
        .as_array()
        .is_some_and(|labels| labels.iter().any(|label| label["name"] == "stage:blocked"));
    entry.body = metadata["body"].as_str().unwrap_or_default().into();
}

pub(super) fn refresh(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &mut Record,
    metadata: &Value,
    comments: &[Value],
    perms: &mut HashMap<String, bool>,
) -> Result<(), Error> {
    cache_issue(entry, metadata);
    let mut decisions = Vec::new();
    for item in comments {
        let Some(text) = item["body"]
            .as_str()
            .and_then(|body| body.strip_prefix("**Stage decision:** "))
            .and_then(|body| body.split("\n\n<!-- reframe-stage:").next())
        else {
            continue;
        };
        let login = item["user"]["login"].as_str().unwrap_or_default();
        let assoc = item["author_association"].as_str();
        if issue.has_write_access(gh, login, assoc, perms)? {
            decisions.push(text.to_owned());
        }
    }
    entry.decisions = decisions;
    super::facts::recover_baseline(entry, issue.repo);
    Ok(())
}

pub(super) fn check_privacy(
    issue: &Issue<'_>,
    entry: &Record,
    args: &Args,
    names: &[&str],
) -> Result<Vec<String>, Error> {
    let private_names: Vec<String> = names
        .iter()
        .filter(|name| !name.trim().is_empty())
        .filter(|name| {
            ![issue.name, entry.title.as_str(), entry.body.as_str()]
                .iter()
                .any(|text| guard::mentions(text, name))
        })
        .map(|name| (*name).to_owned())
        .collect();
    let refs: Vec<&str> = private_names.iter().map(String::as_str).collect();
    for (field, text) in args.fields() {
        guard::check(field, text, &refs).map_err(Error::Refused)?;
    }
    if let Some(decision) = &args.decision {
        guard::check("decision", &decision.text, &refs).map_err(Error::Refused)?;
        guard::check("decision.reason", &decision.reason, &refs).map_err(Error::Refused)?;
    }
    for evidence in args.met.values() {
        guard::check("met", evidence, &refs).map_err(Error::Refused)?;
    }
    Ok(private_names)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &mut Record,
    args: &Args,
    pending: &Pending,
    facts: &BTreeMap<String, String>,
    names: &[&str],
    begin: &dyn Fn() -> Result<(), Error>,
) -> Result<(), Error> {
    let mut perms = HashMap::new();
    let metadata = load_issue(gh, issue, entry, &mut perms)?;
    let comments = issue.comments(gh)?;
    refresh(gh, issue, entry, &metadata, &comments, &mut perms)?;
    let is_public = issue.public(gh)?;
    entry.private = Some(!is_public);
    let marker = format!("<!-- reframe-stage:{}:", pending.id);
    let body_already = entry.body.contains(&format!("{marker}update:"));
    let mut written = Vec::new();
    let mut planned = planned_steps(args);
    // Before anything can refuse the update, so that a refusal names what is already there.
    find_posted(gh, issue, &comments, &marker, &mut perms, &mut written, &mut planned)?;
    let mut unverified = None;
    if !entry.open {
        let resume = args.status == Some(Status::Done);
        let receipt = body_already.then_some(pending.id.as_str());
        unverified = closed_body(gh, issue, &entry.body, receipt, resume, &mut written, &mut planned)?;
    }
    let mut facts = facts.clone();
    let mut refusal = None;
    if is_public {
        let mut combined: Vec<&str> = names.to_vec();
        combined.extend(pending.mentioned_threads.iter().map(String::as_str));
        match check_privacy(issue, entry, args, &combined) {
            Err(error) => refusal = Some(refused(error)?),
            Ok(private_names) => {
                let refs: Vec<&str> = private_names.iter().map(String::as_str).collect();
                for (field, value) in &mut facts {
                    if !value.is_empty() && guard::check(field, value, &refs).is_err() {
                        value.clear();
                    }
                }
            }
        }
    }
    if entry.open {
        if refusal.is_none() {
            let mut checked = args
                .update_body(
                    &entry.body,
                    &facts,
                    entry.blocked,
                    &pending.captions,
                    pending.criteria.as_deref(),
                )
                .map(|_| ());
            if checked.is_ok() && args.status == Some(Status::Active) {
                checked = verify_active(gh, issue, &metadata);
            }
            refusal = checked.err().map(refused).transpose()?;
        }
        // An earlier try may have reached GitHub and overwritten an outside edit: a refusal
        // then still goes through `write_body`, which puts that edit back.
        if let Some(text) = refusal.as_ref().filter(|_| !body_already) {
            return Err(wrap_partial(Error::Refused(text.clone()), &written, &planned));
        }
        let blocked = entry.blocked;
        begin()?;
        let landed = Cell::new(false);
        let body = issue.write_body(gh, &pending.id, &landed, |old, receipt| {
            if let Some(text) = &refusal {
                return Err(Error::Refused(text.clone()));
            }
            let mut edits = facts.clone();
            super::facts::recheck(gh, issue, entry, pending, &mut edits);
            edits.insert("Update receipt".into(), receipt.to_owned());
            args.update_body(old, &edits, blocked, &pending.captions, pending.criteria.as_deref())
        });
        entry.body = match body {
            Ok(body) => body,
            Err(error) => {
                let mut text = refused(error)?;
                // What is on GitHub now, whichever step failed.
                if let Ok(now) = load_issue(gh, issue, entry, &mut perms) {
                    cache_issue(entry, &now);
                }
                if let Some(reason) = refusal.filter(|reason| !text.contains(reason.trim_end_matches('.'))) {
                    text = format!("{}. {text}", reason.trim_end_matches('.'));
                }
                if landed.get() {
                    planned.retain(|step| step != "body");
                }
                return Err(outcome(&text, &written, landed.get(), &planned));
            }
        };
        // Use the acknowledged body, not the queued facts. In particular a historical
        // B revision is not a baseline for reminders after the active checkout returns to A.
        super::facts::recover_baseline(entry, issue.repo);
        record_written(&mut written, &mut planned, "body");
    }
    let sent = match refusal {
        Some(text) => Err(Error::Refused(text)),
        None => post_comments(
            gh,
            issue,
            entry,
            args,
            &comments,
            &marker,
            &mut perms,
            &mut written,
            &mut planned,
        )
        .and_then(|()| {
            let Some(status) = args.status else {
                return Ok(());
            };
            set_status(gh, issue, entry, status, pending.criteria.as_deref(), &mut perms)?;
            entry.open = status != Status::Done;
            entry.closed = status == Status::Done;
            entry.blocked = status == Status::Blocked;
            written.append(&mut planned);
            Ok(())
        }),
    };
    match (sent, unverified) {
        (Ok(()), Some(warning)) => Err(outcome(&warning, &written, true, &planned)),
        (Err(Error::Refused(text)), Some(warning)) => {
            Err(outcome(&format!("{warning}. {text}"), &written, true, &planned))
        }
        (sent, _) => sent.map_err(|error| wrap_partial(error, &written, &planned)),
    }
}

/// What a closed issue has of this update, whose `receipt` is given when its body is there.
/// Only a `done` that got that far goes on; the text is a warning to end it with.
fn closed_body(
    gh: &impl Gh,
    issue: &Issue<'_>,
    body: &str,
    receipt: Option<&str>,
    resume: bool,
    written: &mut Vec<String>,
    planned: &mut Vec<String>,
) -> Result<Option<String>, Error> {
    let Some(receipt) = receipt else {
        return Err(if written.is_empty() {
            Error::Refused("Stage issue was closed; no update written".into())
        } else {
            wrap_partial(Error::Refused("Stage issue was closed".into()), written, planned)
        });
    };
    match issue.overwrote(gh, body, receipt) {
        Err(Error::Offline) => Err(Error::Offline),
        Err(Error::Refused(reason)) => {
            let warning = format!(
                "Stage issue was closed and this update may have overwritten another edit; inspect its edit history ({})",
                reason.trim_end_matches('.')
            );
            planned.retain(|step| step != "body");
            if resume {
                Ok(Some(warning))
            } else {
                Err(outcome(&warning, written, true, planned))
            }
        }
        Ok(overwrote) => {
            record_written(written, planned, "body");
            let text = if overwrote {
                "Stage issue was closed after this update overwrote another edit; inspect its edit history"
            } else if resume {
                return Ok(None);
            } else {
                "Stage issue was closed"
            };
            Err(wrap_partial(Error::Refused(text.into()), written, planned))
        }
    }
}

fn planned_steps(args: &Args) -> Vec<String> {
    let mut steps = vec!["body".to_owned()];
    if args.decision.is_some() {
        steps.push("decision".to_owned());
    }
    for criterion in args.met.keys() {
        steps.push(format!("evidence ({criterion})"));
    }
    if let Some(status) = args.status {
        let label = match status {
            Status::Active => "active",
            Status::Blocked => "blocked",
            Status::Done => "done",
        };
        steps.push(format!("status ({label})"));
    }
    steps
}

fn record_written(written: &mut Vec<String>, planned: &mut Vec<String>, step: &str) {
    if let Some(index) = planned.iter().position(|item| item == step) {
        let step = planned.remove(index);
        let at = if step == "body" { 0 } else { written.len() };
        written.insert(at, step);
    }
}

/// Moves the comments of this update that are on the issue already from `planned` to `written`.
fn find_posted(
    gh: &impl Gh,
    issue: &Issue<'_>,
    comments: &[Value],
    marker: &str,
    perms: &mut HashMap<String, bool>,
    written: &mut Vec<String>,
    planned: &mut Vec<String>,
) -> Result<(), Error> {
    for step in planned.clone() {
        let criterion = step
            .strip_prefix("evidence (")
            .and_then(|rest| rest.strip_suffix(')'))
            .or((step == "decision").then_some("decision"));
        let Some(criterion) = criterion else {
            continue;
        };
        if has_trusted_receipt(gh, issue, comments, &format!("{marker}{criterion} -->"), perms)? {
            record_written(written, planned, &step);
        }
    }
    Ok(())
}

/// The reason of a refusal; being offline ends the attempt instead.
fn refused(error: Error) -> Result<String, Error> {
    match error {
        Error::Offline => Err(Error::Offline),
        Error::Refused(text) => Ok(text),
    }
}

fn outcome(text: &str, written: &[String], body_unverified: bool, remaining: &[String]) -> Error {
    let mut text = text.trim_end_matches('.').to_owned();
    if !written.is_empty() {
        text.push_str(&format!(". Written: {}", written.join(", ")));
    }
    if body_unverified {
        text.push_str(". Written but not verified: body");
    }
    let remaining = if remaining.is_empty() {
        "nothing".to_owned()
    } else {
        remaining.join(", ")
    };
    Error::Refused(format!("{text}. Not written: {remaining}."))
}

fn wrap_partial(error: Error, written: &[String], remaining: &[String]) -> Error {
    match error {
        Error::Refused(text) if !written.is_empty() => outcome(&text, written, false, remaining),
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
fn post_comments(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &mut Record,
    args: &Args,
    comments: &[Value],
    marker: &str,
    perms: &mut HashMap<String, bool>,
    written: &mut Vec<String>,
    planned: &mut Vec<String>,
) -> Result<(), Error> {
    if let Some(decision) = &args.decision {
        let text = format!("{} — {}", decision.text, decision.reason);
        let receipt = format!("{marker}decision -->");
        comment(
            gh,
            issue,
            comments,
            &format!("**Stage decision:** {text}\n\n{receipt}"),
            &receipt,
            perms,
        )?;
        record_written(written, planned, "decision");
        if !entry.decisions.last().is_some_and(|last| last == &text) {
            entry.decisions.push(text);
        }
    }
    for (criterion, evidence) in &args.met {
        let receipt = format!("{marker}{criterion} -->");
        comment(
            gh,
            issue,
            comments,
            &format!("**Stage evidence ({criterion}):** {evidence}\n\n{receipt}"),
            &receipt,
            perms,
        )?;
        record_written(written, planned, &format!("evidence ({criterion})"));
    }
    Ok(())
}

fn has_trusted_receipt(
    gh: &impl Gh,
    issue: &Issue<'_>,
    comments: &[Value],
    receipt: &str,
    perms: &mut HashMap<String, bool>,
) -> Result<bool, Error> {
    for item in comments {
        if item["body"].as_str().is_some_and(|text| text.ends_with(receipt)) {
            let login = item["user"]["login"].as_str().unwrap_or_default();
            let assoc = item["author_association"].as_str();
            if issue.has_write_access(gh, login, assoc, perms)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn comment(
    gh: &impl Gh,
    issue: &Issue<'_>,
    comments: &[Value],
    body: &str,
    receipt: &str,
    perms: &mut HashMap<String, bool>,
) -> Result<(), Error> {
    if has_trusted_receipt(gh, issue, comments, receipt, perms)? {
        return Ok(());
    }
    gh.body("POST", &format!("{}/comments", issue.endpoint()), body)?;
    Ok(())
}

fn verify_active(gh: &impl Gh, issue: &Issue<'_>, metadata: &Value) -> Result<(), Error> {
    let milestone = metadata["milestone"]["number"]
        .as_u64()
        .ok_or_else(|| Error::Refused("Missing milestone number".into()))?;
    let path = format!(
        "repos/{}/issues?labels=stage%3Aactive&milestone={milestone}&state=open&per_page=100",
        issue.repo
    );
    let results = gh.json(&["api", "--paginate", "--slurp", &path], None)?;
    for other in results
        .as_array()
        .ok_or_else(|| Error::Refused("Cannot verify milestone active stages".into()))?
        .iter()
        .filter_map(Value::as_array)
        .flatten()
    {
        if other["number"] != metadata["number"] && other.get("pull_request").is_none() {
            return Err(Error::Refused(format!(
                "Milestone already has an active stage: {}",
                other["html_url"].as_str().unwrap_or("unknown issue")
            )));
        }
    }
    Ok(())
}

fn set_status(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &mut Record,
    status: Status,
    expected_criteria: Option<&[ObservedCriterion]>,
    perms: &mut HashMap<String, bool>,
) -> Result<(), Error> {
    let label = match status {
        Status::Active => Some("stage:active"),
        Status::Blocked => Some("stage:blocked"),
        Status::Done => None,
    };
    let metadata = load_issue(gh, issue, entry, perms)?;
    cache_issue(entry, &metadata);
    // Only a repeated `done` goes on with an issue that is closed by now.
    if !entry.open && status != Status::Done {
        return Err(Error::Refused("Stage issue was closed".into()));
    }
    if status == Status::Active {
        verify_active(gh, issue, &metadata)?;
    }
    if status == Status::Blocked {
        let waiting = super::body::current(metadata["body"].as_str().unwrap_or_default())
            .lines()
            .find_map(|line| line.strip_prefix("**Waiting for:**"));
        if waiting.is_none_or(|value| value.trim().is_empty()) {
            return Err(Error::Refused("A blocked stage needs waiting_for".into()));
        }
    }
    let mut labels: BTreeSet<_> = metadata["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["name"].as_str())
        .collect();
    labels.remove("stage:active");
    labels.remove("stage:blocked");
    if let Some(label) = label {
        labels.insert(label);
    }
    let mut command = vec!["api".to_owned(), "-X".into(), "PATCH".into(), issue.endpoint()];
    // gh uses an unvalued array field to explicitly clear it; stage itself is always retained.
    for label in labels {
        command.extend(["-f".into(), format!("labels[]={label}")]);
    }
    if status == Status::Done {
        super::args::verify_done_criteria(
            metadata["body"].as_str().unwrap_or_default(),
            &BTreeSet::new(),
            expected_criteria,
        )?;
        command.extend(["-f".into(), "state=closed".into()]);
    }
    gh.json(&command.iter().map(String::as_str).collect::<Vec<_>>(), None)?;
    Ok(())
}
