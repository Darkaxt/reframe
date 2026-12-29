//! Windows handles that keep a checked path in place while it is used, and delete by handle, never by name.
use std::{
    ffi::c_void,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
};

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const DELETE: u32 = 0x0001_0000;
const FILE_DISPOSITION_INFO: i32 = 4;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetFileInformationByHandle(file: *mut c_void, class: i32, info: *const c_void, size: u32) -> i32;
}

/// Directories from the session storage root to the result folder. Without delete sharing
/// none of them can be renamed, removed or replaced until this is dropped.
pub(super) struct Folder {
    pub(super) path: PathBuf,
    handles: Vec<File>,
}

impl Folder {
    pub(super) fn open(root: &Path, children: &[&str], create: bool) -> Result<Self, String> {
        let mut folder = Self {
            path: root.to_path_buf(),
            handles: Vec::new(),
        };
        folder.hold()?;
        for child in children {
            folder.path.push(child);
            if create {
                match fs::create_dir(&folder.path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) => return Err("Cannot create session result directory".into()),
                }
            }
            folder.hold()?;
        }
        Ok(folder)
    }

    fn hold(&mut self) -> Result<(), String> {
        // Read access is needed for the share mode to count; a link itself is opened, not its target.
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.path)
            .map_err(|_| "Cannot open session result directory")?;
        self.handles.push(handle);
        self.check()
    }

    /// An empty directory can become a junction in place, so publication checks again once it is not empty.
    pub(super) fn check(&self) -> Result<(), String> {
        for handle in &self.handles {
            let meta = handle.metadata().map_err(|_| "Cannot inspect session storage")?;
            if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err("Session storage must not be a link or junction".into());
            }
        }
        Ok(())
    }
}

fn regular(file: &File) -> bool {
    file.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}

/// Opens an existing file, never through a link. Nobody can write, rename or delete it until this is dropped.
pub(super) fn content(path: &Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()
        .filter(regular)
}

/// A file nobody else can open, rename or replace. A new one is deleted by exact handle when dropped, unless kept.
pub(super) struct Part {
    file: File,
    keep: bool,
}

impl Part {
    pub(super) fn create(path: &Path) -> Result<Self, String> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE | DELETE)
            .share_mode(0)
            .open(path)
            .map_err(|_| "Could not create the resource file")?;
        Ok(Self { file, keep: false })
    }

    /// Takes over a file left by an interrupted save. Fails while its writer still lives, and never deletes
    /// it unless told to.
    pub(super) fn reopen(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if !regular(&file) {
            return Err(io::Error::other("Not a regular file"));
        }
        Ok(Self { file, keep: true })
    }

    pub(super) fn read(&mut self, max: usize) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        (&mut self.file)
            .take(max as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()
            .filter(|_| bytes.len() <= max)?;
        Some(bytes)
    }

    pub(super) fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.file
            .write_all(bytes)
            .map_err(|_| "Could not write the resource file".into())
    }

    pub(super) fn sync(&self) -> Result<(), String> {
        self.file
            .sync_all()
            .map_err(|_| "Could not write the resource file".into())
    }

    pub(super) fn keep(mut self) {
        self.keep = true;
    }

    /// Deletes this exact file when the handle closes, which is on return.
    pub(super) fn discard(mut self) -> Result<(), String> {
        if !self.delete() {
            return Err("Could not remove an unfinished resource file".into());
        }
        self.keep = true;
        Ok(())
    }

    fn delete(&self) -> bool {
        // FILE_DISPOSITION_INFO is one BOOLEAN. Windows deletes the file when this handle closes.
        let delete = 1u8;
        // SAFETY: the handle is open and owned here; info points to size readable bytes for the synchronous call.
        let done = unsafe {
            SetFileInformationByHandle(
                self.file.as_raw_handle(),
                FILE_DISPOSITION_INFO,
                (&raw const delete).cast(),
                1,
            )
        };
        done != 0
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.keep {
            self.delete();
        }
    }
}
