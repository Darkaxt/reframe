//! A private Windows job per tool, command hook or stdio server. Not a sandbox.
use std::{
    io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{ChildExt, CommandExt},
    },
    process::{Child, Command},
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Threading::{ResumeThread, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED},
    },
};

pub(crate) struct OwnedChild(pub Child, OwnedHandle);

impl OwnedChild {
    pub fn spawn(cmd: &mut Command) -> io::Result<Self> {
        Self::spawn_limited(cmd, 0)
    }

    pub fn spawn_limited(cmd: &mut Command, memory: usize) -> io::Result<Self> {
        // SAFETY: unnamed, non-inheritable job. Own the sole handle immediately.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if memory != 0 {
            limits.BasicLimitInformation.LimitFlags |=
                windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_JOB_MEMORY;
            limits.JobMemoryLimit = memory;
        }
        // SAFETY: the live job and the typed buffer cover this synchronous call.
        if unsafe {
            SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut child = cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED).spawn()?;
        // SAFETY: both handles are borrowed from this still-suspended Child. Never
        // enumerate by PID or let tool code run before successful assignment.
        if unsafe { AssignProcessToJobObject(raw, child.as_raw_handle()) } == 0
            || unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } == u32::MAX
        {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self(child, job))
    }

    fn active(&self) -> io::Result<u32> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: this query writes exactly the accounting structure, no trailing list.
        if unsafe {
            QueryInformationJobObject(
                self.1.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of_val(&info) as u32,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.ActiveProcesses)
    }

    pub fn settle(&self) -> io::Result<()> {
        self.terminate_tree(1).map(|_| ())
    }
    pub(crate) fn terminate_tree(&self, code: u32) -> io::Result<bool> {
        let terminated = self.active()? != 0;
        // SAFETY: only this owner's job, including descendants whose parent has exited.
        if terminated && unsafe { TerminateJobObject(self.1.as_raw_handle(), code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        const EXIT_TIMEOUT_MS: u32 = 5_000;
        let deadline = Instant::now() + Duration::from_millis(u64::from(EXIT_TIMEOUT_MS));
        // An empty job is not proof that the root has finished exiting and released its files.
        // SAFETY: the Child owns this process handle for the duration of the wait.
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), EXIT_TIMEOUT_MS) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Err(io::Error::other("tool process exit unconfirmed")),
            _ => return Err(io::Error::last_os_error()),
        }
        while self.active()? != 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::other("tool process tree exit unconfirmed"));
            }
            std::thread::sleep(Duration::from_millis(10).min(remaining));
        }
        Ok(terminated)
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        // The last handle also enforces kill-on-close on unwind or host exit.
        if let Err(e) = self.settle() {
            eprintln!("Agent process cleanup: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parent_exit_does_not_abandon_descendants() {
        let mut cmd = Command::new(crate::process::system_exe("System32/cmd.exe").unwrap());
        cmd.args(["/d", "/c"]).raw_arg("start /b ping.exe -n 60 127.0.0.1 >nul");
        let mut child = OwnedChild::spawn(&mut cmd).unwrap();
        assert!(child.0.wait().unwrap().success());
        assert!(child.active().unwrap() > 0);
        child.settle().unwrap();
        assert_eq!(child.active().unwrap(), 0);
    }
}
