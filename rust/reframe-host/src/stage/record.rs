//! Atomic per-thread stage snapshots; serialize writers across host and MCP processes.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Record {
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
    pub pending: Vec<Pending>,
    pub last_error: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct ObservedCriterion {
    pub id: String,
    pub text: String,
    pub ticked: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Pending {
    pub id: String,
    pub arguments: serde_json::Value,
    pub queued_ms: i64,
    pub branch: String,
    pub commit: String,
    pub audit: String,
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

pub(super) fn dir(profile: &Path) -> PathBuf {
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
    let mut file = File::create(&scratch)?;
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

pub(super) fn read(dir: &Path, id: &str) -> io::Result<Record> {
    Ok(serde_json::from_slice(&std::fs::read(path(dir, id)?)?)?)
}

pub(super) fn all(dir: &Path) -> io::Result<Vec<(String, Record)>> {
    let mut records = Vec::new();
    for entry in std::fs::read_dir(dir)?.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Some((id, record)) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|id| Some((id, read(dir, id).ok()?)))
        {
            records.push((id.to_owned(), record));
        }
    }
    Ok(records)
}

fn busy(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(32 | 33))
    }
    #[cfg(not(windows))]
    {
        error.kind() == io::ErrorKind::WouldBlock
    }
}

pub(super) struct Writer<'a> {
    dir: &'a Path,
    _lock: File,
}

impl<'a> Writer<'a> {
    pub fn wait(dir: &'a Path) -> io::Result<Self> {
        let stop = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            match Self::open(dir) {
                Err(error) if busy(&error) && std::time::Instant::now() < stop => {
                    std::thread::sleep(std::time::Duration::from_millis(100))
                }
                result => return result,
            }
        }
    }

    pub fn open(dir: &'a Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        let lock = options.open(dir.join("writer.lock"))?;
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
        Ok(Self { dir, _lock: lock })
    }

    pub fn save(&self, id: &str, record: &Record) -> io::Result<()> {
        let target = path(self.dir, id)?;
        // First, so that no crash leaves an update waiting unseen.
        if !record.pending.is_empty() {
            File::create(self.dir.join(PENDING_MARKER))?;
        }
        replace(&target, &serde_json::to_vec(record)?)
    }

    /// Removes the marker when every record could be read and none has a waiting update.
    pub fn clear_pending_marker(&self) -> io::Result<()> {
        for entry in std::fs::read_dir(self.dir)? {
            let path = entry?.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let record: Record = serde_json::from_slice(&std::fs::read(&path)?)?;
            if !record.pending.is_empty() {
                return Ok(());
            }
        }
        std::fs::remove_file(self.dir.join(PENDING_MARKER))
    }
}
