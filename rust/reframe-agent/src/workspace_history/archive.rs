//! Reversible selector visibility, serialized by the existing transcript writer lock.
mod ownership;
#[cfg(windows)]
mod restore;
#[cfg(all(test, windows))]
mod tests;

use super::{store, HistoryFilter, HistoryScope, SessionSummary};
use crate::stage_session::{identity::capture, WindowsIdentityObserver};
use fs2::FileExt;
use reframe_stage::authority::IdentityObserver;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

pub struct ArchiveRequest {
    pub id: Uuid,
    pub scope: HistoryScope,
    pub selection_token: String,
    pub active_conversation: Option<Uuid>,
    pub archived: bool,
    pub confirmed: bool,
}

pub fn list_archived_sessions(
    store_dir: &Path,
    current_root: &Path,
    filter: &HistoryFilter,
    cancel: &AtomicBool,
) -> Result<Vec<SessionSummary>, String> {
    store::list_visible_sessions(store_dir, current_root, filter, cancel, true)
}

pub fn set_session_archived(
    store_dir: &Path,
    current_root: &Path,
    request: &ArchiveRequest,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if !request.confirmed || request.selection_token.is_empty() {
        return Err("Archive and restore require explicit confirmation of a selected conversation".into());
    }
    if request.active_conversation == Some(request.id) {
        return Err("The active conversation cannot be archived or restored".into());
    }
    check_cancel(cancel)?;
    let store = WindowsIdentityObserver.observe(store_dir)?.canonical_path;
    let path = store.join(format!("{}.jsonl", request.id));
    let lock_path = path.with_extension("lock");
    match fs::symlink_metadata(&lock_path) {
        Ok(_) => {
            let _lock = open_session_lock(&lock_path)?;
            mutate_locked(&store, &path, current_root, request, cancel)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            // Some valid saved forks have never been opened and have no lock yet. Pin
            // everything through exclusive creation, then repeat validation under the lock.
            let _validated = validate_selection(&store, &path, current_root, request, cancel)?;
            check_cancel(cancel)?;
            #[cfg(windows)]
            {
                let lock = restore::create_fork_lock(&lock_path)?;
                let result = FileExt::try_lock_exclusive(&lock)
                    .map_err(io_error)
                    .and_then(|()| mutate_locked(&store, &path, current_root, request, cancel));
                if let Err(error) = result {
                    return match restore::delete_handle(&lock) {
                        Ok(()) => Err(error),
                        Err(cleanup) => Err(format!(
                            "{error}; could not undo newly created conversation lock: {cleanup}"
                        )),
                    };
                }
                Ok(())
            }
            #[cfg(not(windows))]
            Err("Archive requires a Windows file identity".into())
        }
        Err(err) => Err(io_error(err)),
    }
}

struct ValidatedSelection {
    current: SelectionIdentity,
    marker: PathBuf,
    nonce: Option<Uuid>,
    _original: File,
    _roster: Option<File>,
}

fn validate_selection(
    store: &Path,
    path: &Path,
    current_root: &Path,
    request: &ArchiveRequest,
    cancel: &AtomicBool,
) -> Result<ValidatedSelection, String> {
    check_cancel(cancel)?;
    // Pin the original transcript against replacement or writes through validation and publication.
    let original = open_regular(path)?;
    let identity = capture(&original, path)?;
    let parsed = store::read_transcript_readonly(path, request.id, false)?;
    let mut classifier = store::RepoClassifier::new(current_root, cancel)?;
    if !store::scope_matches(classifier.classify(&parsed.recorded_cwd), request.scope) {
        return Err("Conversation is outside the selected workspace scope".into());
    }
    let current = parsed.selection.ok_or("Cannot verify selected transcript identity")?;
    let marker = current.marker_path(path);
    let nonce = current.read_marker(&marker)?;
    if current.token(nonce) != request.selection_token || request.archived == nonce.is_some() {
        return Err("The selected conversation changed; refresh the selector and confirm again".into());
    }
    if !ownership::checkout_clear(parsed.checkout_state.as_ref(), request.id, &identity) {
        return Err("The conversation owns a checkout or has unresolved checkout recovery".into());
    }
    let roster = ownership::check_profile(store, request.id, cancel)?;
    capture(&original, path)?;
    check_cancel(cancel)?;
    Ok(ValidatedSelection {
        current,
        marker,
        nonce,
        _original: original,
        _roster: roster,
    })
}

