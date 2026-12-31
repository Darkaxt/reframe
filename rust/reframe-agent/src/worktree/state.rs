//! Durable ownership of session worktrees, saved as whole snapshots in the
//! locked transcript. Adapted from OpenClaude sessionStorage.ts saveWorktreeState
//! and sessionRestore.ts @ 2fb88b8. A snapshot counts only in the transcript
//! file and conversation that wrote it.
use super::{
    git::{file_identity, FileIdentity},
    retained,
};
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    io::ErrorKind,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, Weak},
};
use uuid::Uuid;

pub(super) const VERSION: u64 = 1;
pub(super) const MAX_RETAINED: usize = 64;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Snapshot {
    /// An intent without an outcome. Never replayed.
    pub operation: Value,
    pub active: Value,
    /// The working directory and its identity when it is not the checkout or,
    /// without one, the launch directory itself.
    pub directory: Value,
    pub retained: Vec<Value>,
    pub receipt: Value,
}

impl Snapshot {
    pub fn retain(&mut self, record: Value) {
        self.forget(&record);
        self.retained.push(record);
    }
    pub fn forget(&mut self, record: &Value) {
        self.retained.retain(|r| r["worktree_path"] != record["worktree_path"]);
    }
}

#[derive(Default)]
struct Runtime {
    lease: Option<Arc<Lease>>,
    recovery: Option<String>,
    /// Worth telling, but nothing needs to be acknowledged.
    notice: Option<String>,
    /// Command line for Git outside this client.
    manual: Option<String>,
}

#[derive(Default)]
pub(crate) struct State {
    conversation: String,
    transcript: Option<FileIdentity>,
    generation: u64,
    saved: Snapshot,
    foreign: Option<String>,
    unreadable: bool,
    runtime: Mutex<Runtime>,
}

impl State {
    pub(crate) fn bind(conversation: Uuid, transcript: &Path) -> Self {
        Self {
            conversation: conversation.to_string(),
            transcript: file_identity(transcript).ok(),
            ..Self::default()
        }
    }

    /// The latest row wins. Rows written elsewhere are only a hint for the user.
    pub(crate) fn load(&mut self, mut row: Value) {
        self.saved = Snapshot::default();
        self.foreign = None;
        self.unreadable = false;
        self.generation = row["generation"].as_u64().unwrap_or_default();
        let shaped = |v: &Value| v.is_null() || v.is_object();
        if row["version"] != VERSION
            || !shaped(&row["operation"])
            || !shaped(&row["active"])
            || !shaped(&row["directory"])
            || !row["retained"]
                .as_array()
                .is_some_and(|r| r.iter().all(Value::is_object))
        {
            self.unreadable = true;
            return;
        }
        if !self.owns(&row) {
            let place = [&row["active"]["worktree_path"], &row["operation"]["worktree_path"]]
                .into_iter()
                .find_map(Value::as_str);
            self.foreign = place
                .map(str::to_owned)
                .or_else(|| (!row["operation"].is_null()).then(|| "an unknown location".into()));
            return;
        }
        self.saved = Snapshot {
            operation: row["operation"].take(),
            active: row["active"].take(),
            directory: row["directory"].take(),
            retained: row["retained"].as_array_mut().map(std::mem::take).unwrap_or_default(),
            receipt: row["receipt"].take(),
        };
    }

