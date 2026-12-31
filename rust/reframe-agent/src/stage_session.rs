//! Stage authority used by both agent clients. Worktree mechanics don't depend on a binding.
use crate::Session;
use reframe_stage::{
    authority::{self, FileIdentity, HistoryOrigin, IdentityObserver, SessionClaim, SessionLease},
    HostServices, StageSnapshot, Writer,
};
use serde_json::Value;
use std::{
    fs::File,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(crate) mod identity;
pub use identity::WindowsIdentityObserver;
const OBSERVER: WindowsIdentityObserver = WindowsIdentityObserver;

/// Proof of an exclusively created original host history. Not serializable, cloneable or
/// constructible by clients. Keeping the original file open prevents reuse of its file ID.
/// The separate transcript writer lock does not travel in this proof.
pub struct StageCreation {
    conversation: Uuid,
    launch: FileIdentity,
    history: FileIdentity,
    file: File,
}

impl StageCreation {
    pub(crate) fn from_fresh(session: &mut Session) -> Result<Self, String> {
        let (history, file) = session.history.take_stage_creation()?;
        Ok(Self {
            conversation: session.history.id,
            launch: directory_identity(session.history.launch_root())?,
            history,
            file,
        })
    }
}

/// Opaque evidence of an actual open agent history, suitable for async host reopen only.
/// Unlike `StageCreation`, this must match a previously registered origin.
pub struct StageReopen {
    conversation: Uuid,
    launch: FileIdentity,
    history: FileIdentity,
    file: File,
}

impl Session {
    pub fn stage_reopen_proof(&self) -> Result<StageReopen, String> {
        let (history, file) = self.history.stage_open_handle()?;
        Ok(StageReopen {
            conversation: self.history.id,
            launch: directory_identity(self.history.launch_root())?,
            history,
            file,
        })
    }

    /// Load trusted stage policy, hooks and instructions without starting or approving MCP.
    /// A session already configured for this turn keeps its existing snapshot.
    pub fn configure_stage(&mut self, explicit: Option<&Path>, ui: &mut dyn crate::Ui) -> Result<(), String> {
        if !crate::resource_dispatch::attended(ui) {
            return Err("Stage update setup requires an interactive foreground session".into());
        }
        if self.configured {
            return Ok(());
        }
        self.configure_switch(explicit, ui)
    }
}

/// The exclusive original-session stage lease. Keep this with the owning client session,
/// not the transient agent turn. Never transfer it to a fork or a destination of a switch.
pub struct StageSession {
    profile: PathBuf,
    conversation: String,
    folder: String,
    launch: FileIdentity,
    lease: SessionLease,
}

impl StageSession {
    /// Register only after the trusted host has published its original thread roster row.
    /// Consumes the opaque proof; an ID or copied history cannot substitute for it.
    pub fn register_host(
        profile: &Path,
        thread_id: &str,
        folder: &str,
        proof: StageCreation,
        host: &dyn HostServices,
    ) -> Result<Self, String> {
        identity::revalidate(&proof.file, &proof.history)?;
        verify_folder(folder, &proof.launch)?;
        let conversation = proof.conversation.to_string();
        let claim = SessionClaim {
            thread_id,
            conversation_id: &conversation,
            folder,
            history: &proof.history,
        };
        let dir = writer_dir(profile, &claim)?;
        let writer = Writer::wait(&dir).map_err(stage_error)?;
        let lease = authority::register_host(profile, &writer, &claim, HistoryOrigin::FreshlyCreated, host, &OBSERVER)
            .map_err(stage_error)?;
        Ok(Self {
            profile: profile.to_owned(),
            conversation,
            folder: folder.to_owned(),
            launch: proof.launch,
            lease,
        })
    }

    pub fn reopen_host(
        profile: &Path,
        thread_id: &str,
        folder: &str,
        session: &Session,
        host: &dyn HostServices,
    ) -> Result<Self, String> {
        Self::reopen_host_proven(profile, thread_id, folder, session.stage_reopen_proof()?, host)
    }

    pub fn reopen_host_proven(
        profile: &Path,
        thread_id: &str,
        folder: &str,
        proof: StageReopen,
        host: &dyn HostServices,
    ) -> Result<Self, String> {
        Self::reopen(profile, thread_id, folder, proof, host, false)
    }

    pub fn reopen_recovery(
        profile: &Path,
        thread_id: &str,
        folder: &str,
        session: &Session,
        host: &dyn HostServices,
    ) -> Result<Self, String> {
        Self::reopen(profile, thread_id, folder, session.stage_reopen_proof()?, host, true)
    }

    fn reopen(
        profile: &Path,
        thread_id: &str,
        folder: &str,
        proof: StageReopen,
        host: &dyn HostServices,
        recovery: bool,
    ) -> Result<Self, String> {
        let conversation = proof.conversation.to_string();
        let claim = SessionClaim {
            thread_id,
            conversation_id: &conversation,
            folder,
            history: &proof.history,
        };
        let dir = writer_dir(profile, &claim)?;
        // Missing stage state is an ordinary unbound session; don't create the store while reopening.
        if !dir.is_dir() {
            return Err("This conversation has no original stage registration".into());
        }
        let writer = Writer::wait(&dir).map_err(stage_error)?;
        identity::revalidate(&proof.file, &proof.history)?;
        verify_folder(folder, &proof.launch)?;
        let lease = if recovery {
            authority::reopen_recovery(profile, &writer, &claim, host, &OBSERVER)
        } else {
            authority::reopen_host(profile, &writer, &claim, host, &OBSERVER)
        }
        .map_err(stage_error)?;
        Ok(Self {
            profile: profile.to_owned(),
            conversation,
            folder: folder.to_owned(),
            launch: proof.launch,
            lease,
        })
    }

    /// Run one authorized stage operation. Checkout comes from the live session, never tool input,
    /// a `/cd` subdirectory, or a remembered checkout from the previous turn.
    pub fn call(&self, session: &Session, raw: &Value, host: &dyn HostServices) -> Result<String, String> {
        let claim = self.claim(session)?;
        session.active()?;
        if session.needs_recovery || session.history.broken {
            return Err("Inspect the interrupted conversation before updating its stage".into());
        }
        verify_folder(&self.folder, &self.launch)?;
        let checkout = stage_checkout(session)?;
        let repository =
            reframe_stage::repository(&checkout).ok_or("The active checkout has no verified GitHub origin")?;
        if raw.get("repository").is_some() {
            return Err("The stage repository comes from the active checkout; omit repository".into());
        }
        if let Some(issue) = raw
            .get("issue")
            .and_then(Value::as_str)
            .and_then(reframe_stage::issue_name)
        {
            if !issue
                .split_once('#')
                .is_some_and(|(repo, _)| repo.eq_ignore_ascii_case(&repository))
            {
                return Err("The issue does not belong to the active checkout's repository".into());
            }
        }
        reframe_stage::call_session(&self.profile, &self.lease, &claim, &OBSERVER, &checkout, raw, host)
    }

    /// Local inspection uses no Writer, live Git lookup, queue mutation or remote call.
    pub fn inspect(&self, session: &Session, host: &dyn HostServices) -> Result<Option<StageSnapshot>, String> {
        let claim = self.claim(session)?;
        let validate = || {
            authority::validate_live_lease_passive(&self.profile, &self.lease, &claim, host, &OBSERVER)
                .map_err(stage_error)
        };
        let before = validate()?;
        let result = reframe_stage::inspect(&self.profile, self.lease.thread_id()).map_err(stage_error)?;
        if validate()? != before {
            return Err("The stage registration changed while its record was inspected".into());
        }
        Ok(result)
    }

    fn claim<'a>(&'a self, session: &'a Session) -> Result<SessionClaim<'a>, String> {
        let history = session.history.stage_identity()?;
        if self.conversation != session.history.id.to_string() || !same_identity(self.lease.history_identity(), history)
        {
            return Err("Stage authority belongs to a different original conversation".into());
        }
        let launch = directory_identity(session.history.launch_root())?;
        if !same_identity(&self.launch, &launch) {
            return Err("The session's original stage workspace was changed or replaced".into());
        }
        let profile = directory_identity(&self.profile)?;
        if !same_identity(self.lease.profile_identity(), &profile) {
            return Err("The original stage profile was replaced or redirected".into());
        }
        Ok(SessionClaim {
            thread_id: self.lease.thread_id(),
            conversation_id: &self.conversation,
            folder: &self.folder,
            history,
        })
    }
}

fn writer_dir(profile: &Path, claim: &SessionClaim<'_>) -> Result<PathBuf, String> {
    if claim.thread_id.is_empty()
        || !claim
            .thread_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return Err("Invalid stage thread identifier".into());
    }
    let profile_id = directory_identity(profile)?;
    let expected = profile_id
        .canonical_path
        .join("agent-sessions")
        .join(format!("{}.jsonl", claim.conversation_id));
    if expected != claim.history.canonical_path {
        return Err("The history is not the original file in this profile's session store".into());
    }
    Ok(reframe_stage::record::dir(profile))
}

fn directory_identity(path: &Path) -> Result<FileIdentity, String> {
    let identity = OBSERVER.observe(path)?;
    if identity.file_attributes & 0x10 == 0 {
        return Err("Expected a stage directory".into());
    }
    Ok(identity)
}

fn verify_folder(folder: &str, launch: &FileIdentity) -> Result<(), String> {
    let observed = directory_identity(Path::new(folder))?;
    if !same_identity(&observed, launch) {
        return Err("The roster folder does not name this session's original launch directory".into());
    }
    Ok(())
}

fn same_identity(a: &FileIdentity, b: &FileIdentity) -> bool {
    a.canonical_path == b.canonical_path && a.same_object(b)
}

fn stage_error(error: impl std::fmt::Display) -> String {
    format!("Stage authority unavailable: {error}")
}

fn stage_checkout(session: &Session) -> Result<PathBuf, String> {
    let checkout = session.checked_editor_root()?;
    directory_identity(&checkout)?;
    Ok(checkout)
}

mod command;

#[cfg(all(test, windows))]
mod tests;
