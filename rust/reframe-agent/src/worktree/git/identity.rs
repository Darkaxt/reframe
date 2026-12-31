//! Windows filesystem identity (volume serial + file index) and reparse-point guards.
//! Uses `kernel32` `CreateFileW` / `GetFileInformationByHandle` directly so we do
//! not require extra `windows-sys` Cargo features.

use serde_json::{json, Value};
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const FILE_SHARE_DELETE: u32 = 0x0000_0004;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

#[repr(C)]
#[derive(Default)]
struct FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[repr(C)]
#[derive(Default)]
struct ByHandleFileInformation {
    dw_file_attributes: u32,
    ft_creation_time: FileTime,
    ft_last_access_time: FileTime,
    ft_last_write_time: FileTime,
    dw_volume_serial_number: u32,
    n_file_size_high: u32,
    n_file_size_low: u32,
    n_number_of_links: u32,
    n_file_index_high: u32,
    n_file_index_low: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *const std::ffi::c_void,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: HANDLE,
    ) -> HANDLE;

    fn GetFileInformationByHandle(h_file: HANDLE, lp_file_information: *mut ByHandleFileInformation) -> i32;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::worktree) struct FileIdentity {
    pub canonical_path: PathBuf,
    pub volume_serial: u32,
    pub file_index_high: u32,
    pub file_index_low: u32,
    pub file_attributes: u32,
    pub is_reparse_point: bool,
}

impl FileIdentity {
    pub(in crate::worktree) fn same_object(&self, other: &Self) -> bool {
        self.volume_serial == other.volume_serial
            && self.file_index_high == other.file_index_high
            && self.file_index_low == other.file_index_low
    }

    pub(in crate::worktree) fn to_value(&self) -> Value {
        json!({
            "canonical_path": self.canonical_path.to_string_lossy(),
            "volume_serial": self.volume_serial,
            "file_index_high": self.file_index_high,
            "file_index_low": self.file_index_low,
            "file_attributes": self.file_attributes,
            "is_reparse_point": self.is_reparse_point,
        })
    }

    pub(in crate::worktree) fn from_value(v: &Value) -> Result<Self, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| "expected file identity JSON object".to_owned())?;
        let canonical_path = obj
            .get("canonical_path")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing canonical_path in file identity".to_owned())?;
        let volume_serial = obj
            .get("volume_serial")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| "missing or invalid volume_serial in file identity".to_owned())?;
        let file_index_high = obj
            .get("file_index_high")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| "missing or invalid file_index_high in file identity".to_owned())?;
        let file_index_low = obj
            .get("file_index_low")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| "missing or invalid file_index_low in file identity".to_owned())?;
        let file_attributes = obj
            .get("file_attributes")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0);
        let is_reparse_point = obj.get("is_reparse_point").and_then(Value::as_bool).unwrap_or(false);
        Ok(Self {
            canonical_path: PathBuf::from(canonical_path),
            volume_serial,
            file_index_high,
            file_index_low,
            file_attributes,
            is_reparse_point,
        })
    }
}

/// Checks whether `path` itself is a Windows reparse point (symlink, junction, etc.)
/// without following it.
pub(in crate::worktree) fn is_reparse_point(path: &Path) -> Result<bool, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("metadata failed for {}: {e}", path.display()))?;
    Ok((meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
}

/// Verifies that no existing path component between `stop_at` (exclusive) and `path` (inclusive)
/// is a Windows reparse point.
pub(in crate::worktree) fn guard_no_reparse_ancestors(path: &Path, stop_at: &Path) -> Result<(), String> {
    let stop_norm = stop_at.canonicalize().unwrap_or_else(|_| stop_at.to_path_buf());
    let mut current = path.to_path_buf();
    loop {
        if let Ok(curr_canon) = current.canonicalize() {
            if curr_canon == stop_norm {
                break;
            }
        }
        if current == stop_at {
            break;
        }
        if current.symlink_metadata().is_ok() && is_reparse_point(&current)? {
            return Err(format!(
                "Refusing to traverse reparse point / symlink at {}",
                current.display()
            ));
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    Ok(())
}

/// Queries the Windows volume serial number and file index for `path`.
/// Uses `FILE_FLAG_OPEN_REPARSE_POINT` on the metadata check so we accurately
/// record whether the path itself is a reparse point, while recording the
/// canonical path and handle identity.
pub(in crate::worktree) fn file_identity(path: &Path) -> Result<FileIdentity, String> {
    let link_reparse = is_reparse_point(path)?;
    let canonical_path = path
        .canonicalize()
        .map_err(|e| format!("canonicalize failed for {}: {e}", path.display()))?;

    let wide: Vec<u16> = canonical_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let flags = FILE_FLAG_BACKUP_SEMANTICS | if link_reparse { FILE_FLAG_OPEN_REPARSE_POINT } else { 0 };

    // SAFETY: `wide` is NUL-terminated UTF-16, and we close the handle before returning.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0, // metadata-only query, no read/write access required
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(format!(
            "CreateFileW failed for {}: {}",
            canonical_path.display(),
            std::io::Error::last_os_error()
        ));
    }

    let mut info = ByHandleFileInformation::default();
    // SAFETY: `handle` is valid and `info` is a properly aligned output buffer.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    let err = if ok == 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    // SAFETY: `handle` is owned exclusively by this function.
    unsafe {
        CloseHandle(handle);
    }

    if let Some(e) = err {
        return Err(format!(
            "GetFileInformationByHandle failed for {}: {e}",
            canonical_path.display()
        ));
    }

    Ok(FileIdentity {
        canonical_path,
        volume_serial: info.dw_volume_serial_number,
        file_index_high: info.n_file_index_high,
        file_index_low: info.n_file_index_low,
        file_attributes: info.dw_file_attributes,
        is_reparse_point: link_reparse || (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0,
    })
}