    fn owns(&self, row: &Value) -> bool {
        let Some(mine) = &self.transcript else { return false };
        row["conversation_id"] == self.conversation
            && FileIdentity::from_value(&row["transcript"]).is_ok_and(|saved| {
                saved.same_object(mine)
                    && saved
                        .canonical_path
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&mine.canonical_path.to_string_lossy())
            })
    }

    pub(super) fn encode(&self, next: &Snapshot) -> Result<Value, String> {
        if self.unreadable {
            return Err("Worktree state was written by another version; nothing changed".into());
        }
        let transcript = self
            .transcript
            .as_ref()
            .ok_or("Cannot identify this session file; worktree ownership unavailable")?;
        Ok(json!({
            "version": VERSION,
            "conversation_id": self.conversation,
            "transcript": transcript.to_value(),
            "generation": self.generation + 1,
            "operation": next.operation,
            "active": next.active,
            "directory": next.directory,
            "retained": next.retained,
            "receipt": next.receipt,
        }))
    }
    pub(super) fn commit(&mut self, next: Snapshot) {
        self.generation += 1;
        self.saved = next;
        self.foreign = None;
    }

    pub(super) fn saved(&self) -> &Snapshot {
        &self.saved
    }
    pub(super) fn conversation(&self) -> &str {
        &self.conversation
    }
    pub(super) fn foreign(&self) -> Option<&str> {
        self.foreign.as_deref()
    }
    pub(super) fn unreadable(&self) -> bool {
        self.unreadable
    }
    fn runtime(&self) -> MutexGuard<'_, Runtime> {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn recovery(&self) -> Option<String> {
        self.runtime().recovery.clone()
    }
    pub(super) fn set_recovery(&self, reason: Option<String>) {
        self.runtime().recovery = reason;
    }
    pub(super) fn notice(&self) -> Option<String> {
        self.runtime().notice.clone()
    }
    pub(super) fn set_notice(&self, notice: Option<String>) {
        self.runtime().notice = notice;
    }
    pub(super) fn manual(&self) -> Option<String> {
        self.runtime().manual.clone()
    }
    pub(super) fn set_manual(&self, manual: Option<String>) {
        self.runtime().manual = manual;
    }
    pub(super) fn lease(&self) -> Option<Arc<Lease>> {
        self.runtime().lease.clone()
    }
    pub(super) fn set_lease(&self, lease: Option<Arc<Lease>>) {
        self.runtime().lease = lease;
    }

    /// Result text for a tool batch that was cut off. Read-only.
    pub(crate) fn interruption(&self) -> String {
        let state = if let Some(text) = describe_operation(&self.saved) {
            text
        } else if let Some(path) = self.saved.active["worktree_path"].as_str() {
            format!("No unfinished operation is recorded; the active worktree is {path}.")
        } else if let Some(message) = self.saved.receipt["message"].as_str() {
            format!(
                "No unfinished operation is recorded. Last recorded outcome, possibly of an earlier call: {message}"
            )
        } else {
            "No worktree operation was recorded as started.".into()
        };
        format!("Worktree call interrupted. Nothing was replayed. {state}")
    }
}

/// What is now at a recorded location, compared with the object recorded there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Presence {
    Missing,
    Same,
    Replaced,
    Unknown,
}

pub(super) fn presence(record: &Value) -> Presence {
    let Some(path) = record["worktree_path"].as_str().map(Path::new) else {
        return Presence::Unknown;
    };
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Presence::Missing,
        Err(_) => return Presence::Unknown,
        Ok(_) => {}
    }
    match (
        file_identity(path),
        FileIdentity::from_value(&record["worktree_identity"]),
    ) {
        (Ok(now), Ok(saved)) if now.same_object(&saved) && !now.is_reparse_point => Presence::Same,
        (Ok(_), Ok(_)) => Presence::Replaced,
        _ => Presence::Unknown,
    }
}

pub(super) fn describe_operation(saved: &Snapshot) -> Option<String> {
    let operation = &saved.operation;
    let action = operation["action"].as_str()?;
    let path = operation["worktree_path"].as_str();
    let branch = operation["branch"]
        .as_str()
        .map(|b| format!(" Branch {b} may also exist."))
        .unwrap_or_default();
    Some(match (action, path) {
        ("enter", None) => {
            "Creating a worktree through the WorktreeCreate hook did not finish. The hook may have created a checkout; no location was reported.".into()
        }
        ("enter", Some(path)) => match Path::new(path).symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                format!("Creating the worktree {path} did not finish. Nothing exists there now.{branch}")
            }
            Ok(_) => format!("Creating the worktree {path} did not finish. Something exists there, possibly incomplete. It is preserved and not owned by this session.{branch}"),
            Err(e) => format!("Creating the worktree {path} did not finish, and its location cannot be read: {e}.{branch}"),
        },
        (_, path) => {
            let path = path.unwrap_or("an unknown location");
            match presence(&saved.active) {
                Presence::Missing => format!("Removing the worktree {path} did not report an outcome. The checkout is gone.{branch}"),
                Presence::Same => format!("Removing the worktree {path} did not finish. The original checkout is still there, possibly with files missing.{branch}"),
                Presence::Replaced => format!("Removing the worktree {path} did not finish. A different directory is there now; it was left alone.{branch}"),
                Presence::Unknown => format!("Removing the worktree {path} did not finish, and its state cannot be read.{branch}"),
            }
        }
    })
}

