//! Stage tracking uses GitHub issues with a local recall cache and durable outbox.

mod args;
#[cfg(test)]
mod audit_tests;
#[cfg(test)]
mod audit_tests_part2;
pub mod authority;
mod body;
pub mod checkout;
mod checkpoint;
pub mod cli_request;
mod facts;
pub mod github;
mod guard;
pub mod host;
pub mod inspect;
mod look;
mod recall;
pub mod record;
mod reminder;
#[cfg(test)]
mod replay_tests;
#[cfg(test)]
mod tests;
pub mod time;
mod update;
mod writer;

pub use checkpoint::latest as latest_agy_checkpoint;
pub use cli_request::Error;
pub use github::{Cli, Gh, Issue};
pub use host::HostServices;
pub use inspect::{inspect, inspect_all, StageSnapshot};
pub use look::{issue_name, look, repository, Look};
pub use recall::Recall;
pub use record::{ObservedCriterion, Pending, Record, Writer};
pub use time::{now_ms, utc_stamp};
pub use writer::{call_session, call_session_with_gh, flush_committed, flush_committed_with_gh};

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use self::args::{Args, Status};
use self::writer::{drain_scoped, Refusal, Scope, Session};

pub fn tool() -> Value {
    args::schema()
}

pub fn call(profile: &Path, thread: &str, raw: &Value, host: &dyn HostServices) -> Result<String, String> {
    handle(profile, thread, raw, &Cli, host).map_err(call_error)
}

fn call_error(error: Error) -> String {
    match error {
        Error::Refused(text) => text,
        Error::Offline => "Could not reach GitHub; no update written or queued.".into(),
    }
}

fn storage(error: io::Error) -> Error {
    Error::Refused(format!(
        "Stage cache is busy or unavailable ({error}); retry the request."
    ))
}

pub fn handle(profile: &Path, id: &str, raw: &Value, gh: &impl Gh, host: &dyn HostServices) -> Result<String, Error> {
    let args = parse_args(raw)?;
    let dir = record::dir(profile);
    let lock = Writer::wait(&dir).map_err(storage)?;
    writer::check_legacy_caller(&lock, id)?;
    let threads = host.read_threads(profile).map_err(Error::Refused)?;
    call_locked(profile, id, args, gh, &lock, &threads, host, Scope::Legacy)
}

/// Validates request shape for admission without opening a writer or contacting GitHub.
pub fn validate_request(raw: &Value) -> Result<(), String> {
    parse_args(raw).map(|_| ()).map_err(call_error)
}

fn parse_args(raw: &Value) -> Result<Args, Error> {
    let args: Args = if raw.is_null() {
        Args::default()
    } else {
        serde_json::from_value(raw.clone())
            .map_err(|_| Error::Refused("Invalid update_stage fields; check the tool schema.".into()))?
    };
    args.validate()?;
    Ok(args)
}

