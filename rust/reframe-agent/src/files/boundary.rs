//! Where file tools may go. Relative paths start at the current directory; the boundary is the
//! launch directory or the entered checkout. `/cd` moves only the first.
use super::{io_error, reparse};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Copy)]
pub struct At<'a> {
    pub cwd: &'a Path,
    pub boundary: &'a Path,
}
impl<'a> At<'a> {
    pub fn root(root: &'a Path) -> Self {
        Self {
            cwd: root,
            boundary: root,
        }
    }
    /// The same input with an absolute path when it leads out of the current directory, so that
    /// policy, hooks, approval and execution all see one location. None when nothing changes.
    pub(crate) fn located(&self, name: &str, input: &Value) -> Option<Value> {
        let key = match name {
            "Read" | "Write" | "Edit" => "file_path",
            "NotebookEdit" => "notebook_path",
            "Grep" | "Glob" => "path",
            "LSP" => "filePath",
            _ => return None,
        };
        if self.cwd == self.boundary {
            return None;
        }
        let workspace = Workspace::at(*self).ok()?;
        let path = workspace.resolve(Path::new(input[key].as_str()?), true).ok()?;
        if path.starts_with(&workspace.cwd) {
            return None;
        }
        let mut located = input.clone();
        located[key] = json!(plain(&path));
        Some(located)
    }

    /// Something that exists, under the same rules as Read: relative to the current directory,
    /// inside the boundary, through no link and in no other checkout beside it.
    pub(crate) fn existing(&self, path: &Path) -> Result<PathBuf, String> {
        Workspace::at(*self)?.resolve(path, false).map(|p| plain(&p))
    }

    /// Turns names relative to the boundary, as Git and language servers list them, into names
    /// the tools accept from the current directory.
    pub(crate) fn names(&self) -> Result<impl Fn(&str) -> String, String> {
        let workspace = (self.cwd != self.boundary)
            .then(|| Workspace::at(*self).map(|w| (w.canonical, w.cwd)))
            .transpose()?;
        Ok(move |name: &str| match &workspace {
            Some((canonical, cwd)) => label(cwd, &canonical.join(name)).to_string_lossy().replace('\\', "/"),
            None => name.to_owned(),
        })
    }
}

/// Canonical paths are verbatim on Windows. This spelling is for display and for coming back in.
fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    text.strip_prefix(r"\\?\")
        .map_or_else(|| path.to_owned(), PathBuf::from)
}

/// Another checkout starts in `dir`: a repository or a linked worktree. A submodule belongs to its parent.
pub(crate) fn separate_checkout(dir: &Path) -> bool {
    let git = dir.join(".git");
    match fs::symlink_metadata(&git) {
        Err(_) => false,
        Ok(meta) if meta.is_file() => {
            let mut text = String::new();
            let read = fs::File::open(&git).and_then(|f| f.take(4096).read_to_string(&mut text));
            let text = text.replace('\\', "/");
            let inner = text.trim().rsplit_once(".git/").map_or("", |(_, inner)| inner);
            !(read.is_ok() && inner.starts_with("modules/") && !inner.contains("/worktrees/"))
        }
        Ok(_) => true,
    }
}

/// The boundary permits the way up from the current directory, not into a neighbouring checkout.
pub(crate) fn beside(cwd: &Path, dir: &Path) -> bool {
    !cwd.starts_with(dir) && !dir.starts_with(cwd) && separate_checkout(dir)
}

pub(super) struct Workspace<'a> {
    supplied: At<'a>,
    pub(super) canonical: PathBuf,
    pub(super) cwd: PathBuf,
}

impl<'a> Workspace<'a> {
    pub(super) fn new(root: &'a Path) -> Result<Self, String> {
        Self::at(At::root(root))
    }

    pub(super) fn at(supplied: At<'a>) -> Result<Self, String> {
        let canonical = fs::canonicalize(supplied.boundary).map_err(io_error)?;
        if !canonical.is_dir() {
            return Err("Workspace root is not a directory".into());
        }
        let cwd = fs::canonicalize(supplied.cwd).map_err(io_error)?;
        if !cwd.is_dir() || !cwd.starts_with(&canonical) {
            return Err("Current directory is outside the workspace".into());
        }
        Ok(Self {
            supplied,
            canonical,
            cwd,
        })
    }

