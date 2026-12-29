//! What the PTY host's `quota`, `clients` and `launch` services read (docs/ptyhost-protocol.md, "Services"), as
//! reframe's TypeScript reads it: the subscription quota (usage.rs, reframe's own monitor, which keeps its readings in
//! the profile's quota.json) and whether the user's Claude Code settings have a status line (src/main/quota.ts), the adopted clients verified by hash
//! (src/main/client-adoption.ts) and the direct start's reframe-config.json (src/main/launch-config.ts). Besides reframe's state.json
//! (state.rs, written as src/main/state/store.ts writes it), nothing here writes or changes the environment; reframe
//! applies what it is told. Except, for the `cleanup`, `wsl` and `history` services: removing reframe's old drops and
//! stray hook files (cleanup.rs), ending a claude in WSL (wsl.rs) and running the pinned history helper (history.rs),
//! each as narrowly as reframe's TypeScript does it.
#![forbid(unsafe_code)]

pub mod adoption;
pub mod cleanup;
pub mod history;
pub mod hook_post;
pub mod host_log;
pub mod launch;
pub mod pages;
pub mod quota;
pub mod reset_time;
pub mod spawn_plan;
pub mod state;
pub mod usage;
pub mod usage_feed;
pub mod wsl;

use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// Whether Node's `path.win32.isAbsolute` takes `path` to be absolute: rooted (`\x`, `/x`, `\\server\share`) or a
/// drive letter with a separator (`C:\x`, `C:/x`).
pub fn is_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    match b.first() {
        Some(b'\\' | b'/') => true,
        Some(c) if c.is_ascii_alphabetic() => b.len() >= 3 && b[1] == b':' && matches!(b[2], b'\\' | b'/'),
        _ => false,
    }
}

/// Runs `command` hidden, without input and with its errors dropped: its output; Err when it cannot start, writes more
/// than `max_output` bytes, exits with a failure or does not exit within `timeout` (then it is killed).
pub(crate) fn run_hidden(command: &mut Command, max_output: u64, timeout: Duration) -> Result<Vec<u8>, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let mut stdout = child.stdout.take().ok_or("no output")?;
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::Builder::new().spawn(move || {
        let mut output = Vec::new();
        let read = (&mut stdout).take(max_output + 1).read_to_end(&mut output);
        let _ = tx.send(read.ok().filter(|_| output.len() as u64 <= max_output).map(|_| output));
    });
    if let Err(e) = reader {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("cannot read its output: {e}"));
    }
    let deadline = Instant::now() + timeout;
    let output = match rx.recv_timeout(timeout) {
        Ok(Some(output)) => output,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("no answer".into());
        }
    };
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return if status.success() {
                Ok(output)
            } else {
                Err(format!("failed ({status})"))
            };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("no answer".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The lower-case hex sha256 of a file's contents.
pub fn sha256_file(file: &Path) -> std::io::Result<String> {
    let digest = Sha256::digest(fs::read(file)?);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
pub(crate) mod testdir {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A folder of its own under the system's temporary folder, removed when dropped.
    pub struct TestDir(pub PathBuf);

    impl TestDir {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "reframe-services-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub fn write(&self, relative: &str, content: impl AsRef<[u8]>) -> PathBuf {
            let file = self.0.join(relative);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, content).unwrap();
            file
        }

        pub fn path(&self) -> &Path {
            &self.0
        }

        pub fn text(&self, relative: &str) -> String {
            self.0.join(relative).to_string_lossy().into_owned()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_as_node_win32_says() {
        for p in ["C:\\x", "c:/x", "\\x", "/x", "\\\\server\\share"] {
            assert!(is_absolute(p), "{p}");
        }
        for p in ["", "C:", "C:x", "x\\y", "1:\\x", "./x"] {
            assert!(!is_absolute(p), "{p}");
        }
    }
}
