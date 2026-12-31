//! Ordered outbox delivery under the stage writer lock.

use std::cell::{Cell, RefCell};
use std::path::Path;

use super::{payload, reconcile, Delivery, MutationGuard, Scope};
use crate::args::Args;
use crate::authority::BackgroundLease;
use crate::{call_error, facts, record, storage, update, Error, Gh, HostServices, Issue, Pending, Record, Writer};

pub(crate) struct Refusal {
    pub thread: String,
    pub update: String,
    pub reason: String,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn drain_scoped(
    dir: &Path,
    writer: &Writer<'_>,
    gh: &impl Gh,
    profile: &Path,
    names: &[&str],
    skip_thread: Option<&str>,
    host: &dyn HostServices,
    scope: Scope<'_>,
) -> Result<Vec<Refusal>, Error> {
    let mut records = record::all_strict(dir).map_err(storage)?;
    let mut refused = Vec::new();
    loop {
        let mut candidates: Vec<_> = records
            .iter()
            .enumerate()
            .filter(|(_, (thread, entry))| skip_thread != Some(thread.as_str()) && !entry.pending.is_empty())
            .map(|(index, (_, entry))| (entry.pending[0].queued_ms, index))
            .collect();
        candidates.sort_unstable();
        let mut chosen = None;
        for (_, index) in candidates {
            let (thread, entry) = &records[index];
            // Hold the exact lease reservation through send and local completion. Rechecks use the
            // same reservation and never try to acquire their own non-reentrant lock again.
            let gate = scope.background_gate(writer, thread)?;
            if matches!(gate, Some(BackgroundLease::Busy)) {
                continue;
            }
            let action = scope.delivery(profile, writer, thread, entry, &records, host)?;
            if action != Delivery::Skip {
                chosen = Some((index, action, gate));
                break;
            }
        }
        let Some((index, action, _background_lease)) = chosen else {
            break;
        };
        let (thread, entry) = &records[index];
        let thread = thread.clone();
        let pending = entry.pending[0].clone();
        let mut next = entry.clone();
        let mut started = entry.clone();
        started.pending[0].started = true;
        let recheck = || {
            let fresh = record::all_strict(dir).map_err(storage)?;
            let Some((_, current)) = fresh.iter().find(|(id, _)| id == &thread) else {
                return Err(Error::Refused("Stage owner disappeared during delivery.".into()));
            };
            let changed = || Error::Refused("Stage receipt or owner changed during delivery.".into());
            let head = current.pending.first().ok_or_else(changed)?;
            if head.session_origin != pending.session_origin
                || current.owner_epoch != started.owner_epoch
                || current.issue != started.issue
                || payload(head)? != payload(&pending)?
                || scope.delivery(profile, writer, &thread, current, &fresh, host)? != action
            {
                return Err(changed());
            }
            Ok(())
        };
        let authorization = RefCell::new(None);
        let guard = || match recheck() {
            Ok(()) => Ok(()),
            Err(error) => {
                let text = call_error(error);
                authorization.replace(Some(text.clone()));
                Err(Error::Refused(text))
            }
        };
        let began = Cell::new(pending.started);
        let begin = || {
            if !matches!(scope, Scope::Legacy) {
                guard()?;
            }
            if !began.get() {
                if let Err(error) = writer.save(&thread, &started).map_err(storage) {
                    authorization.replace(Some(call_error(error)));
                    return Err(Error::Refused(
                        "Could not durably begin the queued stage receipt.".into(),
                    ));
                }
                began.set(true);
            }
            Ok(())
        };
        let result = match action {
            Delivery::ReconcileLegacy => reconcile::complete(gh, &mut next, &pending),
            Delivery::Send if !matches!(scope, Scope::Legacy) => {
                let authorized = MutationGuard {
                    gh,
                    before_write: &begin,
                };
                send_pending(&authorized, &mut next, &pending, profile, &thread, names, &begin, host)
            }
            Delivery::Send => send_pending(gh, &mut next, &pending, profile, &thread, names, &begin, host),
            Delivery::Skip => unreachable!(),
        };
        if let Some(reason) = authorization.into_inner() {
            return Err(Error::Refused(reason));
        }
        if action == Delivery::ReconcileLegacy {
            // A proof failure is not a delivery refusal: retain the entire mixed queue byte-for-byte.
            result?;
            recheck()?;
            next.pending.remove(0);
            writer.save(&thread, &next).map_err(storage)?;
            records[index].1 = next;
            continue;
        }
        if !matches!(scope, Scope::Legacy) && !matches!(&result, Err(Error::Offline)) {
            recheck()?;
        }
        let (_, entry) = &mut records[index];
        match result {
            Ok(()) => *entry = next,
            Err(Error::Offline) => break,
            Err(Error::Refused(text)) => {
                copy_cache(entry, next);
                if !entry.last_error.is_empty() {
                    entry.last_error.push_str("; ");
                }
                entry.last_error.push_str(&text);
                refused.push(Refusal {
                    thread: thread.clone(),
                    update: pending.id,
                    reason: text,
                });
            }
        }
        entry.pending.remove(0);
        writer.save(&thread, entry).map_err(storage)?;
    }
    if records.iter().all(|(_, entry)| entry.pending.is_empty()) {
        let _ = writer.clear_pending_marker();
    }
    Ok(refused)
}

fn copy_cache(entry: &mut Record, refreshed: Record) {
    entry.title = refreshed.title;
    entry.url = refreshed.url;
    entry.open = refreshed.open;
    entry.closed = refreshed.closed;
    entry.blocked = refreshed.blocked;
    entry.private = refreshed.private;
    entry.body = refreshed.body;
    entry.decisions = refreshed.decisions;
    entry.branch = refreshed.branch;
    entry.commit = refreshed.commit;
    entry.updated_ms = refreshed.updated_ms;
}

#[allow(clippy::too_many_arguments)]
fn send_pending(
    gh: &impl Gh,
    next: &mut Record,
    pending: &Pending,
    profile: &Path,
    thread: &str,
    names: &[&str],
    begin: &dyn Fn() -> Result<(), Error>,
    host: &dyn HostServices,
) -> Result<(), Error> {
    let args: Args = serde_json::from_value(pending.arguments.clone())
        .map_err(|_| Error::Refused("Malformed queued stage update".into()))?;
    if pending.id.is_empty() || !args.updating() {
        return Err(Error::Refused("Malformed queued stage update".into()));
    }
    let reference = next.issue.clone();
    let issue = Issue::parse(&reference).ok_or_else(|| Error::Refused("Malformed queued stage issue".into()))?;
    let facts = facts::collect(gh, &issue, next, profile, thread, pending, host);
    update::apply(gh, &issue, next, &args, pending, &facts, names, begin)
}
