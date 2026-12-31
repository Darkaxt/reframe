//! Native stage calls and delivery authorization. Neither a thread ID nor a cached stage is a lease.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::args::Args;
use crate::authority::{self, CommittedOrigin, IdentityObserver, SessionClaim, SessionLease, SessionRegistration};
use crate::{facts, record, Cli, Error, Gh, HostServices, Issue, Pending, Record, Writer};

mod delivery;
mod reconcile;
pub(super) use delivery::{drain_scoped, Refusal};
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct SessionOwner {
    thread: String,
    registration: String,
    issue: String,
    epoch: u64,
    binding: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct SessionOrigin {
    owner: SessionOwner,
    receipt: String,
    generation: u64,
    payload: String,
}

pub(super) struct Session<'a> {
    registration: SessionRegistration,
    lease: &'a SessionLease,
    claim: &'a SessionClaim<'a>,
    observer: &'a dyn IdentityObserver,
    checkout: &'a Path,
}

pub(super) struct Checkout {
    pub folder: std::path::PathBuf,
    pub origin: String,
    location: crate::checkout::Location,
}

impl Checkout {
    pub(super) fn validate_snapshot(&self, snapshot: Option<&crate::checkout::CheckoutSnapshot>) -> Result<(), Error> {
        if let Some(crate::checkout::CheckoutSnapshot::Verified { location, .. }) = snapshot {
            if location.as_ref() != &self.location {
                return Err(denied("queued facts came from a different checkout identity"));
            }
        }
        self.validate()
    }

