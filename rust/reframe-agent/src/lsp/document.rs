//! Windows document identities. OpenClaude 2fb88b8 src/services/lsp/documentIdentity.ts
use crate::{files, process};
use std::{
    collections::HashSet,
    fmt::Write,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

const MAX_FILE: usize = 10_000_000;

pub(super) fn plain(path: &Path) -> Result<&str, String> {
    let raw = path.to_str().ok_or("Non-Unicode path")?;
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    if raw.as_bytes().first().is_none_or(|b| !b.is_ascii_alphabetic())
        || !raw.get(1..3).is_some_and(|s| matches!(s, ":/" | ":\\"))
    {
        return Err("LSP requires a local drive path".into());
    }
    Ok(raw)
}

pub(super) fn uri(path: &Path) -> Result<String, String> {
    let raw = plain(path)?;
    let mut out = format!("file:///{}:", raw[..1].to_ascii_lowercase());
    for b in raw[2..].bytes() {
        match b {
            b'/' | b'\\' => out.push('/'),
            b'-' | b'.' | b'_' | b'~' | b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => out.push(b as char),
            _ => write!(out, "%{b:02X}").unwrap(),
        }
    }
    Ok(out)
}

fn decode(raw: &str) -> Option<String> {
    let Some(file) = raw.strip_prefix("file:///") else {
        return Some(raw.to_owned());
    };
    if file.contains(['?', '#', '\\']) {
        return None;
    }
    let mut bytes = Vec::with_capacity(file.len());
    let mut input = file.bytes();
    while let Some(mut b) = input.next() {
        if b == b'%' {
            let hi = (input.next()? as char).to_digit(16)?;
            let lo = (input.next()? as char).to_digit(16)?;
            b = (hi * 16 + lo) as u8;
            if matches!(b, b'/' | b'\\' | 0) {
                return None;
            }
        }
        bytes.push(b);
    }
    let path = String::from_utf8(bytes).ok()?;
    plain(Path::new(&path)).ok()?;
    Some(path.replace('/', "\\"))
}

fn relative(root: &Path, raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.starts_with(['/', '\\']) || raw.contains('\0') {
        return Err("Invalid LSP path".into());
    }
    let path = Path::new(raw);
    let supplied = Path::new(plain(root)?);
    if !path.is_absolute() {
        return Ok(path.to_owned());
    }
    let strip = |base: &Path| {
        let mut parts = path.components();
        base.components()
            .all(|parent| {
                parts.next().is_some_and(|p| {
                    p.as_os_str().to_string_lossy().to_lowercase()
                        == parent.as_os_str().to_string_lossy().to_lowercase()
                })
            })
            .then(|| parts.as_path().to_owned())
    };
    if let Some(relative) = strip(supplied) {
        return Ok(relative);
    }
    // didOpen uses the canonical path, even when TEMP supplied an 8.3 workspace alias.
    // Resolve only the trusted root; never probe an unverified server path.
    let canonical = root.canonicalize().map_err(|_| "Cannot resolve LSP workspace")?;
    strip(Path::new(plain(&canonical)?)).ok_or_else(|| "LSP path outside workspace".into())
}

pub(super) fn resolve(root: &Path, raw: &str) -> Result<PathBuf, String> {
    files::existing(root, &relative(root, raw)?)
}

/// The spelling servers and `resolve` know, for a path given from the current directory.
pub(super) fn locate(at: files::At<'_>, raw: &str) -> Result<String, String> {
    if at.cwd == at.boundary {
        return Ok(raw.to_owned());
    }
    let path = if Path::new(raw).is_absolute() {
        at.existing(&resolve(at.boundary, raw)?)?
    } else {
        at.existing(Path::new(raw))?
    };
    Ok(plain(&path)?.to_owned())
}

pub(super) struct Document {
    pub uri: String,
    pub file: String,
    pub text: String,
}

impl Document {
    pub fn read(root: &Path, raw: &str) -> Result<Self, String> {
        let path = resolve(root, raw)?;
        let meta = path.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("LSP expects a regular file".into());
        }
        if meta.len() > MAX_FILE as u64 {
            return Err("LSP file exceeds 10,000,000 bytes".into());
        }
        let text = String::from_utf8(files::bytes(&path, MAX_FILE)?).map_err(|_| "LSP requires UTF-8")?;
        if text.contains('\0') {
            return Err("LSP requires text".into());
        }
        Ok(Self {
            uri: uri(&path)?,
            file: name(root, &path).ok_or("Invalid LSP file name")?,
            text,
        })
    }
}

