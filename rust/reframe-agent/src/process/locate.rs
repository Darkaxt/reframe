//! Where a child process runs and which executables it can find.
//! PATH never offers a program from a checkout this session belongs to: the current directory,
//! the launch directory, the entered worktree, or the main checkout of a linked worktree.
use super::{exe_at, io_error, Result};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::Command;

#[derive(Clone, Default, PartialEq)]
pub(crate) struct Workspace {
    pub(super) canonical: PathBuf,
    pub(super) opened: PathBuf,
    /// Stable project directory for hooks. A worktree or `/cd` does not change it.
    project: Option<PathBuf>,
    foreign: Vec<PathBuf>,
}

pub(crate) fn root_path(opened: &Path) -> Result<Workspace> {
    let root = opened.canonicalize().map_err(io_error)?;
    if !root.is_dir() {
        return Err("workspace is not a directory".into());
    }
    Ok(Workspace {
        foreign: linked_checkouts(&root),
        canonical: root,
        opened: opened.to_owned(),
        project: None,
    })
}

/// A linked worktree and its main checkout hold the same repository's programs.
fn linked_checkouts(root: &Path) -> Vec<PathBuf> {
    root.ancestors()
        .find(|dir| dir.join(".git").symlink_metadata().is_ok())
        .and_then(|dir| Some(vec![dir.to_owned(), crate::skills::main_checkout(dir)?]))
        .unwrap_or_default()
}

impl Workspace {
    pub(crate) fn launched_from(mut self, project: &Path) -> Self {
        self.project = Some(project.to_owned());
        self.without(project)
    }
    /// A directory that no longer exists cannot offer a program.
    pub(crate) fn without(mut self, dir: &Path) -> Self {
        self.foreign.extend(dir.canonicalize());
        self
    }
    /// The same project working in `cwd`, for hooks that name their own directory.
    pub(super) fn moved_to(&self, cwd: &Path) -> Result<Self> {
        let mut next = root_path(cwd)?;
        next.project.clone_from(&self.project);
        next.foreign.extend(self.foreign.iter().cloned());
        if !self.canonical.as_os_str().is_empty() {
            next.foreign.push(self.canonical.clone());
        }
        Ok(next)
    }
    /// Run an executable that was resolved for this workspace.
    pub(crate) fn command(&self, exe: &Path) -> Result<Command> {
        command(self, exe)
    }
    pub(super) fn contains(&self, path: &Path) -> bool {
        inside(path, &self.canonical) || self.foreign.iter().any(|dir| inside(path, dir))
    }
    pub(crate) fn folders(&self) -> Vec<PathBuf> {
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .filter(|p| p.is_absolute())
            .filter_map(|p| p.canonicalize().ok())
            .filter(|p| p.is_dir() && !self.contains(p))
            .collect()
    }
    pub(crate) fn find(&self, name: &str) -> Result<PathBuf> {
        let path = Path::new(name);
        if path.is_absolute() {
            return exe_at(path).ok_or_else(|| "configured executable is not an existing .exe".into());
        }
        if name.is_empty() || name.contains(['/', '\\', ':']) || name == "." || name == ".." {
            return Err("expected an absolute executable or a bare PATH executable name".into());
        }
        let file = if path.extension().is_none() {
            format!("{name}.exe")
        } else {
            name.to_owned()
        };
        self.folders()
            .iter()
            .find_map(|dir| exe_at(&dir.join(&file)).filter(|exe| !self.contains(exe)))
            .ok_or_else(|| format!("executable not found on absolute PATH: {name}"))
    }
    /// CLAUDE_PROJECT_DIR as OpenClaude gives it to Git Bash hooks (hooks.ts, windowsPaths.ts @ 2fb88b8).
    pub(super) fn project_variable(&self) -> String {
        posix(self.project.as_deref().unwrap_or(&self.opened))
    }
}

pub(super) fn posix(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
    };
    let flipped = text.replace('\\', "/");
    match flipped.as_bytes() {
        [drive, b':', b'/', ..] if drive.is_ascii_alphabetic() => {
            format!("/{}{}", drive.to_ascii_lowercase() as char, &flipped[2..])
        }
        _ => flipped,
    }
}

pub(crate) fn inside(path: &Path, root: &Path) -> bool {
    path.components()
        .zip(root.components())
        .all(|(a, b)| a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase())
        && path.components().count() >= root.components().count()
}

