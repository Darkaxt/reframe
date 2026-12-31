//! File identity follows the actual open handle, not a second open of a claimed path.
use reframe_stage::authority::{FileIdentity, IdentityObserver};
use std::{fs::File, path::Path};

/// The host and recovery use the same local Windows identity observer.
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsIdentityObserver;

impl IdentityObserver for WindowsIdentityObserver {
    fn observe(&self, path: &Path) -> Result<FileIdentity, String> {
        observe(path)
    }
}

/// A substituted path cannot establish provenance for an already opened object.
pub(crate) fn capture(file: &File, path: &Path) -> Result<FileIdentity, String> {
    let actual = from_file(file)?;
    let named = observe(path)?;
    if actual.canonical_path != named.canonical_path || !actual.same_object(&named) {
        return Err("The stage history path does not name its open file".into());
    }
    Ok(actual)
}

/// Requires both the open object and its current directory entry to match the captured identity.
pub(crate) fn revalidate(file: &File, original: &FileIdentity) -> Result<(), String> {
    let opened = from_file(file)?;
    let named = observe(&original.canonical_path)?;
    if opened.canonical_path != original.canonical_path
        || named.canonical_path != original.canonical_path
        || !original.same_object(&opened)
        || !original.same_object(&named)
    {
        return Err("The original stage history was moved, copied or replaced".into());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn from_file(_: &File) -> Result<FileIdentity, String> {
    Err("Stage authority needs a Windows file identity".into())
}

#[cfg(not(windows))]
fn observe(_: &Path) -> Result<FileIdentity, String> {
    Err("Stage authority needs a Windows file identity".into())
}

#[cfg(windows)]
pub(crate) use native::from_file;
#[cfg(windows)]
use native::observe;

#[cfg(windows)]
#[allow(unsafe_code)]
mod native {
    use super::*;
    use std::{
        ffi::OsString,
        fs::{self, OpenOptions},
        io,
        os::windows::{
            ffi::OsStringExt,
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
        path::Component,
    };
    use windows_sys::Win32::Foundation::HANDLE;

    const SHARE_ALL: u32 = 7;
    const DIRECTORY: u32 = 0x10;
    const REPARSE: u32 = 0x400;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const MAX_PATH_UNITS: u32 = 32_768;

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct FileInformation {
        attributes: u32,
        created: FileTime,
        accessed: FileTime,
        written: FileTime,
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(file: HANDLE, info: *mut FileInformation) -> i32;
        fn GetFinalPathNameByHandleW(file: HANDLE, path: *mut u16, count: u32, flags: u32) -> u32;
    }

    pub(crate) fn from_file(file: &File) -> Result<FileIdentity, String> {
        let handle = file.as_raw_handle() as HANDLE;
        let mut info = FileInformation::default();
        // SAFETY: the File owns a valid handle and info is the writable Win32 structure.
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        if info.attributes & REPARSE != 0 || info.attributes & DIRECTORY == 0 && info.links != 1 {
            return Err("Stage authority refuses reparse points and multiply linked history".into());
        }
        if info.volume == 0 && info.index_high == 0 && info.index_low == 0 {
            return Err("Windows did not provide a stable file identity".into());
        }
        // SAFETY: Windows documents a null buffer and zero count for querying buffer length.
        let count = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, 0) };
        if count == 0 || count > MAX_PATH_UNITS {
            return Err("Cannot resolve the final path of the open stage object".into());
        }
        let mut path = vec![0; count as usize];
        // SAFETY: path contains count writable u16s and handle remains live through this call.
        let n = unsafe { GetFinalPathNameByHandleW(handle, path.as_mut_ptr(), count, 0) };
        if n == 0 || n >= count {
            return Err("The open stage object's final path became unavailable".into());
        }
        let canonical_path = std::path::PathBuf::from(OsString::from_wide(&path[..n as usize]));
        if !canonical_path.is_absolute() {
            return Err("Windows did not return an absolute stage path".into());
        }
        Ok(FileIdentity {
            canonical_path,
            volume_serial: info.volume,
            file_index_high: info.index_high,
            file_index_low: info.index_low,
            file_attributes: info.attributes,
            is_reparse_point: false,
        })
    }

    pub(super) fn observe(path: &Path) -> Result<FileIdentity, String> {
        if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err("Stage identity requires an absolute path without parent traversal".into());
        }
        let check = || {
            for ancestor in path.ancestors() {
                let meta = fs::symlink_metadata(ancestor).map_err(|e| e.to_string())?;
                if meta.file_attributes() & REPARSE != 0 {
                    return Err("Stage identity refuses a redirected path".to_owned());
                }
            }
            Ok(())
        };
        check()?;
        // Access mode zero requests metadata only. The history's `.lock` is a different file;
        // probing the data handle does not open or acquire its exclusive writer lock.
        let file = OpenOptions::new()
            .access_mode(0)
            .share_mode(SHARE_ALL)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(path)
            .map_err(|e| e.to_string())?;
        let identity = from_file(&file)?;
        check()?;
        if fs::canonicalize(path).map_err(|e| e.to_string())? != identity.canonical_path {
            return Err("Stage identity path changed while it was inspected".into());
        }
        Ok(identity)
    }
}
