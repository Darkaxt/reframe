//! Transactional session switching for in-place `/resume` and `/branch` with
//! lease handover and rollback (T16 + Transition checks).
//!
//! Prepares, validates, and configures the target `Session` before the caller
//! drops the prior `Session`. Dropping `PreparedSwitch` without calling
//! `commit()` returns any lent worktree lease to the prior `Session`.

use super::{
    store::{branch_title_parts, scope_matches, RepoClassifier},
    trusted_transcript_path, validate_store_dir, HistoryScope,
};
use crate::{
    fork::{copy_prefix, latest_branch_point},
    history::History,
    worktree::{self, Handover},
    Provider, Session, Ui,
};
use fs2::FileExt;
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};
use uuid::Uuid;

pub const SAME_CHECKOUT_ADVISORY: &str =
    "Files remain in the same working tree; this is conversation branching, not filesystem isolation.";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchRequest {
    pub name: Option<String>,
    pub at: Option<Uuid>,
    pub before: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SwitchOptions {
    pub plugin_dirs: Vec<PathBuf>,
    pub bare: bool,
}

/// Parse a complete slash command. Explicit `--name` permits a UUID-like title.
pub fn parse_branch_command(input: &str) -> Result<Option<BranchRequest>, String> {
    let input = input.trim();
    let mut parts = input.splitn(2, char::is_whitespace);
    if !matches!(parts.next(), Some("/branch" | "/fork")) {
        return Ok(None);
    }
    let args = parts.next().unwrap_or_default().trim();
    let mut request = BranchRequest::default();
    if args.is_empty() {
        return Ok(Some(request));
    }
    let mut parts = args.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or_default();
    let rest = parts.next().unwrap_or_default().trim();
    if first == "--name" {
        request.name = Some(branch_name(rest)?.to_owned());
    } else if let Ok(at) = Uuid::parse_str(first) {
        if !matches!(rest, "" | "--before") {
            return Err("Expected /branch <message UUID> [--before]".into());
        }
        request.at = Some(at);
        request.before = rest == "--before";
    } else if first.starts_with("--") || args.split_whitespace().any(|arg| arg == "--before") {
        return Err("Expected /branch [name] or /branch <message UUID> [--before]".into());
    } else {
        request.name = Some(branch_name(args)?.to_owned());
    }
    Ok(Some(request))
}

fn branch_name(raw: &str) -> Result<&str, String> {
    let name = raw.trim();
    if name.is_empty() || name.len() > 4096 || name.chars().any(char::is_control) {
        return Err("Expected a non-empty branch name without control characters (at most 4096 bytes)".into());
    }
    Ok(name)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod file_id {
    use std::{
        ffi::c_void,
        fs::OpenOptions,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        path::Path,
    };
    use windows_sys::Win32::Foundation::HANDLE;

    const DELETE: u32 = 0x0001_0000;
    const FILE_SHARE_ALL: u32 = 0x0000_0001 | 0x0000_0002 | 0x0000_0004;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_DISPOSITION_INFO_CLASS: i32 = 4;

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[repr(C)]
    struct FileDispositionInfo {
        delete_file: u8,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(h_file: HANDLE, lp_file_information: *mut ByHandleFileInformation) -> i32;
        fn SetFileInformationByHandle(
            h_file: HANDLE,
            file_information_class: i32,
            lp_file_information: *const c_void,
            dw_buffer_size: u32,
        ) -> i32;
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct FileObjectId {
        volume_serial: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    fn query_handle(handle: HANDLE) -> Option<(FileObjectId, u32)> {
        let mut info = ByHandleFileInformation::default();
        // SAFETY: `handle` is a live OS file handle borrowed from `std::fs::File`,
        // and `info` is a valid aligned `ByHandleFileInformation` struct.
        let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
        if ok == 0 {
            return None;
        }
        Some((
            FileObjectId {
                volume_serial: info.volume_serial_number,
                file_index_high: info.file_index_high,
                file_index_low: info.file_index_low,
            },
            info.file_attributes,
        ))
    }

    pub(super) fn capture(path: &Path) -> Result<FileObjectId, String> {
        let file = OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_ALL)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|e| format!("Cannot inspect published branch file: {e}"))?;
        let (id, attrs) =
            query_handle(file.as_raw_handle() as HANDLE).ok_or("Cannot read published branch file identity")?;
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err("Published branch file must not be a reparse point".into());
        }
        Ok(id)
    }

    /// Delete `path` via the exact open handle only if it is not a reparse point
    /// and its `(volume_serial, file_index)` still matches `expected`.
    /// Any replacement or uncertain file is preserved untouched.
    pub(super) fn remove_if_same_object(path: &Path, expected: FileObjectId) {
        let Ok(file) = OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_ALL)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        else {
            return;
        };
        let handle = file.as_raw_handle() as HANDLE;
        let Some((actual, attrs)) = query_handle(handle) else {
            return;
        };
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || actual != expected {
            return;
        }
        let disp = FileDispositionInfo { delete_file: 1 };
        // SAFETY: `handle` is open with `DELETE` access and proven to be `expected`.
        unsafe {
            SetFileInformationByHandle(
                handle,
                FILE_DISPOSITION_INFO_CLASS,
                (&disp as *const FileDispositionInfo).cast(),
                std::mem::size_of::<FileDispositionInfo>() as u32,
            );
        }
    }
}

