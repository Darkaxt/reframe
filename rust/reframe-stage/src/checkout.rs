//! Local-only proof of the checkout in which a stage update was queued.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckoutSnapshot {
    Unknown,
    Verified {
        checkout: PathBuf,
        location: Box<Location>,
        head: Head,
        audit: Option<Audit>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    root: Directory,
    git_dir: Directory,
    common_dir: Directory,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Directory {
    path: PathBuf,
    key: [u64; 3],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Head {
    pub(crate) reference: Option<String>,
    pub(crate) oid: String,
}

impl Head {
    pub(crate) fn branch(&self) -> &str {
        self.reference
            .as_deref()
            .and_then(|name| name.strip_prefix("refs/heads/"))
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Audit {
    pub(crate) verdict: String,
    pub(crate) oid: String,
}

pub(crate) fn oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn read_head(mut git: impl FnMut(&[&str]) -> Option<String>) -> Option<Head> {
    let mut read = || {
        let name = git(&["rev-parse", "--symbolic-full-name", "HEAD"])?;
        let reference = match name.as_str() {
            "HEAD" => None,
            name if name.starts_with("refs/") => Some(name.to_owned()),
            _ => return None,
        };
        let oid = git(&["rev-parse", "--verify", "HEAD^{commit}"]).filter(|text| self::oid(text))?;
        Some(Head { reference, oid })
    };
    let head = read()?;
    (read().as_ref() == Some(&head)).then_some(head)
}

impl Location {
    /// Observe the local worktree, administrative Git directory and shared repository directory.
    /// Keep this value local: it contains canonical filesystem paths.
    pub fn observe(checkout: &Path) -> Option<Self> {
        if !checkout.is_absolute() {
            return None;
        }
        Self::read(|args| crate::facts::git(checkout, args, 500))
    }

    fn read(mut git: impl FnMut(&[&str]) -> Option<String>) -> Option<Self> {
        let paths = git(&[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
        ])?;
        let mut lines = paths.lines();
        let root = Directory::read(Path::new(lines.next()?))?;
        let git_dir = Directory::read(Path::new(lines.next()?))?;
        let common_dir = Directory::read(Path::new(lines.next()?))?;
        lines.next().is_none().then_some(Self {
            root,
            git_dir,
            common_dir,
        })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root.path
    }
}

impl Directory {
    fn read(path: &Path) -> Option<Self> {
        if !path.is_absolute() {
            return None;
        }
        let path = path.canonicalize().ok()?;
        let key = directory_key(&path)?;
        Some(Self { path, key })
    }
}

#[cfg(windows)]
fn directory_key(path: &Path) -> Option<[u64; 3]> {
    use std::{
        fs::OpenOptions,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    };

    #[repr(C)]
    struct FileInformation {
        attributes: u32,
        creation_time: [u32; 2],
        access_time: [u32; 2],
        write_time: [u32; 2],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(handle: std::os::windows::io::RawHandle, info: *mut FileInformation) -> i32;
    }

    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS allows directory handles.
        .open(path)
        .ok()?;
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: the owned file keeps the handle live and the output has the Win32 layout.
    let info = unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) == 0 {
            return None;
        }
        info.assume_init()
    };
    let index = (u64::from(info.index_high) << 32) | u64::from(info.index_low);
    let created = (u64::from(info.creation_time[1]) << 32) | u64::from(info.creation_time[0]);
    (info.attributes & 0x10 != 0 && index != 0).then_some([u64::from(info.volume), index, created])
}

#[cfg(unix)]
fn directory_key(path: &Path) -> Option<[u64; 3]> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.metadata().ok()?;
    meta.is_dir().then_some([meta.dev(), meta.ino(), 0])
}

#[cfg(not(any(windows, unix)))]
fn directory_key(_path: &Path) -> Option<[u64; 3]> {
    None
}
