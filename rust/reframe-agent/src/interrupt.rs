//! Interrupt only synchronous provider I/O on this turn's Windows worker.
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::Mutex,
};
use windows_sys::Win32::System::{
    Threading::{GetCurrentThreadId, OpenThread, THREAD_TERMINATE},
    IO::CancelSynchronousIo,
};

#[derive(Default)]
pub struct Pending(Mutex<Option<OwnedHandle>>);
pub struct Request<'a>(&'a Pending);
impl Pending {
    pub fn enter(&self) -> Result<Request<'_>, String> {
        // SAFETY: this is the calling thread, still alive. CancelSynchronousIo
        // requires THREAD_TERMINATE; no process or other worker is targeted.
        let raw = unsafe { OpenThread(THREAD_TERMINATE, 0, GetCurrentThreadId()) };
        if raw.is_null() {
            return Err("Could not register provider cancellation".into());
        }
        // SAFETY: OpenThread returned a new, non-null, exclusively owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        Ok(Request(self))
    }
    pub fn cancel(&self) {
        if let Some(thread) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            // SAFETY: the lock keeps this exact handle alive and prevents the
            // request guard from completing until cancellation has been issued.
            unsafe {
                CancelSynchronousIo(thread.as_raw_handle());
            }
        }
    }
}
impl Drop for Request<'_> {
    fn drop(&mut self) {
        self.0 .0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}
