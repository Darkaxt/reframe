//! The checkouts a shell command ran in or named.

use std::path::{Component, Path, PathBuf};

/// A command's text is looked at this far, and this many of the paths in it.
const MAX_TEXT: usize = 64 * 1024;
const MAX_PATHS: usize = 60;
const MAX_FOLDERS: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Checkout {
    pub root: PathBuf,
    /// Its own git folder, with its HEAD and its log.
    pub git: PathBuf,
    /// The git folder it shares with the repository's other checkouts.
    pub common: PathBuf,
}

impl Checkout {
    /// The checkout a path is in, also a path that is not there.
    pub fn of(path: &Path) -> Option<Self> {
        let root = path.ancestors().find(|folder| folder.join(".git").exists())?;
        let entry = root.join(".git");
        let git = if entry.is_dir() {
            entry
        } else {
            let text = std::fs::read_to_string(&entry).ok()?;
            root.join(text.strip_prefix("gitdir:")?.trim())
        };
        let common = match std::fs::read_to_string(git.join("commondir")) {
            Ok(text) => git.join(text.trim()),
            Err(_) => git.clone(),
        };
        Some(Self {
            root: whole(root),
            git: whole(&git),
            common: whole(&common),
        })
    }

    pub fn key(&self) -> String {
        plain(&self.root).to_lowercase()
    }

    /// The folder that stands for the repository: its main checkout, or the git folder of one without.
    pub fn repository(&self) -> String {
        let main = self.common.file_name().is_some_and(|name| name == ".git");
        plain(self.common.parent().filter(|_| main).unwrap_or(&self.common))
    }

    /// The branch it is on; None when it is on none.
    pub fn branch(&self) -> Option<String> {
        let head = std::fs::read_to_string(self.git.join("HEAD")).ok()?;
        Some(head.trim().strip_prefix("ref: refs/heads/")?.to_owned())
    }
}

/// The path as the file system has it, so that two spellings of a folder are the same.
fn whole(path: &Path) -> PathBuf {
    let Ok(real) = std::fs::canonicalize(path) else {
        return path.to_path_buf();
    };
    match real.to_string_lossy().strip_prefix(r"\\?\") {
        Some(text) if !text.starts_with("UNC") => PathBuf::from(text),
        _ => real,
    }
}

