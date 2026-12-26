//! Atomic per-thread stage snapshots; serialize writers across host and MCP processes.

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
    pub body: String,
    pub decisions: Vec<String>,
    pub checkout: PathBuf,
    pub branch: String,
    pub commit: String,
    pub updated_ms: i64,
    pub owner_epoch: u64,
    pub reminded: bool,
    pub pending: Vec<Pending>,
    pub last_error: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Pending {
    pub id: String,
    pub arguments: serde_json::Value,
    pub queued_ms: i64,
}

pub(super) fn dir(profile: &Path) -> PathBuf {
    profile.join("stages")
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
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Some(id) = path.file_stem().and_then(|s| s.to_str()) {
            records.push((id.to_owned(), read(dir, id)?));
        }
    }
    Ok(records)
}

pub(super) struct Writer<'a> {
    dir: &'a Path,
    _lock: File,
}

impl<'a> Writer<'a> {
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
        let scratch = target.with_extension("pending");
        let mut file = File::create(&scratch)?;
        file.write_all(&serde_json::to_vec(record)?)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(scratch, target)
    }
}
