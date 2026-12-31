//! Session writer authority for stage tracking (CORE1 writer boundary).
//!
//! Enforces one authoritative original Reframe profile per thread binding under
//! `record::Writer`, separate from stage issue selection (`record::Record`),
//! stored in `<profile>/stages/authority/`.
//!
//! `writer` applies this registration proof to the selected issue and committed outbox receipts.

use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host::HostServices;
use crate::record::{self, Writer};

const AUTHORITY_DIR: &str = "authority";
const SESSIONS_DIR: &str = "agent-sessions";

/// Stable filesystem identity mirroring `rust/reframe-agent/src/worktree/git/identity.rs`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct FileIdentity {
    pub canonical_path: PathBuf,
    pub volume_serial: u32,
    pub file_index_high: u32,
    pub file_index_low: u32,
    pub file_attributes: u32,
    pub is_reparse_point: bool,
}

impl FileIdentity {
    pub fn same_object(&self, other: &Self) -> bool {
        self.volume_serial == other.volume_serial
            && self.file_index_high == other.file_index_high
            && self.file_index_low == other.file_index_low
    }

    fn validate_shape(&self, kind: &'static str) -> Result<(), AuthorityError> {
        if self.is_reparse_point {
            return Err(AuthorityError::RedirectedPath {
                kind,
                path: self.canonical_path.clone(),
            });
        }
        if self.canonical_path.as_os_str().is_empty() || !self.canonical_path.is_absolute() {
            return Err(AuthorityError::InvalidIdentity {
                kind,
                reason: "path must be absolute",
            });
        }
        if self.volume_serial == 0 && self.file_index_high == 0 && self.file_index_low == 0 {
            return Err(AuthorityError::InvalidIdentity {
                kind,
                reason: "identity is zeroed",
            });
        }
        Ok(())
    }

    fn matches(&self, observed: &Self, kind: &'static str) -> Result<(), AuthorityError> {
        observed.validate_shape(kind)?;
        if self.canonical_path != observed.canonical_path {
            return Err(AuthorityError::IdentityMismatch {
                kind,
                reason: "canonical path changed",
            });
        }
        if !self.same_object(observed) {
            return Err(AuthorityError::IdentityMismatch {
                kind,
                reason: "file copied or replaced",
            });
        }
        Ok(())
    }
}

/// Narrow injected filesystem identity observer supplied by trusted Rust callers.
pub trait IdentityObserver {
    fn observe(&self, path: &Path) -> Result<FileIdentity, String>;
}

/// Provenance of a session history presented for initial host registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryOrigin {
    FreshlyCreated,
    Forked,
    Imported,
    Resumed,
    AdoptedFromPath,
    SuppliedId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseHolder {
    Host,
    Recovery,
}

/// Caller's actual open trusted Rust session identity (never raw IPC proof).
#[derive(Clone, Debug)]
pub struct SessionClaim<'a> {
    pub thread_id: &'a str,
    pub conversation_id: &'a str,
    pub folder: &'a str,
    pub history: &'a FileIdentity,
}

/// Originating registration metadata carried by a previously committed receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommittedOrigin<'a> {
    pub thread_id: &'a str,
    pub registration_id: &'a str,
    pub origin_generation: u64,
    pub receipt_id: &'a str,
}

/// Durable per-thread original registration under `<profile>/stages/authority/<thread>.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SessionRegistration {
    pub registration_id: String,
    pub thread_id: String,
    pub conversation_id: String,
    pub folder: String,
    pub profile: FileIdentity,
    pub history: FileIdentity,
    pub generation: u64,
    pub holder: LeaseHolder,
}

/// Private validated live writer lease holding an exclusive nonblocking file handle.
#[derive(Debug)]
pub struct SessionLease {
    registration_id: String,
    thread_id: String,
    generation: u64,
    holder: LeaseHolder,
    profile: FileIdentity,
    history: FileIdentity,
    _lock: File,
}