fn mutate_locked(
    store: &Path,
    path: &Path,
    current_root: &Path,
    request: &ArchiveRequest,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let validated = validate_selection(store, path, current_root, request, cancel)?;
    let ValidatedSelection {
        current, marker, nonce, ..
    } = &validated;
    if request.archived {
        let mut file = tempfile::NamedTempFile::new_in(store).map_err(io_error)?;
        write!(file, "{}{}", current.marker_prefix(), Uuid::new_v4()).map_err(io_error)?;
        file.as_file().sync_all().map_err(io_error)?;
        check_cancel(cancel)?;
        file.persist_noclobber(marker).map_err(io_error)?;
    } else {
        #[cfg(windows)]
        restore::remove_verified(marker, current, nonce.ok_or("Missing archive marker")?, cancel)?;
        #[cfg(not(windows))]
        return Err("Archive restore requires a Windows file identity".into());
    }
    Ok(())
}

pub(super) struct SelectionIdentity {
    object: String,
    revision: String,
}

impl SelectionIdentity {
    pub(super) fn from_file(file: &File, path: &Path, revision: String) -> Result<Self, String> {
        let id = capture(file, path)?;
        let created = file.metadata().map_err(io_error)?.created().map_err(io_error)?;
        let object = format!(
            "{:x}",
            Sha256::digest(format!(
                "{:?}:{}:{}:{}:{created:?}",
                id.canonical_path, id.volume_serial, id.file_index_high, id.file_index_low
            ))
        );
        Ok(Self { object, revision })
    }

    fn marker_path(&self, path: &Path) -> PathBuf {
        path.with_extension(format!("{}.archived", self.object))
    }

    fn token(&self, nonce: Option<Uuid>) -> String {
        format!(
            "{:x}",
            Sha256::digest(format!("{}:{}:{nonce:?}", self.object, self.revision))
        )
    }

    pub(super) fn visibility(&self, path: &Path) -> Result<(bool, String), String> {
        let nonce = self.read_marker(&self.marker_path(path))?;
        Ok((nonce.is_some(), self.token(nonce)))
    }

    fn marker_prefix(&self) -> String {
        format!("reframe-session-archive-v1:{}:", self.object)
    }

    fn read_marker(&self, path: &Path) -> Result<Option<Uuid>, String> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(e)),
            Ok(_) => (),
        }
        self.read_nonce(&open_regular(path)?).map(Some)
    }

    fn read_nonce(&self, file: &File) -> Result<Uuid, String> {
        let prefix = self.marker_prefix();
        let mut marker = String::new();
        file.take((prefix.len() + 37) as u64)
            .read_to_string(&mut marker)
            .map_err(io_error)?;
        let raw = marker.strip_prefix(&prefix).ok_or("Foreign archive marker")?;
        let id = Uuid::parse_str(raw).map_err(|_| "Invalid archive marker")?;
        if id.to_string() != raw {
            return Err("Invalid archive marker".into());
        }
        Ok(id)
    }
}

fn open_session_lock(path: &Path) -> Result<File, String> {
    if !fs::symlink_metadata(path).map_err(io_error)?.is_file() {
        return Err("Expected an ordinary conversation lock".into());
    }
    WindowsIdentityObserver.observe(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(3).custom_flags(0x0020_0000); // No delete sharing; open the reparse object itself.
    }
    let file = options.open(path).map_err(io_error)?;
    capture(&file, path)?;
    FileExt::try_lock_exclusive(&file).map_err(|_| "Conversation is in use".to_owned())?;
    Ok(file)
}

fn open_regular(path: &Path) -> Result<File, String> {
    if !fs::symlink_metadata(path).map_err(io_error)?.is_file() {
        return Err("Expected an ordinary archive input file".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1).custom_flags(0x0020_0000);
    }
    let file = options.open(path).map_err(io_error)?;
    capture(&file, path)?;
    Ok(file)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

fn io_error(error: impl std::fmt::Display) -> String {
    format!("Archive state unavailable: {error}")
}
