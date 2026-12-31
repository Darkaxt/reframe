//! Bounded, non-interactive Git process execution for session worktrees.
//! Uses `OwnedChild` and `capture_child` from `process.rs` without touching
//! application-wide working directory or invoking implicit credential helpers.

mod scoped;

pub(crate) use scoped::{apply_scoped_git_config, ScopedGitConfig};

use crate::job::OwnedChild;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const GIT_MEMORY_LIMIT: usize = 512 * 1024 * 1024;

/// Maps a canonical Windows path (`\\?\C:\...`) to an ordinary drive path for
/// Git for Windows CLI arguments using `process::drive_path` when Win32 resolves
/// it to the exact same object.
///
/// Only walks upward across genuinely missing segments (`NotFound` from
/// `symlink_metadata`), stopping at the first existing ancestor and requiring
/// `process::drive_path` to verify that exact ancestor. Never walks past an
/// existing path or a non-`NotFound` lookup error; falls back to preserving the
/// verbatim path when unmappable.
pub(crate) fn git_path_arg(path: &Path) -> String {
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        match std::fs::symlink_metadata(cur) {
            Ok(_) => {
                let Some(plain) = super::drive_path(cur) else {
                    return path.to_string_lossy().into_owned();
                };
                if tail.is_empty() {
                    return plain.to_string_lossy().into_owned();
                }
                let mut mapped = PathBuf::from(plain);
                for part in tail.into_iter().rev() {
                    mapped.push(part);
                }
                if mapped.to_str().is_some_and(|s| s.encode_utf16().count() < 259) {
                    return mapped.to_string_lossy().into_owned();
                }
                return path.to_string_lossy().into_owned();
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (Some(name), Some(parent)) = (cur.file_name(), cur.parent()) else {
                    return path.to_string_lossy().into_owned();
                };
                tail.push(name);
                cur = parent;
            }
            Err(_) => {
                return path.to_string_lossy().into_owned();
            }
        }
    }
}

pub(crate) struct GitOutput {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl GitOutput {
    pub(crate) fn success(&self) -> bool {
        self.code == 0
    }

    pub(crate) fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub(crate) fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Runs `git` in `cwd` with bounded output, timeout, cancellation, non-interactive
/// environment, and no implicit credential helpers.
///
/// When `long_paths` is true, passes command-local `-c core.longpaths=true`
/// instead of mutating shared repository configuration.
pub(crate) fn run_git(
    cwd: &Path,
    args: &[&str],
    long_paths: bool,
    timeout: Duration,
    cancel: &AtomicBool,
    output_limit: usize,
) -> Result<GitOutput, String> {
    let root = super::root_path(cwd)?;
    let git = super::resolve(&root.canonical, "git")?;
    let mut cmd = super::command(&root, super::drive_path(&git).unwrap_or(&git))?;

    // Non-interactive, no implicit credential prompts or helpers.
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("GCM_INTERACTIVE", "never");

    cmd.args(["-c", "core.fsmonitor=false", "-c", "credential.helper="]);
    if long_paths {
        cmd.args(["-c", "core.longpaths=true"]);
    }
    cmd.args(args);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());

    let until = Instant::now() + timeout;
    super::checkpoint(cancel, until)?;
    let child = OwnedChild::spawn_limited(&mut cmd, GIT_MEMORY_LIMIT).map_err(super::io_error)?;
    let (status, stdout, stderr) = super::capture_child(child, None, until, cancel, output_limit)?;
    Ok(GitOutput {
        code: status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}
