//! Named events of Windows: one process makes one and looks whether another has signalled it.

use std::ffi::OsStr;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr;

use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
};

/// It is there as long as this is kept.
#[derive(Debug)]
pub struct Event(OwnedHandle);

impl Event {
    /// Makes one that is not signalled, and stays signalled once it is.
    pub fn create(name: &str) -> io::Result<Self> {
        let name = crate::wide_z(OsStr::new(name));
        // SAFETY: no security attributes, and the name is a NUL-terminated string that outlives the call.
        let handle = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is a new one that nothing else owns.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle) }))
    }

    pub fn is_signalled(&self) -> bool {
        // SAFETY: the handle is open as long as self is; a wait of 0 returns at once.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }
}

/// Signals the event of this name, if there is one. Reframe's window does it on its own (Deliveries.cs); here it stands in
/// for that in the tests.
pub fn signal(name: &str) -> bool {
    let name = crate::wide_z(OsStr::new(name));
    // SAFETY: the name is a NUL-terminated string that outlives the call.
    let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    // SAFETY: the handle was opened above and is closed once, here.
    unsafe {
        let set = SetEvent(handle) != 0;
        CloseHandle(handle);
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_stays_signalled_and_goes_with_its_owner() {
        let name = format!("Local\\reframe-event-test-{}", std::process::id());
        assert!(!signal(&name));
        let event = Event::create(&name).unwrap();
        assert!(!event.is_signalled());
        assert!(signal(&name));
        assert!(event.is_signalled() && event.is_signalled());
        drop(event);
        assert!(!signal(&name));
    }
}
