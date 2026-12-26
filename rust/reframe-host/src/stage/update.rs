use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::args::{Args, Status};
use super::github::{Gh, Issue};
use super::guard;
use super::record::Record;
use crate::cli_request::Error;

pub(super) fn refresh(entry: &mut Record, metadata: &Value, comments: &[Value]) {
    entry.title = metadata["title"].as_str().unwrap_or_default().into();
    entry.url = metadata["html_url"].as_str().unwrap_or_default().into();
    entry.open = metadata["state"] == "open";
    entry.body = metadata["body"].as_str().unwrap_or_default().into();
    entry.decisions = comments
        .iter()
        .filter(|item| {
            matches!(
                item["author_association"].as_str(),
                Some("OWNER" | "MEMBER" | "COLLABORATOR")
            )
        })
        .filter_map(|item| {
            let text = item["body"].as_str()?.strip_prefix("**Stage decision:** ")?;
            Some(text.split("\n\n<!-- reframe-stage:").next()?.to_owned())
        })
        .collect();
}

pub(super) fn validate_issue(issue: &Issue<'_>, metadata: &Value) -> Result<(), Error> {
    let expected = format!("https://github.com/{}/issues/{}", issue.repo, issue.number);
    if metadata["pull_request"].is_object()
        || !metadata["html_url"]
            .as_str()
            .is_some_and(|url| url.eq_ignore_ascii_case(&expected))
    {
        return Err(Error::Refused(
            "Stage issue moved or no longer identifies a GitHub issue; give the new issue reference".into(),
        ));
    }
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

pub(super) fn apply(
    gh: &impl Gh,
    issue: &Issue<'_>,
    entry: &mut Record,
    args: &Args,
    id: &str,
    facts: &BTreeMap<String, String>,
    names: &[&str],
) -> Result<(), Error> {
    let metadata = issue.read(gh)?;
    validate_issue(issue, &metadata)?;
    let comments = issue.comments(gh)?;
    refresh(entry, &metadata, &comments);
    let marker = format!("<!-- reframe-stage:{id}:");
    if !entry.open {
        if args.status == Some(Status::Done) && entry.body.contains(&format!("{marker}update:")) {
            return Ok(());
        }
        return Err(Error::Refused("Stage issue was closed; no update written".into()));
    }
    args.update_body(&entry.body, facts)?;
    if args.status == Some(Status::Active) {
        verify_active(gh, issue, &metadata)?;
    }
    let mut facts = facts.clone();
    if issue.public(gh)? {
        let public_names: Vec<_> = names
            .iter()
            .copied()
            .filter(|name| {
                ![issue.name, entry.title.as_str(), entry.body.as_str()]
                    .iter()
                    .any(|text| guard::mentions(text, name))
            })
            .collect();
        let names = &public_names;
        for (field, text) in args.fields() {
            guard::check(field, text, names).map_err(Error::Refused)?;
        }
        if let Some(decision) = &args.decision {
            guard::check("decision", &decision.text, names).map_err(Error::Refused)?;
            guard::check("decision.reason", &decision.reason, names).map_err(Error::Refused)?;
        }
        for evidence in args.met.values() {
            guard::check("met", evidence, names).map_err(Error::Refused)?;
        }
        for (field, value) in &mut facts {
            if guard::check(field, value, names).is_err() {
                value.clear();
            }
        }
    }
    entry.body = issue.write_body(gh, id, |old, receipt| {
        let mut edits = facts.clone();
        edits.insert("Update receipt".into(), receipt.to_owned());
        args.update_body(old, &edits)
    })?;
    if let Some(decision) = &args.decision {
        let text = format!("{} — {}", decision.text, decision.reason);
        comment(
            gh,
            issue,
            &comments,
            &format!("**Stage decision:** {text}\n\n{marker}decision -->"),
            &format!("{marker}decision -->"),
        )?;
        if !entry.decisions.last().is_some_and(|last| last == &text) {
            entry.decisions.push(text);
        }
    }
    for (criterion, evidence) in &args.met {
        let receipt = format!("{marker}{criterion} -->");
        comment(
            gh,
            issue,
            &comments,
            &format!("**Stage evidence ({criterion}):** {evidence}\n\n{receipt}"),
            &receipt,
        )?;
    }
    if let Some(status) = args.status {
        set_status(gh, issue, status)?;
        entry.open = status != Status::Done;
    }
    Ok(())
}

fn comment(gh: &impl Gh, issue: &Issue<'_>, comments: &[Value], body: &str, receipt: &str) -> Result<(), Error> {
    if comments
        .iter()
        .any(|c| c["body"].as_str().is_some_and(|text| text.ends_with(receipt)))
    {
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

fn set_status(gh: &impl Gh, issue: &Issue<'_>, status: Status) -> Result<(), Error> {
    let label = match status {
        Status::Active => Some("stage:active"),
        Status::Blocked => Some("stage:blocked"),
        Status::Done => None,
    };
    let metadata = issue.read(gh)?;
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
        let unchecked: Vec<_> = super::body::criteria(metadata["body"].as_str().unwrap_or_default())
            .filter_map(|(id, _, open)| open.then_some(id))
            .collect();
        if !unchecked.is_empty() {
            return Err(Error::Refused(format!(
                "Stage still has unticked criteria: {}",
                unchecked.join(", ")
            )));
        }
        command.extend(["-f".into(), "state=closed".into()]);
    }
    gh.json(&command.iter().map(String::as_str).collect::<Vec<_>>(), None)?;
    Ok(())
}