fn name(root: &Path, path: &Path) -> Option<String> {
    Some(
        path.strip_prefix(root.canonicalize().ok()?)
            .ok()?
            .to_str()?
            .replace('\\', "/"),
    )
}

pub(super) fn location(root: &Path, raw: &str) -> Option<String> {
    if raw.len() > 32768 {
        return None;
    }
    let path = resolve(root, &decode(raw)?).ok()?;
    if !path.is_file() {
        return None;
    }
    name(root, &path)
}

/// Which locations a server names may be shown, and how they are called from the current directory.
pub(super) struct Allowed<'a> {
    at: files::At<'a>,
    paths: Option<HashSet<String>>,
}
impl<'a> Allowed<'a> {
    pub fn response(
        at: files::At<'a>,
        cancel: &AtomicBool,
        op: &str,
        response: &serde_json::Value,
    ) -> Result<Self, String> {
        let mut files = HashSet::new();
        if op != "hover" {
            let rows = response
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(response));
            for row in rows {
                for obj in [row, &row["location"], &row["from"], &row["to"]] {
                    for key in ["uri", "targetUri"] {
                        if let Some(raw) = obj[key].as_str() {
                            files.insert(raw);
                        }
                    }
                }
            }
        }
        Self::new(at, cancel, files)
    }
    pub fn new<'b>(
        at: files::At<'a>,
        cancel: &AtomicBool,
        files: impl IntoIterator<Item = &'b str>,
    ) -> Result<Self, String> {
        let root = at.boundary;
        let paths = if root.ancestors().any(|d| d.join(".git").try_exists().unwrap_or(true)) {
            let candidates = files
                .into_iter()
                .filter_map(|raw| location(root, raw))
                .filter(|file| !file.split('/').any(|p| p.eq_ignore_ascii_case(".git")))
                .collect();
            Some(process::lsp_visible(root, &candidates, cancel)?)
        } else {
            None
        };
        Ok(Self { at, paths })
    }
    pub fn path(&self, raw: &str) -> Option<String> {
        let file = location(self.at.boundary, raw)?;
        if file.split('/').any(|p| p.eq_ignore_ascii_case(".git")) {
            return None;
        }
        if self.at.cwd != self.at.boundary {
            self.at.existing(&self.at.boundary.join(&file)).ok()?;
        }
        self.paths
            .as_ref()
            .is_none_or(|set| set.contains(&file.to_lowercase()))
            .then_some(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_subdirectory_names_workspace_files_but_no_other_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cwd = root.join("app");
        for folder in ["app", "lib", "clone/.git"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in ["app/a.rs", "lib/a.rs", "clone/a.rs"] {
            std::fs::write(root.join(file), "fn a() {}").unwrap();
        }
        let at = files::At {
            cwd: &cwd,
            boundary: root,
        };
        let open = |raw: &str| Document::read(root, &locate(at, raw)?).map(|d| d.file);
        assert_eq!(open("a.rs").unwrap(), "app/a.rs");
        assert_eq!(open("../lib/a.rs").unwrap(), "lib/a.rs");
        assert_eq!(open(root.join("lib/a.rs").to_str().unwrap()).unwrap(), "lib/a.rs");
        for bad in ["../clone/a.rs", "../../a.rs", "lib/a.rs"] {
            assert!(open(bad).is_err(), "{bad}");
        }
        let clone = root.join("clone/a.rs");
        assert!(open(clone.to_str().unwrap()).is_err());
        let allowed = Allowed::new(at, &AtomicBool::new(false), []).unwrap();
        let seen = |file: &str| allowed.path(&uri(&root.join(file).canonicalize().unwrap()).unwrap());
        assert_eq!(seen("lib/a.rs").as_deref(), Some("lib/a.rs"));
        assert_eq!(seen("clone/a.rs"), None);
    }
    #[test]
    fn identity_round_trip_without_authority_or_encoded_separator() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("λ #%.rs");
        std::fs::write(&path, "😀Orbit").unwrap();
        let file = Document::read(dir.path(), "λ #%.rs").unwrap();
        assert!(file.uri.ends_with("/%CE%BB%20%23%25.rs"));
        assert_eq!(location(dir.path(), &file.uri).as_deref(), Some("λ #%.rs"));
        for bad in [
            "file://share/path",
            "file:///c:/a%2fb",
            "../outside",
            r"\\server\share",
            "NUL",
            "a:stream",
        ] {
            assert!(location(dir.path(), bad).is_none());
        }
    }
}
