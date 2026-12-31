//! Handle-relative access for the two setup copies. Never resolve a checked child by pathname again.

use super::FileIdentity;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle},
};
use std::path::{Component, Path, Prefix};
use std::ptr;
use windows_sys::Win32::Foundation::HANDLE;

const READ_DATA: u32 = 0x0001; // FILE_LIST_DIRECTORY for directories
const WRITE_DATA: u32 = 0x0002;
const TRAVERSE: u32 = 0x0020;
const READ_ATTRIBUTES: u32 = 0x0080;
const SYNCHRONIZE: u32 = 0x0010_0000;
const SHARE_READ: u32 = 1;
const DIRECTORY: u32 = 0x0010;
const DEVICE: u32 = 0x0040;
const REPARSE: u32 = 0x0400;
const OPEN: u32 = 1;
const CREATE: u32 = 2;
const OPEN_IF: u32 = 3;
const DIRECTORY_FILE: u32 = 1;
const NON_DIRECTORY_FILE: u32 = 0x0040;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const DONT_REPARSE: u32 = 0x1000;
const CASE_INSENSITIVE: u32 = 0x40;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const DRIVE_FIXED: u32 = 3;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: HANDLE,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *const std::ffi::c_void,
    security_quality_of_service: *const std::ffi::c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status_or_pointer: usize,
    information: usize,
}

#[derive(Default)]
#[repr(C)]
struct FileInformation {
    attributes: u32,
    creation: [u32; 2],
    access: [u32; 2],
    write: [u32; 2],
    volume_serial: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        handle: *mut HANDLE,
        access: u32,
        attributes: *const ObjectAttributes,
        status: *mut IoStatusBlock,
        allocation_size: *const i64,
        file_attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea_buffer: *const std::ffi::c_void,
        ea_length: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    // Same native ABI as git::identity; its equivalent output struct is private.
    #[allow(clashing_extern_declarations)]
    fn GetFileInformationByHandle(handle: HANDLE, info: *mut FileInformation) -> i32;
    fn GetDriveTypeW(root: *const u16) -> u32;
}

fn refuse(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}

fn checked_info(file: &File, directory: bool) -> io::Result<FileInformation> {
    let mut info = FileInformation::default();
    // SAFETY: File owns the live handle and info is an appropriately sized output buffer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.attributes & (REPARSE | DEVICE) != 0 || (info.attributes & DIRECTORY != 0) != directory {
        return Err(refuse("Refusing reparse point or unexpected file type"));
    }
    if !directory && info.links != 1 {
        return Err(refuse("Refusing file with an unexpected hard-link count"));
    }
    Ok(info)
}

fn open_child(parent: &File, name: &OsStr, directory: bool, disposition: u32, write: bool) -> io::Result<File> {
    let wide: Vec<u16> = name.encode_wide().collect();
    if wide.is_empty()
        || wide.iter().any(|&c| matches!(c, 0 | 47 | 58 | 92))
        || matches!(name.to_str(), Some("." | ".."))
    {
        return Err(refuse("Refusing unsafe Windows path component"));
    }
    let length = u16::try_from(wide.len() * 2).map_err(|_| refuse("Path component too long"))?;
    let name = UnicodeString {
        length,
        maximum_length: length,
        buffer: wide.as_ptr(),
    };
    let attrs = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: parent.as_raw_handle(),
        object_name: &name,
        attributes: DONT_REPARSE | CASE_INSENSITIVE,
        security_descriptor: ptr::null(),
        security_quality_of_service: ptr::null(),
    };
    let mut status = IoStatusBlock {
        status_or_pointer: 0,
        information: 0,
    };
    let mut handle = ptr::null_mut();
    let access = match (write, directory) {
        (true, _) => WRITE_DATA,
        (false, true) => READ_DATA | TRAVERSE,
        (false, false) => READ_DATA,
    };
    let kind = if directory { DIRECTORY_FILE } else { NON_DIRECTORY_FILE };
    // SAFETY: All buffers and the parent handle remain valid for this synchronous call.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access | READ_ATTRIBUTES | SYNCHRONIZE,
            &attrs,
            &mut status,
            ptr::null(),
            0,
            if write { 0 } else { SHARE_READ },
            disposition,
            kind | OPEN_REPARSE_POINT | SYNCHRONOUS_IO_NONALERT,
            ptr::null(),
            0,
        )
    };
    if result < 0 {
        // SAFETY: This function converts an NTSTATUS value and does not dereference pointers.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(result) } as i32
        ));
    }
    if handle.is_null() || handle as isize == -1 {
        return Err(refuse("Opening path component returned no handle"));
    }
    // SAFETY: Successful NtCreateFile transferred ownership of the handle.
    let file = unsafe { File::from_raw_handle(handle) };
    checked_info(&file, directory)?;
    Ok(file)
}

struct DirectoryChain(Vec<File>);