#[allow(clippy::too_many_arguments)]
fn call_locked(
    profile: &Path,
    id: &str,
    args: Args,
    gh: &impl Gh,
    lock: &Writer<'_>,
    threads: &[Value],
    host: &dyn HostServices,
    scope: Scope<'_>,
) -> Result<String, Error> {
    let dir = lock.dir();
    let checked = if let Scope::Session(session) = scope {
        let records = record::all_strict(dir).map_err(storage)?;
        let checkout = if let Some((_, entry)) = records.iter().find(|(thread, _)| thread == id) {
            session.check_queue(entry, &records)?;
            session.effective_checkout(&args, entry)?
        } else {
            session.effective_checkout(&args, &Record::default())?
        };
        Some(checkout)
    } else {
        None
    };
    let names = named(threads);
    // An updating call validates and queues itself before its own waiting queue is sent.
    let skip = args.updating().then_some(id);
    if matches!(scope, Scope::Legacy) {
        let _ = drain_except(dir, lock, gh, profile, &names, skip, host);
    } else {
        drain_scoped(dir, lock, gh, profile, &names, skip, host, scope)?;
    }
    let notice = take_notice(dir, lock, id)?;
    let result = handle_locked(profile, id, args, gh, lock, threads, host, scope, checked.as_ref());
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

#[allow(clippy::too_many_arguments)]
fn handle_locked(
    profile: &Path,
    id: &str,
    args: Args,
    gh: &impl Gh,
    lock: &Writer<'_>,
    threads: &[Value],
    host: &dyn HostServices,
    scope: Scope<'_>,
    checked: Option<&writer::Checkout>,
) -> Result<String, Error> {
    let dir = lock.dir();
    let session = match scope {
        Scope::Session(session) => Some(session),
        _ => None,
    };
    let names = named(threads);
    let mut entry = match record::read(&dir, id) {
        Ok(entry) => entry,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Record::default(),
        Err(e) => return Err(storage(e)),
    };
    let folder = checked.map_or_else(
        || resolve_folder(&args, &entry, threads, id),
        |checkout| checkout.folder.clone(),
    );
    let changed_checkout = entry.checkout != folder;
    let reference = reference_with_origin(&args, &entry, &folder, checked.map(|checkout| checkout.origin.as_str()))?;
    let issue = Issue::parse(&reference).ok_or_else(|| {
        Error::Refused("Name the stage as owner/repo#number or give a number and repository checkout.".into())
    })?;
    if !entry.issue.eq_ignore_ascii_case(&reference) && !entry.pending.is_empty() {
        return Err(Error::Refused(
            "The current stage has pending updates; send them before selecting another stage.".into(),
        ));
    }
    let records = record::all_strict(dir).map_err(storage)?;
    let owner = owner(&records, &reference);
    if let Some((current, entry)) = owner {
        if !writer::is_current_owner(current, entry, &records) {
            return Err(Error::Refused(
                "Stage has conflicting owners at the same epoch; reconcile the selection first.".into(),
            ));
        }
    }
    if let Some((other, current)) = owner.filter(|(other, _)| other != id) {
        let alive = threads.iter().find(|thread| thread["id"] == other.as_str());
        if !args.take_over && alive.is_some() {
            return read_owned(
                id, &reference, &issue, &folder, &mut entry, &args, other, alive, gh, lock,
            );
        }
        if session.is_none() {
            writer::check_legacy_transfer(lock, other, current)?;
        }
    }
    if let Some(session) = session {
        session.validate(profile, lock, host)?;
        session.check_queue(&entry, &records)?;
    }
    claim_and_sync(
        id, &reference, &issue, folder, &mut entry, &args, owner, gh, lock, &records, session, checked, profile, host,
    )?;
    if !args.updating() {
        let note = recall::render(&entry, facts::has_newer_commit(&entry));
        let status = if entry.open { "" } else { "Stage issue is closed.\n" };
        return Ok(format!("{status}{note}"));
    }
    if let Some(session) = session {
        session.validate(profile, lock, host)?;
    }
    let id_of_update = queue_update(
        profile,
        &mut entry,
        &issue,
        args,
        &names,
        host,
        session,
        changed_checkout,
    )?;
    let branch_notice = branch_notice(entry.pending.last().and_then(facts::captured_head), session.is_some());
    if let Some(checkout) = checked {
        checkout.validate_snapshot(
            entry
                .pending
                .last()
                .and_then(|pending| pending.checkout_snapshot.as_ref()),
        )?;
    }
    if let Some(session) = session {
        session.validate(profile, lock, host)?;
    }
    lock.save(id, &entry).map_err(storage)?;
    let errors = drain_scoped(dir, lock, gh, profile, &names, None, host, scope)?;
    let result = record::read(dir, id).map_err(storage)?;
    let notice = take_notice(dir, lock, id)?.map_or_else(String::new, |text| format!("\n{text}"));
    if let Some(current) = errors.iter().find(|refusal| refusal.update == id_of_update) {
        let earlier: Vec<_> = errors
            .iter()
            .filter(|refusal| refusal.thread == id && refusal.update != id_of_update)
            .map(|refusal| format!("\nEarlier queued update refused: {}", refusal.reason))
            .collect();
        return Err(Error::Refused(format!(
            "{}{branch_notice}{}",
            current.reason,
            earlier.concat()
        )));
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

fn branch_notice(head: Option<&checkout::Head>, session: bool) -> &'static str {
    match head {
        Some(head) if head.reference.is_none() => "\nCheckout is at a detached HEAD; no branch was recorded.",
        Some(head) if !head.branch().is_empty() => "",
        _ if session => "\nCould not read the branch from the session checkout.",
        _ => "\nCould not read the branch; give repository with the checkout folder.",
    }
}

fn resolve_folder(args: &Args, entry: &Record, threads: &[Value], id: &str) -> PathBuf {
    if let Some(repo) = args.repository.as_deref() {
        return PathBuf::from(repo);
    }
    let same_repo = match (
        args.issue.as_deref().map(str::trim).and_then(Issue::parse),
        Issue::parse(&entry.issue),
    ) {
        (Some(next), Some(prev)) => next.repo.eq_ignore_ascii_case(prev.repo),
        _ => true,
    };
    if same_repo && !entry.checkout.as_os_str().is_empty() {
        return entry.checkout.clone();
    }
    threads
        .iter()
        .find(|t| t["id"] == id)
        .and_then(|t| t["folder"].as_str())
        .map(PathBuf::from)
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn read_owned(
    id: &str,
    reference: &str,
    issue: &Issue<'_>,
    folder: &Path,
    entry: &mut Record,
    args: &Args,
    other: &str,
    alive: Option<&Value>,
    gh: &impl Gh,
    lock: &Writer<'_>,
) -> Result<String, Error> {
    let name = alive.and_then(|thread| thread["name"].as_str()).unwrap_or(other);
    let mut view = Record {
        checkout: folder.to_path_buf(),
        ..Record::default()
    };
    sync(&mut view, issue, gh)?;
    if entry.issue.eq_ignore_ascii_case(reference) && entry.session_owner.is_none() && entry.pending.is_empty() {
        entry.owner_epoch = 0;
        entry.open = false;
        lock.save(id, entry).map_err(storage)?;
    }
    let selected = if !entry.issue.is_empty() && !entry.issue.eq_ignore_ascii_case(reference) && entry.owner_epoch != 0
    {
        format!(" Your selected stage remains {}.", entry.issue)
    } else {
        " No stage is selected for this thread.".into()
    };
    let closed = if view.open { "" } else { "Stage issue is closed.\n" };
    let note = recall::render(&view, facts::has_newer_commit(&view));
    if args.updating() {
        return Err(Error::Refused(format!(
            "No update written: {name} owns {reference}. Use take_over with issue to claim it.{selected}\n{closed}{note}"
        )));
    }
    Ok(format!(
        "{name} owns {reference}. Use take_over with issue to claim it.{selected}\n{closed}{note}"
    ))
}

#[allow(clippy::too_many_arguments)]
fn claim_and_sync(
    id: &str,
    reference: &str,
    issue: &Issue<'_>,
    folder: PathBuf,
    entry: &mut Record,
    args: &Args,
    owner: Option<&(String, Record)>,
    gh: &impl Gh,
    lock: &Writer<'_>,
    records: &[(String, Record)],
    session: Option<&Session<'_>>,
    checkout: Option<&writer::Checkout>,
    profile: &Path,
    host: &dyn HostServices,
) -> Result<(), Error> {
    if records.iter().any(|(other, rec)| {
        other != id && rec.issue.eq_ignore_ascii_case(reference) && rec.owner_epoch != 0 && !rec.pending.is_empty()
    }) {
        return Err(Error::Refused(
            "The former owner has pending updates; they must be reconciled before handover.".into(),
        ));
    }
    let previous_issue = entry.issue.clone();
    let previous_epoch = entry.owner_epoch;
    let owns_selection = owner.is_some_and(|(thread, _)| thread == id);
    let bound_selection = owns_selection && entry.session_owner.is_some();
    if !entry.issue.eq_ignore_ascii_case(reference) {
        *entry = Record {
            issue: reference.to_owned(),
            ..Record::default()
        };
    }
    entry.issue = reference.to_owned();
    entry.checkout = folder;
    let epoch = owner.map_or(0, |(_, rec)| rec.owner_epoch);
    if entry.owner_epoch == 0 || !owns_selection {
        entry.owner_epoch = epoch
            .checked_add(1)
            .ok_or_else(|| Error::Refused("Stage owner epoch exhausted.".into()))?;
        entry.session_owner = None;
    }
    let cached = (session.is_some() && bound_selection).then(|| entry.clone());
    match sync(entry, issue, gh) {
        Ok(()) => {}
        Err(Error::Offline) if cached.is_some() => *entry = cached.expect("verified cached selection"),
        Err(Error::Offline) if session.is_none() && args.updating() && owner.is_none_or(|(other, _)| other == id) => {}
        Err(error) => {
            if !entry.open && owns_selection && !matches!(error, Error::Offline) {
                if let Some(session) = session {
                    session.validate(profile, lock, host)?;
                }
                lock.save(id, entry).map_err(storage)?;
            }
            return Err(error);
        }
    }
    if let Some(checkout) = checkout {
        checkout.validate()?;
    }
    if let Some(session) = session {
        session.validate(profile, lock, host)?;
        if let Some((former, record)) = owner.filter(|(former, _)| former != id) {
            session.check_transfer(profile, lock, former, record, host, args.take_over)?;
        }
        session.bind(entry)?;
    }
    // A native transfer saves the higher epoch first. The old owner is already fenced if cleanup is interrupted.
    // Before switching away from any current stage, retire lower epochs so a crash residue cannot become owner again.
    if previous_epoch != 0
        && !previous_issue.eq_ignore_ascii_case(reference)
        && owner_for_switch(records, id, &previous_issue, previous_epoch)
    {
        retire_lower(lock, records, id, &previous_issue, previous_epoch)?;
    }
    if session.is_some() {
        lock.save(id, entry).map_err(storage)?;
        retire_lower(lock, records, id, reference, entry.owner_epoch)?;
    } else {
        retire_lower(lock, records, id, reference, entry.owner_epoch)?;
        lock.save(id, entry).map_err(storage)?;
    }
    Ok(())
}

fn owner_for_switch(records: &[(String, Record)], id: &str, issue: &str, epoch: u64) -> bool {
    owner(records, issue).is_some_and(|(thread, entry)| thread == id && entry.owner_epoch == epoch)
}

fn retire_lower(
    lock: &Writer<'_>,
    records: &[(String, Record)],
    thread: &str,
    issue: &str,
    epoch: u64,
) -> Result<(), Error> {
    for (other, record) in records.iter().filter(|(other, record)| {
        other != thread
            && record.issue.eq_ignore_ascii_case(issue)
            && record.owner_epoch != 0
            && record.owner_epoch < epoch
    }) {
        if !record.pending.is_empty() {
            return Err(Error::Refused(
                "A superseded owner still has pending stage receipts; reconcile them first.".into(),
            ));
        }
        let mut stale = record.clone();
        stale.owner_epoch = 0;
        stale.session_owner = None;
        stale.open = false;
        lock.save(other, &stale).map_err(storage)?;
    }
    Ok(())
}

#[cfg(test)]
fn reference(args: &Args, entry: &Record, folder: &Path) -> Result<String, Error> {
    reference_with_origin(args, entry, folder, None)
}

fn reference_with_origin(
    args: &Args,
    entry: &Record,
    folder: &Path,
    observed_origin: Option<&str>,
) -> Result<String, Error> {
    let result = match args.issue.as_deref().map(str::trim) {
        Some(text) if text.bytes().all(|b| b.is_ascii_digit()) => observed_origin
            .map(str::to_owned)
            .or_else(|| facts::origin(folder))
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
    let mut perms = HashMap::new();
    let metadata = update::load_issue(gh, issue, entry, &mut perms)?;
    let comments = issue.comments(gh)?;
    update::refresh(gh, issue, entry, &metadata, &comments, &mut perms)?;
    if entry.private.is_none() {
        if let Ok(is_public) = issue.public(gh) {
            entry.private = Some(!is_public);
        }
    }
    Ok(())
}

#[cfg(test)]
fn validate_and_queue(
    profile: &Path,
    entry: &mut Record,
    issue: &Issue<'_>,
    args: Args,
    names: &[&str],
    host: &dyn HostServices,
) -> Result<String, Error> {
    queue_update(profile, entry, issue, args, names, host, None, false)
}

#[allow(clippy::too_many_arguments)]
fn queue_update(
    profile: &Path,
    entry: &mut Record,
    issue: &Issue<'_>,
    args: Args,
    names: &[&str],
    host: &dyn HostServices,
    session: Option<&Session<'_>>,
    changed_checkout: bool,
) -> Result<String, Error> {
    let mut entropy = [0u8; 16];
    getrandom::fill(&mut entropy).map_err(|_| Error::Refused("Could not generate an update receipt.".into()))?;
    let id: String = entropy.iter().map(|b| format!("{b:02x}")).collect();
    let mut pending = Pending {
        id: id.clone(),
        queued_ms: now_ms(),
        arguments: serde_json::to_value(&args).map_err(|_| Error::Refused("Cannot encode stage update.".into()))?,
        ..Default::default()
    };
    facts::capture(entry, profile, issue.repo, &mut pending, host);
    let branch = facts::captured_head(&pending).map_or("", checkout::Head::branch);
    pending.mentioned_threads = mentioned(&args, branch, names);
    if let Some(session) = session {
        session.stamp(entry.session_owner.as_ref(), &mut pending)?;
    }
    let mut queue = entry.pending.clone();
    coalesce(&mut queue, &args, &pending, changed_checkout, session.is_some())?;
    let mut projected_body = entry.body.clone();
    let mut projected_blocked = entry.blocked;
    let empty_facts = BTreeMap::new();
    for old in &queue {
        if let Ok(old_args) = serde_json::from_value::<Args>(old.arguments.clone()) {
            // One that no longer applies is reported when it is sent; it does not hold up this one.
            let Ok(body) = old_args.update_body(
                &projected_body,
                &empty_facts,
                projected_blocked,
                &old.captions,
                old.criteria.as_deref(),
            ) else {
                continue;
            };
            projected_body = body;
            if let Some(status) = old_args.status {
                projected_blocked = status == Status::Blocked;
            }
        }
    }
    let captions = met_captions(&projected_body, &args);
    let seen = !entry.url.is_empty() || !entry.body.is_empty();
    let criteria = (args.status == Some(Status::Done) && seen).then(|| observed_criteria(&projected_body));
    let body = args.update_body(
        &projected_body,
        &empty_facts,
        projected_blocked,
        &captions,
        criteria.as_deref(),
    )?;
    args::fits(&body, args::ADDED_WHEN_SENT)?;
    if entry.private != Some(true) {
        update::check_privacy(issue, entry, &args, names)?;
    }
    pending.captions = captions;
    pending.criteria = criteria;
    writer::refresh_payload(&mut pending)?;
    queue.push(pending);
    entry.pending = queue;
    Ok(id)
}

fn coalesce(
    queue: &mut Vec<Pending>,
    args: &Args,
    next: &Pending,
    changed_checkout: bool,
    native: bool,
) -> Result<(), Error> {
    if changed_checkout {
        return Ok(());
    }
    let mut superseded = Vec::new();
    // Only the contiguous same-checkout, same-authority suffix may be superseded.
    for (index, old) in queue.iter_mut().enumerate().rev() {
        use checkout::CheckoutSnapshot::{Unknown, Verified};
        let same_checkout = match (&old.checkout_snapshot, &next.checkout_snapshot) {
            (Some(old @ Verified { .. }), Some(next @ Verified { .. })) => old == next,
            (Some(Unknown) | None, Some(Unknown) | None) => !native,
            _ => false,
        };
        if old.started || !same_checkout || !writer::same_generation(old, next) {
            break;
        }
        if args.status.is_some() {
            if let Some(value) = old.arguments.get_mut("status") {
                *value = Value::Null;
            }
        }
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
        if serde_json::from_value::<Args>(old.arguments.clone()).is_ok_and(|args| !args.updating()) {
            superseded.push(index);
        } else {
            writer::refresh_payload(old)?;
        }
    }
    for index in superseded {
        queue.remove(index);
    }
    Ok(())
}

fn met_captions(markdown: &str, args: &Args) -> BTreeMap<String, String> {
    let mut captions = BTreeMap::new();
    for key in args.met.keys() {
        if let Some((_, caption, _)) = body::criteria(markdown).find(|(id, _, _)| id == key) {
            captions.insert(key.clone(), caption.to_owned());
        }
    }
    captions
}

fn observed_criteria(markdown: &str) -> Vec<ObservedCriterion> {
    body::criteria(markdown)
        .map(|(id, text, open)| ObservedCriterion {
            id,
            text: text.to_owned(),
            ticked: !open,
        })
        .collect()
}

fn mentioned(args: &Args, branch: &str, names: &[&str]) -> Vec<String> {
    let mut texts: Vec<&str> = args.fields().map(|(_, v)| v).collect();
    texts.push(branch);
    if let Some(decision) = &args.decision {
        texts.push(&decision.text);
        texts.push(&decision.reason);
    }
    texts.extend(args.met.values().map(String::as_str));
    names
        .iter()
        .filter(|name| !name.trim().is_empty())
        .filter(|name| texts.iter().any(|text| guard::mentions(text, name)))
        .map(|name| (*name).to_owned())
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn drain_except(
    dir: &Path,
    writer: &Writer<'_>,
    gh: &impl Gh,
    profile: &Path,
    names: &[&str],
    skip_thread: Option<&str>,
    host: &dyn HostServices,
) -> Result<Vec<Refusal>, Error> {
    drain_scoped(dir, writer, gh, profile, names, skip_thread, host, Scope::Legacy)
}

pub fn flush(profile: &Path, host: &dyn HostServices) {
    flush_with_gh(profile, &Cli, host);
}

pub fn flush_with_gh(profile: &Path, gh: &impl Gh, host: &dyn HostServices) {
    let dir = record::dir(profile);
    if !record::has_pending_marker(&dir) {
        return;
    }
    if let (Ok(writer), Ok(threads)) = (Writer::open(&dir), host.read_threads(profile)) {
        if !record::has_pending_marker(&dir) {
            return;
        }
        let _ = drain_except(&dir, &writer, gh, profile, &named(&threads), None, host);
    }
}
