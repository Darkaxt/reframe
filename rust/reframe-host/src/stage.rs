//! Stage tracking uses GitHub issues with a local recall cache and durable outbox.

mod args;
mod body;
mod checkpoint;
mod facts;
mod github;
mod guard;
mod recall;
mod record;
#[cfg(test)]
mod tests;
mod update;

pub(crate) use recall::Recall;

use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use self::args::Args;
use self::github::{Cli, Gh, Issue};
use self::record::{Pending, Record, Writer};
use crate::cli_request::Error;
use crate::tasks::{now_ms, Tasks};

pub(crate) fn tool() -> Value {
    args::schema()
}

pub(crate) fn call(tasks: &Tasks, raw: &Value) -> Result<String, String> {
    let profile = tasks.dir.parent().unwrap_or(&tasks.dir);
    handle(profile, &tasks.session_id, raw, &Cli).map_err(|error| match error {
        Error::Refused(text) => text,
        Error::Offline => "Could not reach GitHub; no update written or queued.".into(),
    })
}

fn storage(error: io::Error) -> Error {
    Error::Refused(format!(
        "Stage cache is busy or unavailable ({error}); retry the request."
    ))
}

fn handle(profile: &Path, id: &str, raw: &Value, gh: &impl Gh) -> Result<String, Error> {
    let dir = record::dir(profile);
    let lock = Writer::wait(&dir).map_err(storage)?;
    let threads = crate::audit::read_threads(profile).map_err(Error::Refused)?;
    let names = named(&threads);
    let _ = drain(&dir, &lock, gh, profile, &names);
    let notice = take_notice(&dir, &lock, id)?;
    let result = handle_locked(profile, id, raw, gh, &lock, &threads);
    match (notice, result) {
        (None, result) => result,
        (Some(notice), Ok(reply)) => Ok(format!("{notice}\n{reply}")),
        (Some(notice), Err(Error::Refused(reply))) => Err(Error::Refused(format!("{notice}\n{reply}"))),
        (Some(notice), Err(Error::Offline)) => Err(Error::Refused(format!(
            "{notice}\nCould not reach GitHub; no update written or queued."
        ))),
    }
}

fn take_notice(dir: &Path, lock: &Writer<'_>, id: &str) -> Result<Option<String>, Error> {
    let Ok(mut entry) = record::read(dir, id) else {
        return Ok(None);
    };
    if entry.last_error.is_empty() {
        return Ok(None);
    }
    let text = std::mem::take(&mut entry.last_error);
    lock.save(id, &entry).map_err(storage)?;
    Ok(Some(format!("Earlier queued update refused: {text}")))
}

