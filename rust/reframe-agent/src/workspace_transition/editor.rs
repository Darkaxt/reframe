//! Directories handed to code outside the session: an external editor and attachment paths.
use super::*;

impl Session {
    /// Root to open in an editor: the entered checkout or the launch directory, never a
    /// subdirectory chosen with `/cd`. Verified on each call, so call it right before use.
    /// Starts at most Git queries. Changes nothing, asks nothing and opens nothing.
    pub fn checked_editor_root(&self) -> Result<PathBuf, String> {
        self.active()?;
        if let Some(checkout) = worktree::checked_checkout(self)? {
            return Ok(checkout);
        }
        let launch = self.history.launch_root();
        let real = launch
            .canonicalize()
            .map_err(|e| format!("The launch directory {} is unavailable: {e}", launch.display()))?;
        if !launch.is_absolute() || !real.is_dir() {
            return Err(format!("{} is not a directory", launch.display()));
        }
        // The session works at or below it, unless it was moved or replaced since.
        let cwd = self
            .root
            .canonicalize()
            .map_err(|e| format!("The current directory {} is unavailable: {e}", self.root.display()))?;
        if !cwd.starts_with(&real) {
            return Err("The current directory is no longer inside the launch directory".into());
        }
        Ok(launch.to_owned())
    }

    /// Current directory, where relative attachment paths start, and the workspace they must stay
    /// in. Pass both to `Attachments::from_paths_at`, which checks every path.
    pub fn attachment_context(&self) -> (PathBuf, PathBuf) {
        (self.root.clone(), self.boundary(&self.root))
    }
}