pub(super) fn checkout_key(id: &FileIdentity) -> String {
    format!(
        "{:08x}-{:08x}{:08x}",
        id.volume_serial, id.file_index_high, id.file_index_low
    )
}

/// An owner made the checkout. A consumer only works in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Owner,
    Consumer,
}
impl Role {
    pub(super) fn of(record: &Value) -> Result<Self, String> {
        match record["role"].as_str() {
            Some("owner") => Ok(Self::Owner),
            Some("consumer") => Ok(Self::Consumer),
            _ => Err("Worktree record has no known role".into()),
        }
    }
}

/// One conversation's use of a checkout while any clone is alive. Windows
/// deletes the marker with the last handle, also after a crash.
pub(crate) struct Lease {
    _file: File,
    key: String,
    holder: Mutex<(String, Role)>,
}

// Lets the same conversation reopen between host turns. Grants no ownership.
static HELD: Mutex<Vec<Weak<Lease>>> = Mutex::new(Vec::new());

impl Lease {
    pub(super) fn acquire(checkout: &FileIdentity, conversation: &str, role: Role) -> Result<Arc<Self>, String> {
        let key = checkout_key(checkout);
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        held.retain(|lease| lease.strong_count() > 0);
        if let Some(lease) = held.iter().filter_map(Weak::upgrade).find(|lease| lease.key == key) {
            return if lease.held_for(conversation, role) {
                Ok(lease)
            } else {
                Err("Worktree is in use by another conversation".into())
            };
        }
        let file = Self::reserve_marker(&key)?;
        let lease = Arc::new(Self {
            _file: file,
            key,
            holder: Mutex::new((conversation.to_owned(), role)),
        });
        held.push(Arc::downgrade(&lease));
        Ok(lease)
    }

    fn reserve_marker(key: &str) -> Result<File, String> {
        const DELETE_ON_CLOSE: u32 = 0x0400_0000;
        let folder = retained::lease_folder()?;
        std::fs::create_dir_all(&folder).map_err(|e| format!("Cannot reserve the worktree: {e}"))?;
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .share_mode(0)
            .custom_flags(DELETE_ON_CLOSE)
            .open(folder.join(format!("{key}.lease")))
            .map_err(|e| format!("Worktree is in use by another process or cannot be reserved: {e}"))
    }

    fn holder(&self) -> MutexGuard<'_, (String, Role)> {
        self.holder.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn held_for(&self, conversation: &str, role: Role) -> bool {
        let holder = self.holder();
        holder.0 == conversation && holder.1 == role
    }
    pub(super) fn covers(&self, checkout: &FileIdentity) -> bool {
        self.key == checkout_key(checkout)
    }
    /// Pass the use on without a moment in which another process could take it.
    pub(super) fn lend(self: &Arc<Self>, conversation: &str, role: Role) -> Handover {
        let before = std::mem::replace(&mut *self.holder(), (conversation.to_owned(), role));
        Handover {
            lease: self.clone(),
            before: Some(before),
        }
    }
}

/// Returns the lease to its previous conversation unless committed.
#[must_use = "dropping it gives the worktree back to the previous conversation"]
pub(crate) struct Handover {
    lease: Arc<Lease>,
    before: Option<(String, Role)>,
}
impl Handover {
    /// Only after the new session is fully in effect.
    pub(crate) fn commit(mut self) {
        self.before = None;
    }
}
impl Drop for Handover {
    fn drop(&mut self) {
        if let Some(before) = self.before.take() {
            *self.lease.holder() = before;
        }
    }
}