pub(crate) fn resolve(root: &Path, name: &str) -> Result<PathBuf> {
    root_path(root)?.find(name)
}

pub(crate) fn direct_command(root: &Path, exe: &Path) -> Result<Command> {
    command(&root_path(root)?, exe)
}

// Canonical paths stay verbatim for containment. Only shorten a drive path
// when Win32 will resolve its ordinary spelling to the very same object.
pub(super) fn drive_path(canonical: &Path) -> Option<&Path> {
    let text = canonical.to_str()?.strip_prefix(r"\\?\")?;
    verified_drive(Path::new(text), canonical)
}

pub(super) fn verified_drive<'a>(plain: &'a Path, canonical: &Path) -> Option<&'a Path> {
    if !matches!(plain.components().next()?, Component::Prefix(p) if matches!(p.kind(), Prefix::Disk(_)))
        || !plain.is_absolute()
        || plain.to_str()?.encode_utf16().count() >= 259
    {
        return None;
    }
    (plain.canonicalize().ok()? == canonical).then_some(plain)
}

pub(super) fn working_directory<'a>(root: &'a Workspace, exe: &Path) -> Result<&'a Path> {
    // Mapped drives may canonicalize to UNC. Recheck the mapping at launch.
    if let Some(plain) = drive_path(&root.canonical).or_else(|| verified_drive(&root.opened, &root.canonical)) {
        return Ok(plain);
    }
    if exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("cmd.exe")) {
        return Err(
            "cmd.exe requires a short local drive path for the workspace; refusing Windows directory fallback".into(),
        );
    }
    Ok(&root.canonical)
}

pub(super) fn command(root: &Workspace, exe: &Path) -> Result<Command> {
    let mut cmd = Command::new(exe);
    cmd.current_dir(working_directory(root, exe)?).env_clear();
    for key in [
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "LOCALAPPDATA",
        "APPDATA",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "OS",
        "PATHEXT",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    if let Ok(path) = std::env::join_paths(root.folders().iter().map(|p| drive_path(p).unwrap_or(p))) {
        cmd.env("PATH", path);
    }
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_of_the_launch_directory_stay_excluded_after_a_move() {
        let temp = tempfile::tempdir().unwrap();
        let dir = |name: &str| {
            let path = temp.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path.canonicalize().unwrap()
        };
        let (launch, tree, tools) = (dir("main"), dir("main/.openclaude/worktrees/one"), dir("tools"));
        let own = dir("main/bin");
        let plain = root_path(&tree).unwrap();
        assert!(!plain.contains(&own));
        let moved = plain.launched_from(&launch);
        assert!(moved.contains(&own) && moved.contains(&tree));
        assert!(!moved.contains(&tools));
        assert_eq!(moved.project_variable(), posix(&launch));
        let hook = moved.moved_to(&tools).unwrap();
        assert!(hook.contains(&own) && hook.contains(&tree));
        assert_eq!((hook.project_variable(), &hook.canonical), (posix(&launch), &tools));
        // The working directory is the only thing that follows the session.
        assert_eq!(moved.canonical, tree);
        assert_eq!(root_path(&tree).unwrap().project_variable(), posix(&tree));
    }

    #[test]
    fn a_linked_worktree_excludes_its_main_checkout_without_being_told() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        let tree = temp.path().join("elsewhere");
        let admin = main.join(".git/worktrees/elsewhere");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}", admin.display())).unwrap();
        std::fs::write(admin.join("commondir"), "../..").unwrap();
        std::fs::write(admin.join("gitdir"), tree.join(".git").display().to_string()).unwrap();
        for root in [tree.clone(), tree.join("sub")] {
            let root = root_path(&root).unwrap();
            assert!(root.contains(&main.canonicalize().unwrap()));
            assert!(root.contains(&tree.canonicalize().unwrap()));
        }
        assert!(!root_path(&main).unwrap().contains(&tree.canonicalize().unwrap()));
    }

    #[test]
    fn hook_paths_use_the_git_bash_spelling() {
        for (path, expected) in [
            (r"C:\Users\two words", "/c/Users/two words"),
            (r"\\?\D:\a", "/d/a"),
            (r"\\server\share\a", "//server/share/a"),
            (r"\\?\UNC\server\share", "//server/share"),
        ] {
            assert_eq!(posix(Path::new(path)), expected);
        }
    }
}