impl SessionLease {
    pub fn registration_id(&self) -> &str {
        &self.registration_id
    }
    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn holder(&self) -> LeaseHolder {
        self.holder
    }
    pub fn profile_identity(&self) -> &FileIdentity {
        &self.profile
    }
    pub fn history_identity(&self) -> &FileIdentity {
        &self.history
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthorityError {
    InvalidId {
        kind: &'static str,
        value: String,
    },
    WriterProfileMismatch,
    NonOriginalHistory(HistoryOrigin),
    AlreadyRegistered(String),
    NotRegistered(String),
    RosterUnavailable(String),
    ThreadNotInRoster(String),
    AmbiguousRoster(&'static str, String),
    RosterMismatch {
        field: &'static str,
        expected: String,
        actual: String,
    },
    IdentityUnavailable {
        kind: &'static str,
        reason: String,
    },
    RedirectedPath {
        kind: &'static str,
        path: PathBuf,
    },
    InvalidIdentity {
        kind: &'static str,
        reason: &'static str,
    },
    IdentityMismatch {
        kind: &'static str,
        reason: &'static str,
    },
    LeaseHeld(String),
    RegistrationMismatch,
    StaleLease {
        lease_generation: u64,
        current_generation: u64,
    },
    InvalidReceiptOrigin(&'static str),
    Storage(String),
}

impl fmt::Display for AuthorityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for AuthorityError {}

/// Host-only initial registration of an original thread session.
pub fn register_host(
    profile: &Path,
    writer: &Writer<'_>,
    claim: &SessionClaim<'_>,
    origin: HistoryOrigin,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionLease, AuthorityError> {
    verify_writer_profile(profile, writer)?;
    validate_claim_shape(claim)?;
    if origin != HistoryOrigin::FreshlyCreated {
        return Err(AuthorityError::NonOriginalHistory(origin));
    }
    match record::read(writer.dir(), claim.thread_id) {
        Ok(entry) if !entry.pending.is_empty() => {
            return Err(AuthorityError::Storage(format!(
                "Stage receipt {} is unresolved; reconcile it through the original stage writer before registration.",
                entry.pending[0].id
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(AuthorityError::Storage(error.to_string())),
    }

    let (reg_path, lease_path) = checked_authority_paths(writer.dir(), claim.thread_id)?;
    if check_not_redirected(&reg_path, "registration", false)? {
        return Err(AuthorityError::AlreadyRegistered(claim.thread_id.to_owned()));
    }

    verify_roster_exact(profile, host, claim.thread_id, claim.conversation_id, claim.folder)?;
    let profile_id = observe_checked(observer, profile, "profile")?;
    let expected_history = expected_history_path(&profile_id.canonical_path, claim.conversation_id);
    if claim.history.canonical_path != expected_history {
        return Err(AuthorityError::IdentityMismatch {
            kind: "history",
            reason: "history outside canonical agent-sessions path",
        });
    }
    let observed_history = observe_checked(observer, &expected_history, "history")?;
    claim.history.matches(&observed_history, "history")?;

    let lock = acquire_lease(&lease_path, claim.thread_id)?;
    let registration = SessionRegistration {
        registration_id: random_hex(16)?,
        thread_id: claim.thread_id.to_owned(),
        conversation_id: claim.conversation_id.to_owned(),
        folder: claim.folder.to_owned(),
        profile: profile_id.clone(),
        history: observed_history.clone(),
        generation: 1,
        holder: LeaseHolder::Host,
    };
    save_registration(&reg_path, &registration)?;
    Ok(make_lease(registration, lock))
}

/// Reopens an existing verified registration for the host after prior release.
pub fn reopen_host(
    profile: &Path,
    writer: &Writer<'_>,
    claim: &SessionClaim<'_>,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionLease, AuthorityError> {
    reopen(profile, writer, claim, LeaseHolder::Host, host, observer)
}

/// Reopens an existing verified registration for recovery after prior release.
pub fn reopen_recovery(
    profile: &Path,
    writer: &Writer<'_>,
    claim: &SessionClaim<'_>,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionLease, AuthorityError> {
    reopen(profile, writer, claim, LeaseHolder::Recovery, host, observer)
}

fn reopen(
    profile: &Path,
    writer: &Writer<'_>,
    claim: &SessionClaim<'_>,
    holder: LeaseHolder,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionLease, AuthorityError> {
    verify_writer_profile(profile, writer)?;
    validate_claim_shape(claim)?;

    let (reg_path, lease_path) = checked_authority_paths(writer.dir(), claim.thread_id)?;
    let mut reg = read_registration(&reg_path, claim.thread_id)?;
    if claim.conversation_id != reg.conversation_id {
        return Err(AuthorityError::RosterMismatch {
            field: "conversationId",
            expected: reg.conversation_id.clone(),
            actual: claim.conversation_id.to_owned(),
        });
    }
    if claim.folder != reg.folder {
        return Err(AuthorityError::RosterMismatch {
            field: "folder",
            expected: reg.folder.clone(),
            actual: claim.folder.to_owned(),
        });
    }
    reg.history.matches(claim.history, "history")?;
    verify_registration_live(profile, &reg, host, observer)?;

    let lock = acquire_lease(&lease_path, claim.thread_id)?;
    reg.generation = reg
        .generation
        .checked_add(1)
        .ok_or_else(|| AuthorityError::Storage("generation overflow".into()))?;
    reg.holder = holder;
    save_registration(&reg_path, &reg)?;
    Ok(make_lease(reg, lock))
}

pub(super) fn has_registration(writer: &Writer<'_>, thread_id: &str) -> Result<bool, AuthorityError> {
    registration_exists(writer.dir(), thread_id)
}

/// Passive recovery preflight. It neither creates nor authorizes a registration or writer lease.
pub fn has_registration_passive(profile: &Path, thread_id: &str) -> Result<bool, AuthorityError> {
    if !check_not_redirected(profile, "profile", true)? {
        return Ok(false);
    }
    registration_exists(&record::dir(profile), thread_id)
}

fn registration_exists(dir: &Path, thread_id: &str) -> Result<bool, AuthorityError> {
    validate_safe_id(thread_id, "thread_id")?;
    let (path, _) = checked_authority_paths(dir, thread_id)?;
    match read_registration(&path, thread_id) {
        Ok(registration) if registration.generation == 0 || registration.registration_id.trim().is_empty() => {
            Err(AuthorityError::Storage("corrupt registration metadata".into()))
        }
        Ok(registration) => {
            validate_safe_id(&registration.conversation_id, "conversation_id")?;
            registration.profile.validate_shape("profile")?;
            registration.history.validate_shape("history")?;
            Ok(true)
        }
        Err(AuthorityError::NotRegistered(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) enum BackgroundLease {
    Unregistered,
    Busy,
    Reserved { _guard: File },
}

/// Temporarily reserve a registered thread for native background delivery. Holding `Writer` orders
/// this check with registration and reopen. A busy lease is not an error and must not be disturbed.
pub(super) fn reserve_background_delivery(
    writer: &Writer<'_>,
    thread_id: &str,
) -> Result<BackgroundLease, AuthorityError> {
    validate_safe_id(thread_id, "thread_id")?;
    let (registration_path, lease_path) = checked_authority_paths(writer.dir(), thread_id)?;
    match read_registration(&registration_path, thread_id) {
        Ok(_) => {}
        Err(AuthorityError::NotRegistered(_)) => return Ok(BackgroundLease::Unregistered),
        Err(error) => return Err(error),
    }
    if !check_not_redirected(&lease_path, "lease", false)? {
        return Err(AuthorityError::Storage(
            "registered thread's lease file is missing".into(),
        ));
    }
    match acquire_lease(&lease_path, thread_id) {
        Ok(guard) => Ok(BackgroundLease::Reserved { _guard: guard }),
        Err(AuthorityError::LeaseHeld(_)) => Ok(BackgroundLease::Busy),
        Err(error) => Err(error),
    }
}

pub(super) fn validate_registration(
    profile: &Path,
    writer: &Writer<'_>,
    id: &str,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionRegistration, AuthorityError> {
    verify_writer_profile(profile, writer)?;
    validate_safe_id(id, "thread_id")?;
    let (path, _) = checked_authority_paths(writer.dir(), id)?;
    let registration = read_registration(&path, id)?;
    verify_registration_live(profile, &registration, host, observer)?;
    Ok(registration)
}

/// Validates the actual caller and its live `SessionLease` under `writer`.
pub(super) fn validate_claim(
    profile: &Path,
    writer: &Writer<'_>,
    lease: &SessionLease,
    claim: &SessionClaim<'_>,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionRegistration, AuthorityError> {
    verify_writer_profile(profile, writer)?;
    validate_live_lease_passive(profile, lease, claim, host, observer)
}

/// Validates an existing live lease for passive views only. This neither acquires a stage writer nor drains work.
/// A mutating caller must independently verify the same claim under its own `Writer`.
pub fn validate_live_lease_passive(
    profile: &Path,
    lease: &SessionLease,
    claim: &SessionClaim<'_>,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionRegistration, AuthorityError> {
    validate_claim_shape(claim)?;
    let reg = read_live_lease(profile, lease, host, observer)?;
    if reg.thread_id != claim.thread_id || reg.conversation_id != claim.conversation_id || reg.folder != claim.folder {
        return Err(AuthorityError::RegistrationMismatch);
    }
    reg.history.matches(claim.history, "history")?;
    Ok(reg)
}

/// Validates a live `SessionLease` under `writer`.
pub fn validate_live_lease(
    profile: &Path,
    writer: &Writer<'_>,
    lease: &SessionLease,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionRegistration, AuthorityError> {
    verify_writer_profile(profile, writer)?;
    read_live_lease(profile, lease, host, observer)
}

fn read_live_lease(
    profile: &Path,
    lease: &SessionLease,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionRegistration, AuthorityError> {
    validate_safe_id(&lease.thread_id, "thread_id")?;

    let (reg_path, _) = checked_authority_paths(&record::dir(profile), &lease.thread_id)?;
    let reg = read_registration(&reg_path, &lease.thread_id)?;
    if lease.registration_id != reg.registration_id || lease.holder != reg.holder {
        return Err(AuthorityError::RegistrationMismatch);
    }
    if lease.generation != reg.generation {
        return Err(AuthorityError::StaleLease {
            lease_generation: lease.generation,
            current_generation: reg.generation,
        });
    }
    lease.profile.matches(&reg.profile, "profile")?;
    lease.history.matches(&reg.history, "history")?;
    verify_registration_live(profile, &reg, host, observer)?;
    Ok(reg)
}

/// Verifies the originating registration of a previously committed queued receipt after release.
pub fn verify_committed_origin(
    profile: &Path,
    writer: &Writer<'_>,
    origin: CommittedOrigin<'_>,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<SessionRegistration, AuthorityError> {
    verify_writer_profile(profile, writer)?;
    validate_safe_id(origin.thread_id, "thread_id")?;
    if origin.receipt_id.trim().is_empty() {
        return Err(AuthorityError::InvalidReceiptOrigin("receipt_id must be non-empty"));
    }
    if origin.registration_id.trim().is_empty() {
        return Err(AuthorityError::InvalidReceiptOrigin(
            "registration_id must be non-empty",
        ));
    }
    if origin.origin_generation == 0 {
        return Err(AuthorityError::InvalidReceiptOrigin("origin_generation must be >= 1"));
    }

    let (reg_path, _) = checked_authority_paths(writer.dir(), origin.thread_id)?;
    let reg = read_registration(&reg_path, origin.thread_id)?;
    if origin.registration_id != reg.registration_id {
        return Err(AuthorityError::RegistrationMismatch);
    }
    if origin.origin_generation > reg.generation {
        return Err(AuthorityError::InvalidReceiptOrigin(
            "origin_generation exceeds registered generation",
        ));
    }
    verify_registration_live(profile, &reg, host, observer)?;
    Ok(reg)
}

fn make_lease(reg: SessionRegistration, lock: File) -> SessionLease {
    SessionLease {
        registration_id: reg.registration_id,
        thread_id: reg.thread_id,
        generation: reg.generation,
        holder: reg.holder,
        profile: reg.profile,
        history: reg.history,
        _lock: lock,
    }
}

fn verify_writer_profile(profile: &Path, writer: &Writer<'_>) -> Result<(), AuthorityError> {
    if writer.dir() != record::dir(profile) {
        return Err(AuthorityError::WriterProfileMismatch);
    }
    Ok(())
}

fn validate_safe_id(value: &str, kind: &'static str) -> Result<(), AuthorityError> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(AuthorityError::InvalidId {
            kind,
            value: value.to_owned(),
        });
    }
    Ok(())
}

fn validate_claim_shape(claim: &SessionClaim<'_>) -> Result<(), AuthorityError> {
    validate_safe_id(claim.thread_id, "thread_id")?;
    validate_safe_id(claim.conversation_id, "conversation_id")?;
    if claim.folder.trim().is_empty() {
        return Err(AuthorityError::RosterMismatch {
            field: "folder",
            expected: "<non-empty>".into(),
            actual: claim.folder.to_owned(),
        });
    }
    claim.history.validate_shape("history")
}

fn expected_history_path(canonical_profile: &Path, conversation_id: &str) -> PathBuf {
    canonical_profile
        .join(SESSIONS_DIR)
        .join(format!("{conversation_id}.jsonl"))
}

fn checked_authority_paths(stages_dir: &Path, thread_id: &str) -> Result<(PathBuf, PathBuf), AuthorityError> {
    check_not_redirected(stages_dir, "stages_dir", true)?;
    let auth_dir = stages_dir.join(AUTHORITY_DIR);
    check_not_redirected(&auth_dir, "authority_dir", true)?;
    let reg_path = auth_dir.join(format!("{thread_id}.json"));
    let lease_path = auth_dir.join(format!("{thread_id}.lease"));
    check_not_redirected(&reg_path, "registration", false)?;
    check_not_redirected(&lease_path, "lease", false)?;
    Ok((reg_path, lease_path))
}

fn is_reparse(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (meta.file_attributes() & 0x0000_0400) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn check_not_redirected(path: &Path, kind: &'static str, expect_dir: bool) -> Result<bool, AuthorityError> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(AuthorityError::Storage(err.to_string())),
        Ok(meta) => {
            if is_reparse(&meta) || (expect_dir && !meta.is_dir()) || (!expect_dir && !meta.is_file()) {
                return Err(AuthorityError::RedirectedPath {
                    kind,
                    path: path.to_path_buf(),
                });
            }
            Ok(true)
        }
    }
}

fn observe_checked(
    observer: &dyn IdentityObserver,
    path: &Path,
    kind: &'static str,
) -> Result<FileIdentity, AuthorityError> {
    let id = observer
        .observe(path)
        .map_err(|reason| AuthorityError::IdentityUnavailable { kind, reason })?;
    id.validate_shape(kind)?;
    Ok(id)
}

fn verify_registration_live(
    profile: &Path,
    reg: &SessionRegistration,
    host: &dyn HostServices,
    observer: &dyn IdentityObserver,
) -> Result<(), AuthorityError> {
    if reg.generation == 0 || reg.registration_id.trim().is_empty() {
        return Err(AuthorityError::Storage("corrupt registration metadata".into()));
    }
    validate_safe_id(&reg.conversation_id, "conversation_id")?;
    verify_roster_exact(profile, host, &reg.thread_id, &reg.conversation_id, &reg.folder)?;
    let observed_profile = observe_checked(observer, profile, "profile")?;
    reg.profile.matches(&observed_profile, "profile")?;
    let expected_history = expected_history_path(&observed_profile.canonical_path, &reg.conversation_id);
    if reg.history.canonical_path != expected_history {
        return Err(AuthorityError::IdentityMismatch {
            kind: "history",
            reason: "history outside canonical agent-sessions path",
        });
    }
    let observed_history = observe_checked(observer, &expected_history, "history")?;
    reg.history.matches(&observed_history, "history")
}

fn verify_roster_exact(
    profile: &Path,
    host: &dyn HostServices,
    thread_id: &str,
    conversation_id: &str,
    folder: &str,
) -> Result<(), AuthorityError> {
    let threads = host.read_threads(profile).map_err(AuthorityError::RosterUnavailable)?;
    let mut by_id = threads
        .iter()
        .filter(|e| e.get("id").and_then(Value::as_str) == Some(thread_id));
    let Some(entry) = by_id.next() else {
        return Err(AuthorityError::ThreadNotInRoster(thread_id.to_owned()));
    };
    if by_id.next().is_some() {
        return Err(AuthorityError::AmbiguousRoster("id", thread_id.to_owned()));
    }
    let by_conv = threads
        .iter()
        .filter(|e| e.get("conversationId").and_then(Value::as_str) == Some(conversation_id))
        .count();
    if by_conv > 1 {
        return Err(AuthorityError::AmbiguousRoster(
            "conversationId",
            conversation_id.to_owned(),
        ));
    }
    let actual_conv = entry.get("conversationId").and_then(Value::as_str).unwrap_or("");
    if actual_conv != conversation_id {
        return Err(AuthorityError::RosterMismatch {
            field: "conversationId",
            expected: conversation_id.to_owned(),
            actual: actual_conv.to_owned(),
        });
    }
    let actual_folder = entry.get("folder").and_then(Value::as_str).unwrap_or("");
    if actual_folder != folder {
        return Err(AuthorityError::RosterMismatch {
            field: "folder",
            expected: folder.to_owned(),
            actual: actual_folder.to_owned(),
        });
    }
    Ok(())
}

fn read_registration(path: &Path, thread_id: &str) -> Result<SessionRegistration, AuthorityError> {
    if !check_not_redirected(path, "registration", false)? {
        return Err(AuthorityError::NotRegistered(thread_id.to_owned()));
    }
    let bytes = fs::read(path).map_err(|err| AuthorityError::Storage(err.to_string()))?;
    let reg: SessionRegistration =
        serde_json::from_slice(&bytes).map_err(|err| AuthorityError::Storage(err.to_string()))?;
    if reg.thread_id != thread_id {
        return Err(AuthorityError::Storage("registration thread_id mismatch".into()));
    }
    Ok(reg)
}

fn save_registration(target: &Path, reg: &SessionRegistration) -> Result<(), AuthorityError> {
    let parent = target
        .parent()
        .ok_or_else(|| AuthorityError::Storage("missing authority dir".into()))?;
    fs::create_dir_all(parent).map_err(|err| AuthorityError::Storage(err.to_string()))?;
    check_not_redirected(parent, "authority_dir", true)?;
    check_not_redirected(target, "registration", false)?;

    let bytes = serde_json::to_vec(reg).map_err(|err| AuthorityError::Storage(err.to_string()))?;
    let tmp = parent.join(format!("{}.{}.tmp", reg.thread_id, random_hex(8)?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|err| AuthorityError::Storage(err.to_string()))?;
    let write_res = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(AuthorityError::Storage(err.to_string()));
    }
    if let Err(err) = check_not_redirected(target, "registration", false) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(AuthorityError::Storage(err.to_string()));
    }
    Ok(())
}

fn acquire_lease(lease_path: &Path, thread_id: &str) -> Result<File, AuthorityError> {
    let parent = lease_path
        .parent()
        .ok_or_else(|| AuthorityError::Storage("missing authority dir".into()))?;
    fs::create_dir_all(parent).map_err(|err| AuthorityError::Storage(err.to_string()))?;
    check_not_redirected(parent, "authority_dir", true)?;
    check_not_redirected(lease_path, "lease", false)?;
    match record::lock_exclusive(lease_path) {
        Ok(file) => Ok(file),
        Err(err) if record::lock_busy(&err) => Err(AuthorityError::LeaseHeld(thread_id.to_owned())),
        Err(err) => Err(AuthorityError::Storage(err.to_string())),
    }
}

fn random_hex(len: usize) -> Result<String, AuthorityError> {
    let mut buf = vec![0u8; len];
    getrandom::fill(&mut buf).map_err(|err| AuthorityError::Storage(err.to_string()))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests;
