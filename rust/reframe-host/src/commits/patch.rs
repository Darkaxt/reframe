//! Reads a patch without context as git writes it: lines per file, and whether they only change a version number. Nothing of
//! it is kept but the numbers and a hash.

use std::io::{self, BufRead};

use sha2::{Digest, Sha256};

use super::record::Lines;

/// More changed lines in one place than this are no version bump.
const MAX_VERSION_LINES: u64 = 50;
const MAX_VERSION_LENGTH: usize = 2_000;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Changed {
    pub path: String,
    pub lines: Lines,
    /// Every changed line differs only in a version number.
    pub version: bool,
}

#[derive(Debug, Default)]
pub(super) struct Patch {
    /// The commit's parents: the line before the patch.
    pub parents: Vec<String>,
    /// The files with changed lines.
    pub files: Vec<Changed>,
    /// A hash of the changed lines and their files, without line numbers, context and spaces: the same for the same change on
    /// another base, as `git patch-id` is. None without a change.
    pub id: Option<String>,
}

#[derive(Default)]
struct Hunk {
    /// Lines still to come.
    deleted: u64,
    added: u64,
    /// The lines with their version numbers masked; None when it is no version bump.
    masked: Option<(Vec<String>, Vec<String>)>,
}

pub(super) fn read(mut from: impl BufRead) -> io::Result<Patch> {
    let mut patch = Patch::default();
    let mut hash = Sha256::new();
    let mut any = false;
    let mut hunk = Hunk::default();
    let (mut old, mut index) = (String::new(), Vec::new());
    let mut line = Vec::new();
    let mut first = true;
    loop {
        line.clear();
        if from.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        if std::mem::take(&mut first) {
            let text = String::from_utf8_lossy(&line);
            patch.parents = text.split_whitespace().map(str::to_owned).collect();
            continue;
        }
        if hunk.deleted + hunk.added > 0 {
            let Some(file) = patch.files.last_mut() else {
                continue;
            };
            match line.first() {
                Some(b'-') => {
                    hunk.deleted = hunk.deleted.saturating_sub(1);
                    file.lines.1 += 1;
                }
                Some(b'+') => {
                    hunk.added = hunk.added.saturating_sub(1);
                    file.lines.0 += 1;
                }
                // `\ No newline at end of file`
                _ => continue,
            }
            any = true;
            let text: Vec<u8> = line.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
            hash.update(&text);
            hash.update(b"\n");
            hunk.note(&line);
            if hunk.deleted + hunk.added == 0 {
                file.version &= hunk.masked.take().is_some_and(|(old, new)| old == new);
            }
        } else if line.starts_with(b"--- ") {
            old = name(&line[4..]);
        } else if line.starts_with(b"+++ ") {
            let new = name(&line[4..]);
            let path = if new == "/dev/null" { &old } else { &new };
            hash.update(format!("{path}\n"));
            patch.files.push(Changed {
                path: path.clone(),
                version: true,
                ..Changed::default()
            });
        } else if line.starts_with(b"@@ ") {
            hunk = Hunk::parse(&String::from_utf8_lossy(&line));
        } else if line.starts_with(b"index ") {
            index.clone_from(&line);
        } else if line.starts_with(b"Binary files ") {
            any = true;
            hash.update(&index);
            hash.update(&line);
        }
    }
    patch.files.retain(|file| file.lines.total() > 0);
    patch.id = any.then(|| hash.finalize().iter().take(20).map(|b| format!("{b:02x}")).collect());
    Ok(patch)
}

impl Hunk {
    /// `@@ -a,b +c,d @@`: b lines deleted and d added, 1 when not said.
    fn parse(line: &str) -> Self {
        let mut counts = line.split(' ').skip(1).take(2).map(|part| match part.split_once(',') {
            Some((_, count)) => count.parse().unwrap_or(0),
            None => 1,
        });
        let (deleted, added) = (counts.next().unwrap_or(0), counts.next().unwrap_or(0));
        Self {
            deleted,
            added,
            masked: (deleted == added && deleted <= MAX_VERSION_LINES).then(Default::default),
        }
    }

    fn note(&mut self, line: &[u8]) {
        let Some((old, new)) = &mut self.masked else {
            return;
        };
        let text = std::str::from_utf8(&line[1..]).ok();
        match text.filter(|t| t.len() <= MAX_VERSION_LENGTH).and_then(mask) {
            Some(masked) if line[0] == b'-' => old.push(masked),
            Some(masked) => new.push(masked),
            None => self.masked = None,
        }
    }
}

/// The file of a `---` or `+++` line, without its `a/` or `b/`. Git puts a tab after a name with spaces, and quotes one with
/// special characters.
fn name(text: &[u8]) -> String {
    let text = text.strip_suffix(b"\t").unwrap_or(text);
    let bytes = match text.strip_prefix(b"\"").and_then(|t| t.strip_suffix(b"\"")) {
        Some(quoted) => unquote(quoted),
        None => text.to_vec(),
    };
    let path = String::from_utf8_lossy(&bytes).into_owned();
    match path.strip_prefix("a/").or_else(|| path.strip_prefix("b/")) {
        Some(rest) => rest.to_owned(),
        None => path,
    }
}

