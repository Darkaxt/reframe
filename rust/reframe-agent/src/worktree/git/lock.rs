//! Non-blocking cross-process lock keyed by the common Git directory.
//! Fails closed with a busy error if another worktree mutation holds the lock.

use fs2::FileExt;
use std::fs::{File, OpenOptions};
use std::path::Path;

/// Exclusive non-blocking mutation lock for a Git repository's common directory.
pub(super) struct CommonGitLock {
    file: File,
}

impl CommonGitLock {
    pub(super) fn acquire(common_git_dir: &Path) -> Result<Self, String> {
        let lock_path = common_git_dir.join("reframe-worktree.lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("Failed to open Git mutation lock {}: {e}", lock_path.display()))?;

        file.try_lock_exclusive().map_err(|e| {
            format!(
                "Git mutation lock is busy at {} ({e}); retry after the active operation finishes",
                lock_path.display()
            )
        })?;

        Ok(Self { file })
    }
}

impl Drop for CommonGitLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}