    pub(super) fn validate(&self) -> Result<(), Error> {
        if crate::checkout::Location::observe(&self.folder).as_ref() != Some(&self.location)
            || !facts::origin(&self.folder).is_some_and(|origin| origin.eq_ignore_ascii_case(&self.origin))
        {
            return Err(denied("the checkout identity or GitHub origin changed during the call"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Scope<'a> {
    Legacy,
    Session(&'a Session<'a>),
    TrustedHost(&'a dyn IdentityObserver),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    Skip,
    Send,
    ReconcileLegacy,
}

fn denied(reason: impl std::fmt::Display) -> Error {
    Error::Refused(format!("Stage writer authority unavailable: {reason}."))
}

pub fn call_session(
    profile: &Path,
    lease: &SessionLease,
    claim: &SessionClaim<'_>,
    observer: &dyn IdentityObserver,
    checkout: &Path,
    raw: &Value,
    host: &dyn HostServices,
) -> Result<String, String> {
    call_session_with_gh(profile, lease, claim, observer, checkout, raw, &Cli, host).map_err(super::call_error)
}

#[allow(clippy::too_many_arguments)]
pub fn call_session_with_gh(
    profile: &Path,
    lease: &SessionLease,
    claim: &SessionClaim<'_>,
    observer: &dyn IdentityObserver,
    checkout: &Path,
    raw: &Value,
    gh: &impl Gh,
    host: &dyn HostServices,
) -> Result<String, Error> {
    let args = super::parse_args(raw)?;
    authority::validate_live_lease_passive(profile, lease, claim, host, observer).map_err(denied)?;
    let dir = record::dir(profile);
    let lock = Writer::wait(&dir).map_err(super::storage)?;
    let registration = authority::validate_claim(profile, &lock, lease, claim, host, observer).map_err(denied)?;
    let threads = host.read_threads(profile).map_err(Error::Refused)?;
    let session = Session {
        registration,
        lease,
        claim,
        observer,
        checkout,
    };
    super::call_locked(
        profile,
        claim.thread_id,
        args,
        gh,
        &lock,
        &threads,
        host,
        Scope::Session(&session),
    )
}

/// The trusted native host may deliver committed receipts without a live client lease.
/// Legacy calls and background flush deliberately cannot use this route without an identity observer.
pub fn flush_committed(profile: &Path, observer: &dyn IdentityObserver, host: &dyn HostServices) -> Result<(), String> {
    flush_committed_with_gh(profile, observer, &Cli, host).map_err(super::call_error)
}

pub fn flush_committed_with_gh(
    profile: &Path,
    observer: &dyn IdentityObserver,
    gh: &impl Gh,
    host: &dyn HostServices,
) -> Result<(), Error> {
    let dir = record::dir(profile);
    if !record::has_pending_marker(&dir) {
        return Ok(());
    }
    let lock = Writer::open(&dir).map_err(super::storage)?;
    let threads = host.read_threads(profile).map_err(Error::Refused)?;
    super::drain_scoped(
        &dir,
        &lock,
        gh,
        profile,
        &super::named(&threads),
        None,
        host,
        Scope::TrustedHost(observer),
    )?;
    Ok(())
}

pub(super) fn check_legacy_caller(lock: &Writer<'_>, thread: &str) -> Result<(), Error> {
    let registered = authority::has_registration(lock, thread).map_err(denied)?;
    let bound = match record::read(lock.dir(), thread) {
        Ok(entry) => entry.session_owner.is_some() || entry.pending.iter().any(|item| item.session_origin.is_some()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(super::storage(error)),
    };
    if registered || bound {
        return Err(denied("this thread requires its original native session lease"));
    }
    Ok(())
}

pub(super) fn check_legacy_transfer(lock: &Writer<'_>, thread: &str, record: &Record) -> Result<(), Error> {
    if authority::has_registration(lock, thread).map_err(denied)?
        || record.session_owner.is_some()
        || record.pending.iter().any(|item| item.session_origin.is_some())
    {
        return Err(denied(
            "this stage has a native owner; use a verified session to take it over",
        ));
    }
    Ok(())
}

impl Session<'_> {
    pub(super) fn validate(&self, profile: &Path, lock: &Writer<'_>, host: &dyn HostServices) -> Result<(), Error> {
        let current =
            authority::validate_claim(profile, lock, self.lease, self.claim, host, self.observer).map_err(denied)?;
        if current != self.registration {
            return Err(denied("session registration changed during the call"));
        }
        Ok(())
    }

    pub(super) fn effective_checkout(&self, args: &Args, entry: &Record) -> Result<Checkout, Error> {
        let folder = args.repository.as_deref().map_or(self.checkout, Path::new);
        if !folder.is_absolute() {
            return Err(denied("give a verified absolute checkout for the selected stage"));
        }
        let target = args.issue.as_deref().map(str::trim);
        let expected = match target {
            Some(issue) if issue.bytes().all(|byte| byte.is_ascii_digit()) => {
                // An explicit repository with a number selects that repository. A bare number cannot silently
                // redirect an existing selection to an unrelated project.
                if args.repository.is_some() {
                    None
                } else {
                    Issue::parse(&entry.issue)
                }
            }
            Some(issue) => Some(Issue::parse(issue).ok_or_else(|| denied("give a valid stage issue reference"))?),
            None => Issue::parse(&entry.issue),
        };
        let origin = facts::origin(folder).ok_or_else(|| denied("cannot verify the checkout's GitHub origin"))?;
        if expected.is_some_and(|issue| !origin.eq_ignore_ascii_case(issue.repo)) {
            return Err(denied("the checkout's GitHub origin does not match the selected stage"));
        }
        let location =
            crate::checkout::Location::observe(folder).ok_or_else(|| denied("cannot verify the checkout identity"))?;
        Ok(Checkout {
            folder: folder.to_path_buf(),
            origin,
            location,
        })
    }

    pub(super) fn check_record(&self, entry: &Record) -> Result<(), Error> {
        if let Some(binding) = &entry.session_owner {
            if !binding.matches(&self.registration.thread_id, entry)
                || binding.registration != self.registration.registration_id
            {
                return Err(denied(
                    "selected stage does not belong to this session registration and owner epoch",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn check_transfer(
        &self,
        profile: &Path,
        lock: &Writer<'_>,
        thread: &str,
        entry: &Record,
        host: &dyn HostServices,
        take_over: bool,
    ) -> Result<(), Error> {
        let roster = host.read_threads(profile).map_err(Error::Refused)?;
        let alive = roster.iter().filter(|item| item["id"] == thread).count();
        if alive > 1 {
            return Err(denied("former owner is ambiguous in the trusted roster"));
        }
        if alive == 1 && !take_over {
            return Err(denied("former owner is present; explicit take_over is required"));
        }
        if alive == 1 && (entry.session_owner.is_some() || authority::has_registration(lock, thread).map_err(denied)?) {
            let former =
                authority::validate_registration(profile, lock, thread, host, self.observer).map_err(denied)?;
            if entry.session_owner.as_ref().is_some_and(|binding| {
                !binding.matches(thread, entry) || binding.registration != former.registration_id
            }) {
                return Err(denied("former owner's stored epoch or registration is not verified"));
            }
        }
        Ok(())
    }

    pub(super) fn check_queue(&self, entry: &Record, records: &[(String, Record)]) -> Result<(), Error> {
        self.check_record(entry)?;
        let thread = &self.registration.thread_id;
        if !entry.pending.is_empty() && !is_current_owner(thread, entry, records) {
            return Err(denied(
                "selected stage is no longer the current owner of its pending receipts",
            ));
        }
        let mut ids = std::collections::BTreeSet::new();
        for pending in &entry.pending {
            let Some(origin) = &pending.session_origin else {
                return Err(reconcile::conflict(
                    pending,
                    "legacy receipt is not a native commitment",
                ));
            };
            if !ids.insert(&pending.id)
                || entry.session_owner.as_ref() != Some(&origin.owner)
                || origin.receipt != pending.id
                || origin.generation == 0
                || origin.generation > self.registration.generation
                || origin.payload != payload(pending)?
            {
                return Err(denied(
                    "pending receipt does not match the live session and selected issue epoch",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn bind(&self, entry: &mut Record) -> Result<(), Error> {
        self.check_record(entry)?;
        if entry.session_owner.is_none() {
            if let Some(pending) = entry.pending.first() {
                return Err(reconcile::conflict(
                    pending,
                    "no native commitment for the selected stage",
                ));
            }
            let mut random = [0u8; 16];
            getrandom::fill(&mut random).map_err(|_| denied("could not generate a stage owner binding"))?;
            entry.session_owner = Some(SessionOwner {
                thread: self.registration.thread_id.clone(),
                registration: self.registration.registration_id.clone(),
                issue: entry.issue.clone(),
                epoch: entry.owner_epoch,
                binding: random.iter().map(|b| format!("{b:02x}")).collect(),
            });
        }
        Ok(())
    }

    pub(super) fn stamp(&self, owner: Option<&SessionOwner>, pending: &mut Pending) -> Result<(), Error> {
        let owner = owner.ok_or_else(|| denied("stage has no verified owner binding"))?;
        pending.session_origin = Some(SessionOrigin {
            owner: owner.clone(),
            receipt: pending.id.clone(),
            generation: self.registration.generation,
            payload: payload(pending)?,
        });
        Ok(())
    }
}

impl SessionOwner {
    fn matches(&self, thread: &str, entry: &Record) -> bool {
        self.thread == thread
            && self.issue == entry.issue
            && self.epoch != 0
            && self.epoch == entry.owner_epoch
            && !self.binding.is_empty()
    }
}

fn payload(pending: &Pending) -> Result<String, Error> {
    let mut copy = pending.clone();
    copy.started = false;
    copy.session_origin = None;
    let bytes = serde_json::to_vec(&copy).map_err(|_| denied("cannot encode the committed receipt"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub(super) fn same_generation(old: &Pending, new: &Pending) -> bool {
    match (&old.session_origin, &new.session_origin) {
        (None, None) => true,
        (Some(old), Some(new)) => old.owner == new.owner && old.generation == new.generation,
        _ => false,
    }
}

pub(super) fn refresh_payload(pending: &mut Pending) -> Result<(), Error> {
    if pending.session_origin.is_some() {
        let digest = payload(pending)?;
        if let Some(origin) = &mut pending.session_origin {
            origin.payload = digest;
        }
    }
    Ok(())
}

pub(super) fn is_current_owner(thread: &str, entry: &Record, records: &[(String, Record)]) -> bool {
    entry.owner_epoch != 0
        && records.iter().all(|(other, candidate)| {
            other == thread
                || !candidate.issue.eq_ignore_ascii_case(&entry.issue)
                || candidate.owner_epoch < entry.owner_epoch
        })
}

impl Scope<'_> {
    fn background_gate(self, lock: &Writer<'_>, thread: &str) -> Result<Option<authority::BackgroundLease>, Error> {
        if matches!(self, Self::TrustedHost(_)) {
            authority::reserve_background_delivery(lock, thread)
                .map(Some)
                .map_err(denied)
        } else {
            Ok(None)
        }
    }

    pub(super) fn delivery(
        self,
        profile: &Path,
        lock: &Writer<'_>,
        thread: &str,
        entry: &Record,
        records: &[(String, Record)],
        host: &dyn HostServices,
    ) -> Result<Delivery, Error> {
        let selected = match self {
            Self::Session(session) if session.registration.thread_id != thread => return Ok(Delivery::Skip),
            Self::Session(session) => Some((session.observer, Some(session))),
            Self::TrustedHost(observer) => Some((observer, None)),
            Self::Legacy => None,
        };
        let pending = &entry.pending[0];
        let registered = authority::has_registration(lock, thread).map_err(denied)?;
        let Some(origin) = &pending.session_origin else {
            if !registered && entry.session_owner.is_none() {
                // A stale legacy queue must not publish after a verified native ownership transfer.
                let displaced = records.iter().any(|(other, candidate)| {
                    other != thread
                        && candidate.session_owner.is_some()
                        && candidate.owner_epoch >= entry.owner_epoch
                        && candidate.issue.eq_ignore_ascii_case(&entry.issue)
                });
                return Ok(if matches!(self, Self::Session(_)) || displaced {
                    Delivery::Skip
                } else {
                    Delivery::Send
                });
            }
            return match self {
                Self::Legacy => Ok(Delivery::Skip),
                Self::TrustedHost(observer) if registered && is_current_owner(thread, entry, records) => {
                    let registration =
                        authority::validate_registration(profile, lock, thread, host, observer).map_err(denied)?;
                    if entry.session_owner.as_ref().is_some_and(|binding| {
                        !binding.matches(thread, entry) || binding.registration != registration.registration_id
                    }) {
                        return Err(reconcile::conflict(
                            pending,
                            "selected issue or current owner binding does not match",
                        ));
                    }
                    Ok(Delivery::ReconcileLegacy)
                }
                _ => Err(reconcile::conflict(
                    pending,
                    "legacy receipt is not a native commitment",
                )),
            };
        };
        let Some((observer, session)) = selected else {
            return Ok(Delivery::Skip);
        };
        if !is_current_owner(thread, entry, records)
            || !origin.owner.matches(thread, entry)
            || entry.session_owner.as_ref() != Some(&origin.owner)
            || origin.receipt != pending.id
            || entry.pending.iter().filter(|item| item.id == pending.id).count() != 1
            || origin.payload != payload(pending)?
        {
            return Err(denied(
                "committed receipt does not match the selected issue and owner epoch",
            ));
        }
        let original = authority::verify_committed_origin(
            profile,
            lock,
            CommittedOrigin {
                thread_id: thread,
                registration_id: &origin.owner.registration,
                origin_generation: origin.generation,
                receipt_id: &origin.receipt,
            },
            host,
            observer,
        )
        .map_err(denied)?;
        if let Some(session) = session {
            session.validate(profile, lock, host)?;
            if original != session.registration {
                return Err(denied("committed receipt originated in a different registration"));
            }
        }
        Ok(Delivery::Send)
    }
}

pub(super) struct MutationGuard<'a, G> {
    pub gh: &'a G,
    pub before_write: &'a dyn Fn() -> Result<(), Error>,
}

impl<G: Gh> Gh for MutationGuard<'_, G> {
    fn request(&self, args: &[&str], checkout: Option<&Path>, input: Option<&Value>) -> Result<Value, Error> {
        // Stage reads, including the read-only edit-history GraphQL query, do not specify a write verb.
        if input.is_some()
            || args
                .windows(2)
                .any(|pair| matches!(pair, ["-X" | "--method", "POST" | "PATCH" | "PUT" | "DELETE"]))
        {
            (self.before_write)()?;
        }
        self.gh.request(args, checkout, input)
    }
}
