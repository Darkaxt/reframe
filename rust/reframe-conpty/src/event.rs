//! Named events of Windows, used as a sign between processes of the user: one that is there says something, whatever its
//! state, until its maker closes it or ends.

use std::ffi::OsStr;
use std::io;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{CreateEventW, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE};

/// Whether an event of this name is there.
pub fn exists(name: &str) -> bool {
    let name = crate::wide_z(OsStr::new(name));
    // SAFETY: the name is a NUL-terminated string that outlives the call.
    let handle = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: the handle was opened above and is closed once, here.
    unsafe { CloseHandle(handle) };
    true
}

/// Makes one: it is there as long as the handle.
pub fn create(name: &str) -> io::Result<OwnedHandle> {
    let name = crate::wide_z(OsStr::new(name));
    // SAFETY: no security attributes, and the name is a NUL-terminated string that outlives the call.
    let handle = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is a new one that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_is_there_as_long_as_its_handle() {
        let name = format!("Local\\reframe-event-test-{}", std::process::id());
        assert!(!exists(&name));
        let held = create(&name).unwrap();
        assert!(exists(&name));
        drop(held);
        assert!(!exists(&name));
    }
}