/// RAII guard for a newly created branch transcript. Holds the exclusive
/// destination `.lock` acquired before publication plus the exact OS file
/// identity of the published `.jsonl`, so rollback deletes only that exact
/// file object and preserves any external replacement or uncertain file.
struct BranchRollback {
    _lock: Arc<File>,
    #[cfg(windows)]
    published: Option<(PathBuf, file_id::FileObjectId)>,
    #[cfg(not(windows))]
    published: Option<PathBuf>,
}

impl BranchRollback {
    fn disarm(&mut self) {
        self.published = None;
    }
}

impl Drop for BranchRollback {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some((path, expected_id)) = self.published.take() {
            file_id::remove_if_same_object(&path, expected_id);
        }
        #[cfg(not(windows))]
        let _ = self.published.take();
    }
}

/// A fully opened, validated, and configured target session ready to replace
/// the caller's current session.
///
/// Field drop order matters: `session` drops first (closing its `.jsonl` handle),
/// then `handover` (returning any lent worktree lease to the prior session),
/// then `branch_rollback` (removing only a newly published branch file while
/// still holding its exclusive `.lock`).
#[must_use = "call commit() to finalize the switch, or drop to roll back"]
pub struct PreparedSwitch {
    session: Option<Session>,
    handover: Option<Handover>,
    branch_rollback: Option<BranchRollback>,
    target_path: PathBuf,
    target_launch_root: PathBuf,
    branch_title: Option<String>,
}

impl PreparedSwitch {
    pub fn session(&self) -> &Session {
        self.session.as_ref().expect("PreparedSwitch session present")
    }

    /// Mutable access before `commit()` so callers can run `lifecycle.start`
    /// and roll back cleanly if startup fails.
    pub fn session_mut(&mut self) -> &mut Session {
        self.session.as_mut().expect("PreparedSwitch session present")
    }

    pub fn target_path(&self) -> &Path {
        &self.target_path
    }

    pub fn target_launch_root(&self) -> &Path {
        &self.target_launch_root
    }

    pub fn branch_title(&self) -> Option<&str> {
        self.branch_title.as_deref()
    }

    /// Finalize the switch after the caller is ready to replace the prior session.
    pub fn commit(mut self) -> Session {
        if let Some(rollback) = self.branch_rollback.as_mut() {
            rollback.disarm();
        }
        if let Some(handover) = self.handover.take() {
            handover.commit();
        }
        self.session.take().expect("PreparedSwitch session present")
    }
}

