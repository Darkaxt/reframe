//! Win32 handle operations for exact marker removal and missing-lock rollback.
#![allow(unsafe_code)]

use super::{capture, check_cancel, io_error, SelectionIdentity};
use std::{
    ffi::c_void,
    fs::{self, File, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    sync::atomic::AtomicBool,
};
use uuid::Uuid;
use windows_sys::Win32::Foundation::HANDLE;

const FILE_DISPOSITION_INFO_CLASS: i32 = 4;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetFileInformationByHandle(file: HANDLE, class: i32, info: *const c_void, size: u32) -> i32;
}

pub(super) fn remove_verified(
    path: &Path,
    selection: &SelectionIdentity,
    nonce: Uuid,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if !fs::symlink_metadata(path).map_err(io_error)?.is_file() {
        return Err("Archive marker is not a regular file".into());
    }
    let file = OpenOptions::new()
        .access_mode(0x8001_0000) // GENERIC_READ | DELETE
        .share_mode(1) // FILE_SHARE_READ; prevent rename, replacement or concurrent writes.
        .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)
        .map_err(io_error)?;
    capture(&file, path)?;
    if selection.read_nonce(&file)? != nonce {
        return Err("Archive marker changed; refresh the selector".into());
    }
    check_cancel(cancel)?;
    delete_handle(&file)
}

/// The newly created lock is never shared until commit or exact rollback.
pub(super) fn create_fork_lock(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .access_mode(0xc001_0000) // GENERIC_READ | GENERIC_WRITE | DELETE
        .share_mode(0)
        .custom_flags(0x0020_0000)
        .open(path)
        .map_err(io_error)
}

pub(super) fn delete_handle(file: &File) -> Result<(), String> {
    // FileDispositionInfo takes FILE_DISPOSITION_INFO, one BOOLEAN (one byte).
    // SAFETY: File owns the live handle with DELETE access, and `delete` is a
    // readable buffer of the size and layout required for class 4.
    let delete = 1u8;
    let result = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as HANDLE,
            FILE_DISPOSITION_INFO_CLASS,
            (&raw const delete).cast(),
            1,
        )
    };
    if result == 0 {
        return Err(io_error(io::Error::last_os_error()));
    }
    Ok(())
}