fn unquote(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let code = text.get(at + 1..at + 4).filter(|_| text[at] == b'\\');
        if let Some(code) = code.filter(|code| code.iter().all(|b| matches!(b, b'0'..=b'7'))) {
            out.push(code.iter().fold(0u32, |sum, b| sum * 8 + u32::from(b - b'0')) as u8);
            at += 4;
        } else if text[at] == b'\\' && at + 1 < text.len() {
            out.push(match text[at + 1] {
                b't' => b'\t',
                b'n' => b'\n',
                b'r' => b'\r',
                other => other,
            });
            at += 2;
        } else {
            out.push(text[at]);
            at += 1;
        }
    }
    out
}

/// The line with each version number replaced; None when it has none. `1.2.3` is one, with what follows it as in `1.2.3-beta.4`.
/// `v1.2.3.4` is one too, by its `v`. Other numbers (`41`, `1.2`, `10.0.1.5`) are one only in a line that says so: a number may be a limit, a port or an address.
fn mask(line: &str) -> Option<String> {
    let named = says_version(line);
    let bytes = line.as_bytes();
    let (mut out, mut at, mut found) = (Vec::new(), 0, false);
    while at < bytes.len() {
        let before = at.checked_sub(1).map(|i| bytes[i]);
        let v = matches!(before, Some(b'v' | b'V')) && !(at > 1 && bytes[at - 2].is_ascii_alphanumeric());
        let inside = before.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.') && !v;
        if inside || !bytes[at].is_ascii_digit() {
            out.push(bytes[at]);
            at += 1;
            continue;
        }
        let start = at;
        let mut parts = 0;
        loop {
            while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
            parts += 1;
            if bytes.get(at) == Some(&b'.') && bytes.get(at + 1).is_some_and(u8::is_ascii_digit) {
                at += 1;
            } else {
                break;
            }
        }
        let version = parts == 3 || parts == 4 && v;
        if version && matches!(bytes.get(at), Some(b'-' | b'+')) {
            while bytes
                .get(at)
                .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.'))
            {
                at += 1;
            }
        }
        if version || named {
            found = true;
            out.push(0);
        } else {
            out.extend_from_slice(&bytes[start..at]);
        }
    }
    found.then(|| String::from_utf8_lossy(&out).into_owned())
}

/// Whether the line has the word: `version`, `AppVersion`, `rust-version`, `VERSION`, not `conversion`.
fn says_version(line: &str) -> bool {
    ["version", "VERSION", "Version"].iter().any(|word| {
        line.match_indices(word).any(|(at, _)| {
            let before = line[..at].chars().next_back();
            *word == "Version" || !before.is_some_and(char::is_alphabetic)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only_version(old: &str, new: &str) -> bool {
        let text = format!("\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-{old}\n+{new}\n");
        read(text.as_bytes()).unwrap().files[0].version
    }

    #[test]
    fn a_version_bump_is_told_from_a_changed_number() {
        for (old, new) in [
            ("version = \"0.1.45-fork.62\"", "version = \"0.1.46-fork.1\""),
            (
                "<FileVersion>1.2.3.4</FileVersion>",
                "<FileVersion>1.2.4.0</FileVersion>",
            ),
            ("versionCode = 99", "versionCode = 100"),
            ("rust-version = \"1.80\"", "rust-version = \"1.92\""),
            ("tool: v1.2.3", "tool: v2.0.0"),
            ("tool: v0.11.0.265", "tool: v0.11.0.266"),
            ("tool: v0.11.0-fork.264", "tool: v0.11.0.265"),
            ("tool: v0.11.0.265-rc.1", "tool: v0.11.0.265"),
        ] {
            assert!(only_version(old, new), "{old}");
        }
        for (old, new) in [
            ("let limit = 1.5;", "let limit = 2.5;"),
            ("port = 41", "port = 42"),
            ("host = 127.0.0.1", "host = 0.0.0.0"),
            ("dev10.0.0.1", "dev10.0.0.2"),
            ("conversion = 10", "conversion = 20"),
            ("version = \"1.2.3\"", "release = \"1.2.4\""),
            ("version = read(1.2.3)", "version = write(1.2.4)"),
        ] {
            assert!(!only_version(old, new), "{old}");
        }
    }

    #[test]
    fn lines_that_look_like_headers_are_lines() {
        let text = "p1 p2\n\ndiff --git a/a b.rs b/a b.rs\nindex 1..2 100644\n--- a/a b.rs\t\n+++ b/a b.rs\t\n\
                    @@ -1,2 +1,3 @@ fn x\n--- a/old\n-old\n+++ b/new\n+@@ -1 +1 @@\n+diff --git\n\\ No newline at end of file\n\
                    diff --git \"a/\\303\\251\\t.md\" /dev/null\n--- \"a/\\303\\251\\t.md\"\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n";
        let patch = read(text.as_bytes()).unwrap();
        assert_eq!(patch.parents, ["p1", "p2"]);
        let files: Vec<_> = patch.files.iter().map(|f| (f.path.as_str(), f.lines)).collect();
        assert_eq!(files, [("a b.rs", Lines(3, 2)), ("é\t.md", Lines(0, 1))]);
        let same = "\n--- a/x\n+++ b/x\n@@ -9 +19 @@ other\n-a  b\n+c\r\n";
        let id = |text: &str| read(text.as_bytes()).unwrap().id;
        assert_eq!(id(same), id("\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-ab\n+c\n"));
        assert_ne!(id(same), id("\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-ab\n+c\n"));
        assert_eq!(id("p1\n"), None);
    }
}