fn handle_locked(
    profile: &Path,
    id: &str,
    raw: &Value,
    gh: &impl Gh,
    lock: &Writer<'_>,
    threads: &[Value],
) -> Result<String, Error> {
    let dir = record::dir(profile);
    let args: Args = if raw.is_null() {
        Args::default()
    } else {
        serde_json::from_value(raw.clone())
            .map_err(|_| Error::Refused("Invalid update_stage fields; check the tool schema.".into()))?
    };
    args.validate()?;
    let names = named(threads);
    let mut entry = match record::read(&dir, id) {
        Ok(entry) => entry,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Record::default(),
        Err(e) => return Err(storage(e)),
    };
    let folder = args
        .repository
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| (!entry.checkout.as_os_str().is_empty()).then(|| entry.checkout.clone()))
        .or_else(|| {
            threads
                .iter()
                .find(|t| t["id"] == id)
                .and_then(|t| t["folder"].as_str())
                .map(PathBuf::from)
        })
        .unwrap_or_default();
    let reference = reference(&args, &entry, &folder)?;
    let issue = Issue::parse(&reference).ok_or_else(|| {
        Error::Refused("Name the stage as owner/repo#number or give a number and repository checkout.".into())
    })?;
    if !entry.issue.eq_ignore_ascii_case(&reference) && !entry.pending.is_empty() {
        return Err(Error::Refused(
            "The current stage has pending updates; send them before selecting another stage.".into(),
        ));
    }
    let records = record::all(&dir).map_err(storage)?;
    let owner = owner(&records, &reference);
    if let Some((other, _)) = owner.filter(|(other, _)| other != id) {
        let alive = threads.iter().find(|thread| thread["id"] == other.as_str());
        if !args.take_over && alive.is_some() {
            let name = alive.and_then(|thread| thread["name"].as_str()).unwrap_or(other);
            let mut view = Record::default();
            sync(&mut view, &issue, gh)?;
            if entry.issue.eq_ignore_ascii_case(&reference) {
                entry.open = false;
                lock.save(id, &entry).map_err(storage)?;
            }
            if args.updating() {
                return Err(Error::Refused(format!(
                    "No update written: {name} owns {reference}. Use take_over to claim it.\n{}",
                    recall::render(&view, false)
                )));
            }
            return Ok(format!(
                "{name} owns {reference}. Use take_over to claim it.\n{}",
                recall::render(&view, false)
            ));
        }
    }
    if !entry.issue.eq_ignore_ascii_case(&reference) {
        entry = Record {
            issue: reference.clone(),
            ..Record::default()
        };
    }
    entry.issue.clone_from(&reference);
    entry.checkout = folder;
    let epoch = owner.map_or(0, |(_, rec)| rec.owner_epoch);
    if let Some((_, rec)) = owner.filter(|(other, _)| other != id) {
        if !rec.pending.is_empty() {
            return Err(Error::Refused(
                "The former owner has pending updates; they must be reconciled before handover.".into(),
            ));
        }
    }
    if entry.owner_epoch == 0 || owner.is_some_and(|(other, _)| other != id) {
        entry.owner_epoch = epoch.saturating_add(1);
    }
    let sync_result = sync(&mut entry, &issue, gh);
    match sync_result {
        Ok(()) => {}
        Err(Error::Offline) if args.updating() && owner.is_none_or(|(other, _)| other == id) => {}
        Err(error) => {
            if !entry.open && owner.is_some_and(|(other, _)| other == id) {
                lock.save(id, &entry).map_err(storage)?;
            }
            return Err(error);
        }
    }
    lock.save(id, &entry).map_err(storage)?;
    if let Some((old, rec)) = owner.filter(|(other, _)| other != id) {
        let mut stale = rec.clone();
        stale.open = false;
        lock.save(old, &stale).map_err(storage)?;
    }
    if !args.updating() {
        let note = recall::render(&entry, facts::has_newer_commit(&entry));
        let status = if entry.open { "" } else { "Stage issue is closed.\n" };
        return Ok(format!("{status}{note}"));
    }
    let id_of_update = enqueue(&mut entry, args)?;
    let branch_notice = entry
        .pending
        .last()
        .filter(|item| item.branch.is_empty())
        .map_or("", |_| {
            "\nCould not read the branch; give repository with the checkout folder."
        });
    lock.save(id, &entry).map_err(storage)?;
    let errors = drain(&dir, lock, gh, profile, &names)?;
    let result = record::read(&dir, id).map_err(storage)?;
    let notice = take_notice(&dir, lock, id)?.map_or_else(String::new, |text| format!("\n{text}"));
    if let Some((_, error)) = errors.into_iter().find(|(receipt, _)| *receipt == id_of_update) {
        return Err(Error::Refused(format!("{error}{branch_notice}")));
    }
    if result.pending.iter().any(|request| request.id == id_of_update) {
        Ok(format!(
            "GitHub is offline; update queued for {reference}.{branch_notice}{notice}"
        ))
    } else {
        Ok(format!(
            "Updated {reference}.{branch_notice}{notice}\n{}",
            recall::render(&result, false)
        ))
    }
}

fn reference(args: &Args, entry: &Record, folder: &Path) -> Result<String, Error> {
    let result = match args.issue.as_deref().map(str::trim) {
        Some(text) if text.bytes().all(|b| b.is_ascii_digit()) => facts::origin(folder)
            .map(|origin| format!("{origin}#{text}"))
            .ok_or_else(|| {
                Error::Refused("Give a GitHub repository checkout or a full owner/repo#number reference".into())
            }),
        Some(text) => Ok(text.to_owned()),
        None if !entry.issue.is_empty() => Ok(entry.issue.clone()),
        None => Err(Error::Refused(
            "No stage is selected; give the stage issue first.".into(),
        )),
    }?;
    Ok(result.to_ascii_lowercase())
}

fn owner<'a>(records: &'a [(String, Record)], issue: &str) -> Option<&'a (String, Record)> {
    records
        .iter()
        .filter(|(_, rec)| rec.issue.eq_ignore_ascii_case(issue) && rec.owner_epoch != 0)
        .max_by_key(|(_, rec)| rec.owner_epoch)
}

fn named(threads: &[Value]) -> Vec<&str> {
    threads
        .iter()
        .filter(|thread| thread["named"] != false)
        .filter_map(|thread| thread["name"].as_str())
        .collect()
}

