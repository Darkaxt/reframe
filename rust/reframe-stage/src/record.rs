//! Atomic per-thread stage snapshots; serialize writers across host and MCP processes.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Record {
    pub issue: String,
    pub title: String,
    pub url: String,
    pub open: bool,
    /// GitHub said the stage was completed. `open` is also false when the issue cannot be used, or was never read.
    pub closed: bool,
    pub blocked: bool,
    pub private: Option<bool>,
    pub body: String,
    pub decisions: Vec<String>,
    pub checkout: PathBuf,
    pub branch: String,
    pub commit: String,
    pub updated_ms: i64,
    pub owner_epoch: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session_owner: Option<crate::writer::SessionOwner>,
    pub pending: Vec<Pending>,
    pub last_error: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ObservedCriterion {
    pub id: String,
    pub text: String,
    pub ticked: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Pending {
    pub id: String,
    pub arguments: serde_json::Value,
    pub queued_ms: i64,
    pub branch: String,
    pub commit: String,
    pub audit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_snapshot: Option<crate::checkout::CheckoutSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session_origin: Option<crate::writer::SessionOrigin>,
    pub captions: BTreeMap<String, String>,
    pub criteria: Option<Vec<ObservedCriterion>>,
    pub mentioned_threads: Vec<String>,
    /// Its body write was begun: it is sent as it is, never replaced by a later update.
    pub started: bool,
}

const PENDING_MARKER: &str = "pending.flag";

pub(super) fn has_pending_marker(dir: &Path) -> bool {
    dir.join(PENDING_MARKER).exists()
}

pub fn dir(profile: &Path) -> PathBuf {
    profile.join("stages")
}

/// What a thread was last reminded about (reminder.rs). Beside the records, as only the host writes it: it does not wait
/// for the writers' lock, which an update of any stage holds while it talks to GitHub.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Reminded {
    /// Per stage, the commit of the update it was reminded about.
    pub commits: BTreeMap<String, String>,
    pub ms: i64,
}

impl Reminded {
    fn dir(stages: &Path) -> PathBuf {
        stages.join("reminded")
    }

    /// Empty when there is none; an unreadable one is an error, so that no thread is asked at every stop.
    pub fn read(stages: &Path, id: &str) -> io::Result<Self> {
        match std::fs::read(path(&Self::dir(stages), id)?) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, stages: &Path, id: &str) -> io::Result<()> {
        let dir = Self::dir(stages);
        std::fs::create_dir_all(&dir)?;
        replace(&path(&dir, id)?, &serde_json::to_vec(self)?)
    }
}

fn replace(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let scratch = target.with_extension("pending");
    existing_or_missing(&scratch, false)?;
    let mut options = OpenOptions::new();
    options.write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let mut file = options.open(&scratch)?;
    safe_metadata(&file.metadata()?, false)?;
    file.set_len(0)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(scratch, target)
}

fn path(dir: &Path, id: &str) -> io::Result<PathBuf> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid thread ID"));
    }
    Ok(dir.join(format!("{id}.json")))
}

fn safe_metadata(meta: &std::fs::Metadata, directory: bool) -> io::Result<()> {
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let reparse = false;
    if reparse || meta.file_type().is_symlink() || if directory { !meta.is_dir() } else { !meta.is_file() } {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Redirected or invalid stage path",
        ));
    }
    Ok(())
}

fn check_path(path: &Path, directory: bool) -> io::Result<()> {
    safe_metadata(&std::fs::symlink_metadata(path)?, directory)
}

fn existing_or_missing(path: &Path, directory: bool) -> io::Result<()> {
    match check_path(path, directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn check_stage_dir(dir: &Path) -> io::Result<()> {
    if let Some(profile) = dir.parent().filter(|path| !path.as_os_str().is_empty()) {
        check_path(profile, true)?;
    }
    check_path(dir, true)
}

fn read_leaf(target: &Path) -> io::Result<Record> {
    use std::io::Read;
    check_path(target, false)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT: don't follow a swapped leaf.
    }
    let mut file = options.open(target)?;
    safe_metadata(&file.metadata()?, false)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn read(dir: &Path, id: &str) -> io::Result<Record> {
    check_stage_dir(dir)?;
    read_leaf(&path(dir, id)?)
}

pub(super) fn all(dir: &Path) -> io::Result<Vec<(String, Record)>> {
    check_stage_dir(dir)?;
    let mut records = Vec::new();
    for entry in std::fs::read_dir(dir)?.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Some(id) = path.file_stem().and_then(|s| s.to_str()) {
            check_path(&path, false)?;
            if let Ok(record) = read(dir, id) {
                records.push((id.to_owned(), record));
            }
        }
    }
    Ok(records)
}

/// An ownership decision must not turn a corrupt record into an absent owner.
pub(super) fn all_strict(dir: &Path) -> io::Result<Vec<(String, Record)>> {
    check_stage_dir(dir)?;
    let mut records = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let target = entry.path();
        if target.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let id = target
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid stage record name"))?;
        let validated = path(dir, id)?;
        records.push((id.to_owned(), read_leaf(&validated)?));
    }
    Ok(records)
}

pub(crate) fn lock_busy(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(32 | 33))
    }
    #[cfg(not(windows))]
    {
        error.kind() == io::ErrorKind::WouldBlock
    }
}

pub(crate) fn lock_exclusive(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let lock = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
        }
        // LOCK_EX | LOCK_NB; released by close even if the writer dies.
        if unsafe { flock(lock.as_raw_fd(), 2 | 4) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(lock)
}

pub struct Writer<'a> {
    dir: &'a Path,
    _lock: File,
}

impl<'a> Writer<'a> {
    pub fn dir(&self) -> &Path {
        self.dir
    }

    pub fn wait(dir: &'a Path) -> io::Result<Self> {
        let stop = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            match Self::open(dir) {
                Err(error) if lock_busy(&error) && std::time::Instant::now() < stop => {
                    std::thread::sleep(std::time::Duration::from_millis(100))
                }
                result => return result,
            }
        }
    }

    pub fn open(dir: &'a Path) -> io::Result<Self> {
        if let Some(profile) = dir.parent().filter(|path| !path.as_os_str().is_empty()) {
            existing_or_missing(profile, true)?;
        }
        existing_or_missing(dir, true)?;
        std::fs::create_dir_all(dir)?;
        check_stage_dir(dir)?;
        let lock_path = dir.join("writer.lock");
        existing_or_missing(&lock_path, false)?;
        let lock = lock_exclusive(&lock_path)?;
        Ok(Self { dir, _lock: lock })
    }

    pub fn save(&self, id: &str, record: &Record) -> io::Result<()> {
        check_stage_dir(self.dir)?;
        let target = path(self.dir, id)?;
        existing_or_missing(&target, false)?;
        // First, so that no crash leaves an update waiting unseen.
        if !record.pending.is_empty() {
            let marker = self.dir.join(PENDING_MARKER);
            existing_or_missing(&marker, false)?;
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(marker)?;
        }
        replace(&target, &serde_json::to_vec(record)?)
    }

    /// Removes the marker when every record could be read and none has a waiting update.
    pub fn clear_pending_marker(&self) -> io::Result<()> {
        if all_strict(self.dir)?.iter().any(|(_, entry)| !entry.pending.is_empty()) {
            return Ok(());
        }
        let marker = self.dir.join(PENDING_MARKER);
        check_path(&marker, false)?;
        std::fs::remove_file(marker)
    }
}