    fn start<'p>(&self, raw: &'p Path) -> Result<(PathBuf, &'p Path), String> {
        if !raw.is_absolute() {
            return Ok((self.cwd.clone(), raw));
        }
        let short = plain(&self.canonical);
        for (prefix, base) in [
            (self.canonical.as_path(), &self.canonical),
            (self.supplied.boundary, &self.canonical),
            (self.supplied.cwd, &self.cwd),
            (short.as_path(), &self.canonical),
        ] {
            if let Ok(relative) = raw.strip_prefix(prefix) {
                return Ok((base.clone(), relative));
            }
        }
        Err("Absolute path is outside workspace".into())
    }

    pub(super) fn resolve(&self, raw: &Path, missing_leaf: bool) -> Result<PathBuf, String> {
        let (mut path, relative) = self.start(raw)?;
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            match part {
                Component::CurDir => continue,
                Component::Normal(name) if super::normal_component(name) => path.push(name),
                // Every step so far is a real directory, not a link, so its parent is the lexical one.
                Component::ParentDir if self.cwd != self.canonical => {
                    if path == self.canonical {
                        return Err("Path is outside workspace".into());
                    }
                    path.pop();
                    continue;
                }
                _ => return Err("Unsupported path component".into()),
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) if reparse(&meta) => return Err("Workspace links and reparse points are not followed".into()),
                Ok(_) if beside(&self.cwd, &path) => {
                    return Err("Path is in another checkout; change the directory there first".into())
                }
                Ok(_) => {}
                Err(e) if missing_leaf && parts.peek().is_none() && e.kind() == io::ErrorKind::NotFound => {
                    return Ok(path)
                }
                Err(e) => return Err(io_error(e)),
            }
        }
        let result = fs::canonicalize(path).map_err(io_error)?;
        if !result.starts_with(&self.canonical) {
            return Err("Path resolved outside workspace".into());
        }
        Ok(result)
    }

    /// Relative to the current directory, in a spelling the tools accept again.
    pub(super) fn label(&self, path: &Path) -> PathBuf {
        label(&self.cwd, path)
    }
}

fn label(cwd: &Path, path: &Path) -> PathBuf {
    for (up, dir) in cwd.ancestors().enumerate() {
        if let Ok(rest) = path.strip_prefix(dir) {
            return std::iter::repeat_n("..", up).collect::<PathBuf>().join(rest);
        }
    }
    path.to_owned()
}

#[cfg(test)]
mod tests {
    use super::super::{read_text_at, Files};
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn a_subdirectory_reaches_its_workspace_but_nothing_beyond_or_beside_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("launch");
        let cwd = root.join("sub/deep");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(root.join("clone/.git")).unwrap();
        fs::create_dir_all(root.join("module")).unwrap();
        fs::write(root.join("module/.git"), "gitdir: ../.git/modules/module").unwrap();
        for file in ["a.txt", "sub/deep/a.txt", "clone/a.txt", "module/a.txt"] {
            fs::write(root.join(file), format!("text of {file}")).unwrap();
        }
        fs::write(temp.path().join("a.txt"), "text of outside").unwrap();
        let at = At {
            cwd: &cwd,
            boundary: &root,
        };
        let read = |path: &str| read_text_at(at, Path::new(path));
        assert_eq!(read("a.txt").unwrap(), "text of sub/deep/a.txt");
        assert_eq!(read("../../a.txt").unwrap(), "text of a.txt");
        assert_eq!(read(root.join("a.txt").to_str().unwrap()).unwrap(), "text of a.txt");
        assert_eq!(read("../../module/a.txt").unwrap(), "text of module/a.txt");
        assert!(read("../../../a.txt").is_err());
        assert!(read(temp.path().join("a.txt").to_str().unwrap()).is_err());
        assert!(read(&format!("{}\\..\\a.txt", root.display())).is_err());
        assert!(read("../../clone/a.txt").unwrap_err().contains("another checkout"));

        // Editing needs a Read of the same file, whichever way it was named.
        let cancel = AtomicBool::new(false);
        let mut files = Files::default();
        let edit = json!({"file_path":root.join("a.txt"),"old_string":"text","new_string":"new"});
        assert!(files.run_cancellable(at, "Edit", &edit, &cancel).is_err());
        let input = json!({"file_path":"../../a.txt"});
        let located = at.located("Read", &input).unwrap();
        assert!(Path::new(located["file_path"].as_str().unwrap()).is_absolute());
        files.run_cancellable(at, "Read", &located, &cancel).unwrap();
        files.run_cancellable(at, "Edit", &edit, &cancel).unwrap();
        assert_eq!(read("../../a.txt").unwrap(), "new of a.txt");
        assert!(at.located("Read", &json!({"file_path":"a.txt"})).is_none());
        assert!(at.located("Write", &json!({"file_path":"session://plan.md"})).is_none());
        let query = at.located("LSP", &json!({"filePath":"../../a.txt","line":1})).unwrap();
        assert_eq!(query["filePath"], located["file_path"]);
        assert!(at.existing(Path::new("../../clone/a.txt")).is_err());
        let names = at.names().unwrap();
        assert_eq!(names("sub/deep/a.txt"), "a.txt");
        assert_eq!(names("module/a.txt"), "../../module/a.txt");
        assert_eq!(At::root(&root).names().unwrap()("module/a.txt"), "module/a.txt");

        let found = files
            .run_cancellable(at, "Glob", &json!({"pattern":"**/a.txt","path":"../.."}), &cancel)
            .unwrap()
            .replace('\\', "/");
        let mut found: Vec<_> = found.lines().collect();
        found.sort_unstable();
        assert_eq!(found, ["../../a.txt", "../../module/a.txt", "a.txt"]);
        let grep = json!({"pattern":"text of","path":"../.."});
        let found = files.run_cancellable(at, "Grep", &grep, &cancel).unwrap();
        assert!(found.contains("module") && !found.contains("clone"), "{found}");
    }
}