/// Prepare an in-place `/resume` switch to `target_id` in `store_dir`.
///
/// Rechecks that `expected_root` is the current workspace or a verified sibling
/// worktree when `current` is present, validates the target against its own
/// `expected_root` via `History::open` (never bypassing recorded workspace
/// validation or `.lock` ownership), resolves its worktree root via
/// `worktree::switch_root` while `current` is still alive, constructs
/// `Session::with_history`, and runs `configure`.
// Preserve the existing public calling convention.
#[allow(clippy::too_many_arguments)]
pub fn prepare_resume_switch(
    current: Option<&Session>,
    store_dir: &Path,
    target_id: Uuid,
    expected_root: &Path,
    provider: Provider,
    explicit_config: Option<&Path>,
    cancel: Arc<AtomicBool>,
    ui: &mut dyn Ui,
) -> Result<PreparedSwitch, String> {
    prepare_resume_switch_with_options(
        current,
        store_dir,
        target_id,
        expected_root,
        provider,
        explicit_config,
        cancel,
        &SwitchOptions::default(),
        ui,
    )
}

// Keep the legacy arguments explicit and add only the startup options.
#[allow(clippy::too_many_arguments)]
pub fn prepare_resume_switch_with_options(
    current: Option<&Session>,
    store_dir: &Path,
    target_id: Uuid,
    expected_root: &Path,
    provider: Provider,
    explicit_config: Option<&Path>,
    cancel: Arc<AtomicBool>,
    options: &SwitchOptions,
    ui: &mut dyn Ui,
) -> Result<PreparedSwitch, String> {
    if !expected_root.is_absolute() || !expected_root.is_dir() {
        return Err("Target workspace directory is unavailable".into());
    }
    if let Some(active) = current {
        if active.history.id == target_id {
            return Err("Target session is already active".into());
        }
        let mut classifier = RepoClassifier::new(active.history.launch_root(), &cancel)?;
        let relation = classifier.classify(expected_root);
        if !scope_matches(relation, HistoryScope::VerifiedSiblings) {
            return Err(
                "Cannot resume an unrelated project in place; use the All Projects directory handoff instead".into(),
            );
        }
    }
    let target_path = trusted_transcript_path(store_dir, target_id)?;
    if !target_path.is_file() {
        return Err(format!("Session {target_id} was not found in the session store"));
    }

    let history = History::open(&target_path, expected_root, &provider.name, true)?;
    let previous = current.and_then(Session::worktree_lease);
    let (effective_root, handover) = worktree::switch_root(&history, expected_root, previous.as_ref(), &cancel)?;
    let mut next = Session::with_history(effective_root, &target_path, provider, cancel, history)?;
    next.language_options(options.plugin_dirs.clone(), options.bare);
    next.configure_switch(explicit_config, ui)?;

    Ok(PreparedSwitch {
        session: Some(next),
        handover,
        branch_rollback: None,
        target_path,
        target_launch_root: expected_root.to_owned(),
        branch_title: None,
    })
}

/// Prepare an in-place `/branch` switch from the active `current` session.
///
/// Acquires the destination `.lock` exclusively *before* publishing, streams
/// the validated prefix via `fork::copy_prefix` (rejecting `tool_use`/
/// `tool_result` split boundaries and stripping inherited `agent_worktree`
/// rows), binds the active worktree as a consumer via `worktree::bind_branch`,
/// hands over the lease via `worktree::switch_root`, constructs
/// `Session::with_history`, and configures the new session. Dropping
/// `PreparedSwitch` without `commit()` rolls back the lease and removes only
/// the newly published branch file under the exclusive lock.
// Preserve the existing public calling convention.
#[allow(clippy::too_many_arguments)]
pub fn prepare_branch_switch(
    current: &Session,
    store_dir: &Path,
    destination_id: Uuid,
    at_message_uuid: &str,
    before: bool,
    provider: Provider,
    explicit_config: Option<&Path>,
    cancel: Arc<AtomicBool>,
    ui: &mut dyn Ui,
) -> Result<PreparedSwitch, String> {
    let at = Uuid::parse_str(at_message_uuid).map_err(|_| "Invalid branch point or destination")?;
    let request = BranchRequest {
        name: None,
        at: Some(at),
        before,
    };
    prepare_branch_switch_with_options(
        current,
        store_dir,
        destination_id,
        &request,
        provider,
        explicit_config,
        cancel,
        &SwitchOptions::default(),
        ui,
    )
}