fn sync(entry: &mut Record, issue: &Issue<'_>, gh: &impl Gh) -> Result<(), Error> {
    let metadata = match issue.read(gh) {
        Err(Error::Refused(text)) if text.contains("HTTP 404") || text.contains("HTTP 410") => {
            entry.open = false;
            return Err(Error::Refused(
                "Stage issue no longer exists or is inaccessible.".into(),
            ));
        }
        other => other?,
    };
    if let Err(error) = update::validate_issue(issue, &metadata) {
        entry.open = false;
        return Err(error);
    }
    entry.open = metadata["state"] == "open";
    update::refresh(entry, &metadata, &issue.comments(gh)?);
    Ok(())
}

fn enqueue(entry: &mut Record, args: Args) -> Result<String, Error> {
    let mut entropy = [0u8; 16];
    getrandom::fill(&mut entropy).map_err(|_| Error::Refused("Could not generate an update receipt.".into()))?;
    let id: String = entropy.iter().map(|b| format!("{b:02x}")).collect();
    for old in &mut entry.pending {
        // A newer pending value supersedes a waiting value, not its decisions or evidence.
        for (field, present) in [
            ("next", args.next.is_some()),
            ("remaining", args.remaining.is_some()),
            ("done", args.done.is_some()),
            (
                "waiting_for",
                args.waiting_for.is_some() && old.arguments["status"] != "blocked",
            ),
        ] {
            if let Some(value) = old.arguments.get_mut(field).filter(|_| present) {
                *value = Value::Null;
            }
        }
    }
    entry.pending.retain(|pending| {
        serde_json::from_value::<Args>(pending.arguments.clone()).map_or(true, |args| args.updating())
    });
    let mut pending = Pending {
        id: id.clone(),
        queued_ms: now_ms(),
        arguments: serde_json::to_value(args).map_err(|_| Error::Refused("Cannot encode stage update.".into()))?,
        ..Default::default()
    };
    if let Some(issue) = Issue::parse(&entry.issue) {
        facts::capture(entry, issue.repo, &mut pending);
    }
    entry.pending.push(pending);
    Ok(id)
}

fn drain(
    dir: &Path,
    writer: &Writer<'_>,
    gh: &impl Gh,
    profile: &Path,
    names: &[&str],
) -> Result<Vec<(String, String)>, Error> {
    let mut records = record::all(dir).map_err(storage)?;
    let mut refused = Vec::new();
    while let Some((thread, entry)) = records
        .iter_mut()
        .filter(|(_, e)| !e.pending.is_empty())
        .min_by_key(|(_, e)| e.pending[0].queued_ms)
    {
        let pending = entry.pending[0].clone();
        let mut next = entry.clone();
        let result = send_pending(gh, &mut next, &pending, profile, thread, names);
        match result {
            Ok(()) => *entry = next,
            Err(Error::Offline) => break,
            Err(Error::Refused(text)) => {
                entry.open = next.open;
                if !entry.last_error.is_empty() {
                    entry.last_error.push_str("; ");
                }
                entry.last_error.push_str(&text);
                refused.push((pending.id.clone(), text));
            }
        }
        entry.pending.remove(0);
        writer.save(thread, entry).map_err(storage)?;
    }
    Ok(refused)
}

fn send_pending(
    gh: &impl Gh,
    next: &mut Record,
    pending: &Pending,
    profile: &Path,
    thread: &str,
    names: &[&str],
) -> Result<(), Error> {
    let args: Args = serde_json::from_value(pending.arguments.clone())
        .map_err(|_| Error::Refused("Malformed queued stage update".into()))?;
    if pending.id.is_empty() || !args.updating() {
        return Err(Error::Refused("Malformed queued stage update".into()));
    }
    let reference = next.issue.clone();
    let issue = Issue::parse(&reference).ok_or_else(|| Error::Refused("Malformed queued stage issue".into()))?;
    let facts = facts::collect(gh, &issue, next, profile, thread, pending);
    update::apply(gh, &issue, next, &args, &pending.id, &facts, names)
}

pub(crate) fn flush(profile: &Path) {
    let dir = record::dir(profile);
    if !record::all(&dir).is_ok_and(|records| records.iter().any(|(_, entry)| !entry.pending.is_empty())) {
        return;
    }
    if let (Ok(writer), Ok(threads)) = (Writer::open(&dir), crate::audit::read_threads(profile)) {
        let _ = drain(&dir, &writer, &Cli, profile, &named(&threads));
    }
}