impl DirectoryChain {
    fn open_root(path: &Path) -> io::Result<Self> {
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            return Err(refuse("Expected an absolute drive path"));
        };
        let drive_letter = match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => return Err(refuse("Expected an absolute drive path")),
        };
        if components.next() != Some(Component::RootDir) {
            return Err(refuse("Expected an absolute drive path"));
        }
        // Append to the original prefix without reinterpreting a rooted path operand.
        let mut root = prefix.as_os_str().to_os_string();
        root.push("\\");
        let dos_root = [u16::from(drive_letter), b':' as u16, b'\\' as u16, 0];
        // SAFETY: dos_root is a NUL-terminated drive root, as required by GetDriveTypeW.
        if unsafe { GetDriveTypeW(dos_root.as_ptr()) } != DRIVE_FIXED {
            return Err(refuse("Guarded setup requires a local fixed drive"));
        }
        let drive = OpenOptions::new()
            .access_mode(READ_DATA | READ_ATTRIBUTES | TRAVERSE)
            .share_mode(SHARE_READ)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(root)?;
        checked_info(&drive, true)?;
        let mut chain = Self(vec![drive]);
        for component in components {
            chain.push(component, OPEN)?;
        }
        Ok(chain)
    }

    fn last(&self) -> &File {
        self.0.last().expect("directory chain starts with a drive handle")
    }

    fn push(&mut self, component: Component<'_>, disposition: u32) -> io::Result<()> {
        let Component::Normal(name) = component else {
            return Err(refuse("Expected a normal directory component"));
        };
        let child = open_child(self.last(), name, true, disposition, false)?;
        self.0.push(child);
        Ok(())
    }
}

pub(super) struct GuardedTree(DirectoryChain);

impl GuardedTree {
    pub(super) fn open(expected: &FileIdentity) -> io::Result<Self> {
        let chain = DirectoryChain::open_root(&expected.canonical_path)?;
        let info = checked_info(chain.last(), true)?;
        if expected.is_reparse_point
            || (info.volume_serial, info.index_high, info.index_low)
                != (
                    expected.volume_serial,
                    expected.file_index_high,
                    expected.file_index_low,
                )
        {
            return Err(refuse("Selected root identity changed before setup"));
        }
        Ok(Self(chain))
    }

    fn parent<'path>(&self, path: &'path Path, disposition: u32) -> io::Result<(Vec<File>, &'path OsStr)> {
        let mut components = path.components().peekable();
        let mut chain = Vec::new();
        while let Some(Component::Normal(name)) = components.next() {
            if components.peek().is_none() {
                return Ok((chain, name));
            }
            let parent = chain.last().unwrap_or_else(|| self.0.last());
            chain.push(open_child(parent, name, true, disposition, false)?);
        }
        Err(refuse("Expected a nonempty relative setup path"))
    }

    pub(super) fn open_root_file(&self, name: &str) -> io::Result<File> {
        open_child(self.0.last(), OsStr::new(name), false, OPEN, false)
    }

    pub(super) fn copy_to(&self, destination: &Self, rel: &Path) -> io::Result<bool> {
        let (source_parents, leaf) = match self.parent(rel, OPEN) {
            Ok(parts) => parts,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let source_parent = source_parents.last().unwrap_or_else(|| self.0.last());
        let mut source_file = match open_child(source_parent, leaf, false, OPEN, false) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let (dest_parents, leaf) = destination.parent(rel, OPEN_IF)?;
        let dest_parent = dest_parents.last().unwrap_or_else(|| destination.0.last());
        let mut dest_file = match open_child(dest_parent, leaf, false, CREATE, true) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            Err(e) => return Err(e),
        };
        // Both chains and the checked leaves stay open until the transfer is finished.
        // Never remove by pathname on an error; leave the incomplete entry for inspection.
        io::copy(&mut source_file, &mut dest_file)
            .map_err(|e| io::Error::new(e.kind(), format!("Transfer failed; destination may be incomplete: {e}")))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::git::identity::file_identity;
    use std::fs;

    fn guarded(path: &Path) -> GuardedTree {
        GuardedTree::open(&file_identity(path).unwrap()).unwrap()
    }

    #[test]
    fn guarded_copy_preserves_an_intervening_destination_file() {
        let source = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let rel = Path::new("item");
        fs::write(source.path().join(rel), b"source").unwrap();
        let src = guarded(source.path());
        let dst = guarded(dest.path());
        let target = dest.path().join(rel);
        assert!(!target.exists());
        fs::write(&target, b"intervening file").unwrap();
        assert!(!src.copy_to(&dst, rel).unwrap());
        assert_eq!(fs::read(target).unwrap(), b"intervening file");
    }

    #[test]
    fn guarded_parent_creation_keeps_the_entire_chain_pinned() {
        let dest = tempfile::tempdir().unwrap();
        let dst = guarded(dest.path());
        let rel = Path::new("outer/inner/item");
        let (chain, leaf) = dst.parent(rel, OPEN_IF).unwrap();
        // MoveFileEx also needs access to the destination parent. Release the
        // root guard so the rename tests the child chain's pins in isolation.
        drop(dst);
        let outer = dest.path().join("outer");
        let moved = dest.path().join("moved");
        assert!(fs::rename(&outer, &moved).is_err());
        assert!(!moved.exists());
        let file = open_child(chain.last().unwrap(), leaf, false, CREATE, true).unwrap();
        drop(file);
        assert!(dest.path().join(rel).is_file());
        drop(chain);
        fs::rename(&outer, &moved).unwrap();
        assert!(moved.join("inner/item").is_file());
    }

    #[test]
    fn guarded_root_rejects_an_ordinary_directory_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("checkout");
        fs::create_dir(&root).unwrap();
        let approved = file_identity(&root).unwrap();
        fs::rename(&root, dir.path().join("original")).unwrap();
        fs::create_dir(&root).unwrap();
        assert!(GuardedTree::open(&approved).is_err());
    }
}