// Keep the checked destination, provider and startup inputs explicit.
#[allow(clippy::too_many_arguments)]
pub fn prepare_branch_switch_with_options(
    current: &Session,
    store_dir: &Path,
    destination_id: Uuid,
    request: &BranchRequest,
    provider: Provider,
    explicit_config: Option<&Path>,
    cancel: Arc<AtomicBool>,
    options: &SwitchOptions,
    ui: &mut dyn Ui,
) -> Result<PreparedSwitch, String> {
    let store = validate_store_dir(store_dir)?;
    let from = current.history.id.to_string();
    let to = destination_id.to_string();
    if from == to || (request.before && request.at.is_none()) {
        return Err("Invalid branch point or destination".into());
    }
    let at = match request.at {
        Some(at) => at.to_string(),
        None => latest_branch_point(&current.transcript, &from, &cancel)?,
    };
    let dest_path = store.join(format!("{to}.jsonl"));

    // Reserve destination with History's own lock mechanism before publishing.
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dest_path.with_extension("lock"))
        .map_err(|e| format!("Cannot lock branch destination: {e}"))?;
    lock_file
        .try_lock_exclusive()
        .map_err(|_| "Branch destination is in use by another process")?;
    let lock = Arc::new(lock_file);

    if dest_path.exists() {
        return Err("Branch destination already exists".into());
    }

    let launch_root = current.history.launch_root().to_owned();
    let (title, title_lock) = reserve_branch_title(current, &store, request.name.as_deref(), &cancel)?;
    let staging = tempfile::tempdir_in(&store).map_err(|e| e.to_string())?;
    let candidate = staging.path().join(format!("{to}.jsonl"));
    copy_prefix(
        &current.transcript,
        &candidate,
        &from,
        &to,
        &at,
        request.before,
        true,
        Some(&title),
    )?;

    #[cfg(windows)]
    let published_id = file_id::capture(&candidate)?;

    fs::hard_link(&candidate, &dest_path).map_err(|e| e.to_string())?;
    let rollback = BranchRollback {
        _lock: Arc::clone(&lock),
        #[cfg(windows)]
        published: Some((dest_path.clone(), published_id)),
        #[cfg(not(windows))]
        published: Some(dest_path.clone()),
    };

    drop(title_lock);
    let mut history = History::open_owned(&dest_path, &launch_root, &provider.name, true, Some(lock))?;
    if history.messages.is_empty() {
        return Err("No messages before this point".into());
    }
    worktree::bind_branch(current, &mut history)?;
    let (effective_root, handover) =
        worktree::switch_root(&history, &launch_root, current.worktree_lease().as_ref(), &cancel)?;
    let mut next = Session::with_history(effective_root, &dest_path, provider, cancel, history)?;
    next.language_options(options.plugin_dirs.clone(), options.bare);
    next.configure_switch(explicit_config, ui)?;

    Ok(PreparedSwitch {
        session: Some(next),
        handover,
        branch_rollback: Some(rollback),
        target_path: dest_path,
        target_launch_root: launch_root,
        branch_title: Some(title),
    })
}

fn reserve_branch_title(
    current: &Session,
    store: &Path,
    name: Option<&str>,
    cancel: &AtomicBool,
) -> Result<(String, Option<File>), String> {
    if let Some(name) = name {
        return Ok((branch_name(name)?.to_owned(), None));
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(store.join(".branch-titles.lock"))
        .map_err(|e| format!("Cannot open branch title lock: {e}"))?;
    lock.try_lock_exclusive()
        .map_err(|_| "Another conversation branch is being named; try again")?;
    let (base, titles) = branch_title_parts(store, &current.transcript, current.history.id, cancel)?;
    let title = (1..)
        .map(|n| {
            if n == 1 {
                format!("{base} (Branch)")
            } else {
                format!("{base} (Branch {n})")
            }
        })
        .find(|candidate| !titles.contains(&candidate.to_lowercase()))
        .expect("finite title set");
    Ok((title, Some(lock)))
}