pub(super) fn plain(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The checkouts of the folder a command runs in and of every path its text names.
pub(super) fn checkouts(command: &str, cwd: &str) -> Vec<Checkout> {
    let mut found: Vec<Checkout> = Vec::new();
    let mut add = |path: &Path| {
        // Many paths of a command are in a checkout found before.
        if let Some(checkout) = Checkout::of(path) {
            if !found.contains(&checkout) {
                found.push(checkout);
            }
        }
    };
    let mut folders: Vec<PathBuf> = absolute(cwd).into_iter().collect();
    folders.iter().for_each(|folder| add(folder));
    let mut words = Vec::new();
    split(cut(command), &mut words, true);
    let (mut paths, mut before) = (0, "");
    for word in &words {
        let changes = matches!(
            before.to_ascii_lowercase().as_str(),
            "cd" | "-c" | "pushd" | "chdir" | "set-location" | "sl" | "-path" | "-literalpath"
        );
        before = word;
        let relative = !word.contains("://") && (changes || word.contains(['/', '\\']));
        let named: Vec<PathBuf> = match absolute(word) {
            Some(path) => vec![path],
            None if relative && !word.contains(['$', '%', '*', ':']) && !word.starts_with(['/', '\\', '-', '~']) => {
                folders.iter().map(|folder| tidy(&folder.join(word))).collect()
            }
            None => continue,
        };
        for path in named {
            add(&path);
            if changes && !folders.contains(&path) && folders.len() < MAX_FOLDERS {
                folders.push(path);
            }
        }
        paths += 1;
        if paths == MAX_PATHS {
            break;
        }
    }
    found
}

fn cut(text: &str) -> &str {
    let mut end = text.len().min(MAX_TEXT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The words of a command of Bash or PowerShell, without quotes. A quoted text with spaces is a path or a command of its
/// own: both are given.
fn split(text: &str, words: &mut Vec<String>, nested: bool) {
    let mut word = String::new();
    let mut quote = None;
    let mut quoted = false;
    for c in text.chars().chain(['\n']) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if matches!(c, '"' | '\'') => {
                quote = Some(c);
                quoted = true;
            }
            None if c.is_whitespace() || ";&|(){}<>=,`".contains(c) => {
                let done = std::mem::take(&mut word);
                if !done.is_empty() {
                    if nested && quoted && done.contains(char::is_whitespace) {
                        let mut inner = Vec::new();
                        split(&done, &mut inner, false);
                        words.push(done);
                        words.append(&mut inner);
                    } else {
                        words.push(done);
                    }
                }
                quoted = false;
            }
            None => word.push(c),
        }
    }
    // A quote that does not end is a letter of the text.
    if quote.is_some() && nested {
        split(&word, words, false);
    }
}

/// An absolute path of a local drive, as Windows or Git Bash writes it. No share: one that is gone would hold the reader up.
pub(super) fn absolute(word: &str) -> Option<PathBuf> {
    let text = word.replace('\\', "/");
    let mut chars = text.chars();
    let (first, second, third) = (chars.next()?, chars.next()?, chars.next());
    let path = if first.is_ascii_alphabetic() && second == ':' && matches!(third, None | Some('/')) {
        format!("{first}:/{}", text[2..].trim_start_matches('/'))
    } else if first == '/' && second.is_ascii_alphabetic() && matches!(third, None | Some('/')) {
        format!("{second}:/{}", text[2..].trim_start_matches('/'))
    } else if first == '~' && second == '/' {
        format!("{}/{}", std::env::var("USERPROFILE").ok()?, &text[2..])
    } else {
        return None;
    };
    // The rest may still have a variable: the folder before it counts.
    let fixed = path.split(['$', '%', '*', '\n']).next()?;
    let fixed = if fixed.len() < path.len() {
        &fixed[..fixed.rfind('/')? + 1]
    } else {
        fixed
    };
    Some(tidy(Path::new(fixed)))
}

/// Without `.` and `..`.
pub(super) fn tidy(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_names_checkouts_in_every_way_it_is_written() {
        let folder = super::super::tests::Folder::new();
        for name in ["one", "two words", "one-fix"] {
            std::fs::create_dir_all(folder.0.join(name).join(".git")).unwrap();
            std::fs::create_dir_all(folder.0.join(name).join("src")).unwrap();
        }
        let base = plain(&whole(&folder.0));
        let (drive, rest) = base.split_once(":/").unwrap();
        let bash = format!("/{}/{rest}", drive.to_lowercase());
        let windows = base.replace('/', "\\");
        let named = |command: String, cwd: &str| -> Vec<String> {
            checkouts(&command, cwd)
                .iter()
                .map(|c| c.root.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        let all = |command: String| named(command, "C:/");
        assert_eq!(all(format!("cd {base}/one && git commit -m x")), ["one"]);
        assert_eq!(all(format!("git -C {bash}/one/src commit")), ["one"]);
        assert_eq!(all(format!("cd '{windows}\\two words'; git commit")), ["two words"]);
        assert_eq!(all(format!("bash -c \"cd {bash}/one && git commit\"")), ["one"]);
        assert_eq!(all(format!("D={base}/one-fix; cd $D && git commit")), ["one-fix"]);
        assert_eq!(all(format!("cat {base}/one/$FILE")), ["one"]);
        assert_eq!(all(format!("git --git-dir={base}/one/.git log")), ["one"]);
        assert_eq!(
            all(format!("cd {base}/one && git -C ../one-fix commit")),
            ["one", "one-fix"]
        );
        assert_eq!(named("git commit".into(), &format!("{base}/one/src")), ["one"]);
        assert_eq!(named("cd one && git commit".into(), &base), ["one"]);
        assert!(all("curl https://example.invalid/one && git status".into()).is_empty());
        assert!(all("cat //server/share/one".into()).is_empty());
        assert!(all(format!("cat {base}/on")).is_empty());
    }
}
