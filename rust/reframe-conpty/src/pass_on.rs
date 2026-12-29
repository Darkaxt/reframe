//! Passing a program's call on to another program unchanged (the page gate): the arguments as they were written, the
//! start-up information (window state, standard handles), environment and folder it got itself, and its exit code.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::System::Environment::GetCommandLineW;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, GetStartupInfoW, WaitForSingleObject, INFINITE, PROCESS_INFORMATION,
    STARTUPINFOW,
};

use super::owned;

/// This process's command line after its own name, not parsed: quotes and spaces as the caller wrote them.
pub fn own_arguments() -> OsString {
    // SAFETY: GetCommandLineW returns this process's NUL-terminated command line, which lives as long as it does; it is
    // read up to that NUL.
    let line = unsafe {
        let start = GetCommandLineW();
        let mut length = 0;
        while *start.add(length) != 0 {
            length += 1;
        }
        std::slice::from_raw_parts(start, length)
    };
    OsString::from_wide(after_program(line))
}

/// As Windows reads the first name: up to the closing quote, or to the first space or tab.
fn after_program(line: &[u16]) -> &[u16] {
    let mut quoted = false;
    let end = line.iter().position(|&c| {
        if c == u16::from(b'"') {
            quoted = !quoted;
        }
        !quoted && (c == u16::from(b' ') || c == u16::from(b'\t'))
    });
    &line[end.unwrap_or(line.len())..]
}

/// Windows' own folder of programs (System32), asked of Windows and not of the environment.
pub fn system_folder() -> io::Result<PathBuf> {
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer is valid for the length given with it.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..length])))
}

/// Runs `program` in this process's place with `arguments` as they are, and waits: its exit code.
pub fn run_instead(program: &Path, arguments: &OsStr) -> io::Result<u32> {
    let mut line: Vec<u16> = vec![u16::from(b'"')];
    line.extend(program.as_os_str().encode_wide());
    line.push(u16::from(b'"'));
    line.extend(arguments.encode_wide());
    line.push(0);
    let name: Vec<u16> = program.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: STARTUPINFOW is a plain C struct for which all zeroes is a valid value; GetStartupInfoW fills it.
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    // SAFETY: `startup` is valid for writing.
    unsafe { GetStartupInfoW(&mut startup) };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.lpReserved = ptr::null_mut();
    // SAFETY: PROCESS_INFORMATION is a plain C struct for which all zeroes is a valid value.
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the name and the mutable command line are NUL-terminated and live through the call; the start-up
    // information is this process's own, whose pointers stay valid. The inheritable handles this process was given are
    // inherited, as they would have been without it in between.
    let started = unsafe {
        CreateProcessW(
            name.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            0,
            ptr::null(),
            ptr::null(),
            &startup,
            &mut info,
        )
    };
    if started == 0 {
        return Err(io::Error::last_os_error());
    }
    let (process, _thread) = (owned(info.hProcess), owned(info.hThread));
    let mut code = 1;
    // SAFETY: the process handle is open, and `code` is valid for writing.
    unsafe {
        WaitForSingleObject(process.as_raw_handle(), INFINITE);
        GetExitCodeProcess(process.as_raw_handle(), &mut code);
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arguments_stay_as_written() {
        let rest = |line: &str| String::from_utf16(after_program(&line.encode_utf16().collect::<Vec<_>>())).unwrap();
        assert_eq!(rest("rundll32 url,OpenURL https://a/"), " url,OpenURL https://a/");
        assert_eq!(rest("\"C:\\a b\\rundll32.exe\"  x \"y  z\" "), "  x \"y  z\" ");
        assert_eq!(rest("rundll32\ta"), "\ta");
        assert_eq!(rest("rundll32"), "");
    }

    #[test]
    fn the_exit_code_and_quotes_come_through() {
        let shell = system_folder().unwrap().join("cmd.exe");
        assert_eq!(run_instead(&shell, OsStr::new(" /d /c exit 7")).unwrap(), 7);
        let compare = " /d /s /c \"if \"a  b\"==\"a  b\" (exit 5) else (exit 6)\"";
        assert_eq!(run_instead(&shell, OsStr::new(compare)).unwrap(), 5);
        assert!(run_instead(Path::new("C:\\none\\none.exe"), OsStr::new("")).is_err());
    }
}
