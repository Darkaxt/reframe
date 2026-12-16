//! What the size report measures: the limits (`.audit-size.toml`, else the auditor skill's defaults), the files it
//! leaves out and the files it counts as tests.

pub(super) const CONFIG: &str = ".audit-size.toml";

/// Always excluded (the skill's list): lock files, vendored and dependency trees, generated files. Binary assets and
/// files whose header says they are generated are recognised from their content.
const DEFAULT_EXCLUDE: &[&str] = &[
    "vendor/",
    "third_party/",
    "node_modules/",
    "*.lock",
    "*-lock.json",
    "*-lock.yaml",
    "*.lock.json",
    "go.sum",
    "*.g.*",
    "*_pb2.py",
    "*.min.*",
];

const ASSET_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "bmp", "ico", "icns", "webp", "tif", "tiff", "psd", "svg", "pdf", "zip", "7z", "gz",
    "tgz", "xz", "bz2", "rar", "exe", "dll", "pdb", "so", "dylib", "a", "lib", "obj", "o", "bin", "dat", "pak", "ttf",
    "otf", "woff", "woff2", "eot", "mp3", "mp4", "wav", "ogg", "flac", "m4a", "mov", "avi", "mkv", "webm", "jar",
    "class", "wasm", "nupkg", "snk", "pfx", "cer", "der", "db", "sqlite",
];

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Limits {
    pub max_file_bytes: u64,
    pub max_file_lines: u64,
    pub max_function_lines: u64,
    pub growth_slack_bytes: u64,
    pub exclude: Vec<String>,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_file_bytes: 49_152,
            max_file_lines: 1_000,
            max_function_lines: 150,
            growth_slack_bytes: 2_048,
            exclude: Vec::new(),
        }
    }
}

/// Reads `.audit-size.toml`: integer keys and the `exclude` string array (on one line or several). Unknown keys are
/// left alone, so the skill can add keys before Reframe knows them.
pub(super) fn parse_config(text: &str) -> Result<Limits, String> {
    let mut limits = Limits::default();
    let mut pending: Option<(String, String)> = None;
    for raw in text.lines() {
        let line = strip_toml_comment(raw);
        let line = line.trim();
        if let Some((key, mut value)) = pending.take() {
            value.push(' ');
            value.push_str(line);
            if value.contains(']') {
                set_key(&mut limits, &key, &value)?;
            } else {
                pending = Some((key, value));
            }
            continue;
        }
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("`{line}` is not `key = value`"))?;
        let (key, value) = (key.trim().to_string(), value.trim().to_string());
        if value.starts_with('[') && !value.contains(']') {
            pending = Some((key, value));
        } else {
            set_key(&mut limits, &key, &value)?;
        }
    }
    if let Some((key, _)) = pending {
        return Err(format!("the array `{key}` is not closed"));
    }
    Ok(limits)
}

fn strip_toml_comment(line: &str) -> String {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' => break,
            None => {}
        }
        out.push(c);
    }
    out
}

fn set_key(limits: &mut Limits, key: &str, value: &str) -> Result<(), String> {
    let number = || {
        value
            .replace('_', "")
            .parse::<u64>()
            .map_err(|_| format!("`{key}` must be a whole number, not `{value}`"))
    };
    match key {
        "max_file_bytes" => limits.max_file_bytes = number()?,
        "max_file_lines" => limits.max_file_lines = number()?,
        "max_function_lines" => limits.max_function_lines = number()?,
        "growth_slack_bytes" => limits.growth_slack_bytes = number()?,
        "exclude" => {
            let inner = value
                .trim()
                .strip_prefix('[')
                .and_then(|v| v.trim_end().strip_suffix(']'))
                .ok_or_else(|| format!("`exclude` must be an array of strings, not `{value}`"))?;
            let mut globs = Vec::new();
            let mut current: Option<(char, String)> = None;
            for c in inner.chars() {
                match current.as_mut() {
                    Some((q, text)) if c == *q => {
                        globs.push(std::mem::take(text));
                        current = None;
                    }
                    Some((_, text)) => text.push(c),
                    None if c == '"' || c == '\'' => current = Some((c, String::new())),
                    None if c == ',' || c.is_whitespace() => {}
                    None => return Err(format!("`exclude` must be an array of strings, not `{value}`")),
                }
            }
            if current.is_some() {
                return Err("a string in `exclude` is not closed".into());
            }
            limits.exclude = globs;
        }
        _ => {}
    }
    Ok(())
}

/// `*` matches within a path segment, `**` across segments (`**/` also matches no folder), `?` one character.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.first() {
        None => text.is_empty(),
        Some(b'*') if pattern.get(1) == Some(&b'*') => {
            if let Some(rest) = pattern[2..].strip_prefix(b"/") {
                (0..=text.len()).any(|i| (i == 0 || text[i - 1] == b'/') && glob(rest, &text[i..]))
            } else {
                (0..=text.len()).any(|i| glob(&pattern[2..], &text[i..]))
            }
        }
        Some(b'*') => (0..=text.len())
            .take_while(|&i| i == 0 || text[i - 1] != b'/')
            .any(|i| glob(&pattern[1..], &text[i..])),
        Some(b'?') => text.first().is_some_and(|&c| c != b'/') && glob(&pattern[1..], &text[1..]),
        Some(&c) => text.first() == Some(&c) && glob(&pattern[1..], &text[1..]),
    }
}

/// A pattern ending in `/` names a folder anywhere in the path (or that path from the root when it has a `/` inside);
/// one with a `/` matches the whole path; one without matches the file name.
fn excluded_by(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim().trim_start_matches("./").trim_start_matches('/');
    if pattern.is_empty() {
        return false;
    }
    if let Some(folder) = pattern.strip_suffix('/') {
        let parts: Vec<&str> = path.split('/').collect();
        let folders = &parts[..parts.len().saturating_sub(1)];
        if folder.contains('/') {
            return (1..=folders.len()).any(|n| glob(folder.as_bytes(), folders[..n].join("/").as_bytes()));
        }
        return folders.iter().any(|f| glob(folder.as_bytes(), f.as_bytes()));
    }
    if pattern.contains('/') {
        glob(pattern.as_bytes(), path.as_bytes())
    } else {
        glob(pattern.as_bytes(), path.rsplit('/').next().unwrap_or(path).as_bytes())
    }
}

pub(super) fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

pub(super) fn excluded(limits: &Limits, path: &str) -> bool {
    path == CONFIG
        || ASSET_EXTENSIONS.contains(&extension(path).as_str())
        || DEFAULT_EXCLUDE.iter().any(|p| excluded_by(p, path))
        || limits.exclude.iter().any(|p| excluded_by(p, path))
}

/// Test files are reported but never ratcheted.
pub(super) fn is_test(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let (name, folders) = parts.split_last().unwrap_or((&"", &[]));
    let stem = name.split('.').next().unwrap_or(name);
    folders.iter().any(|f| {
        matches!(*f, "test" | "tests" | "__tests__" | "spec" | "testdata" | "fixtures") || f.ends_with(".tests")
    }) || stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with("tests")
        || name.contains(".test.")
        || name.contains(".spec.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_reads_the_skill_keys() {
        let limits = parse_config(
            "# sizes\nmax_file_bytes = 65_536 # 64 KB\nmax_function_lines = 200\nexclude = [\n  \"docs/\", # docs\n  'gen/*.cs',\n]\nfuture_key = 1\n",
        )
        .unwrap();
        assert_eq!(limits.max_file_bytes, 65_536);
        assert_eq!(limits.max_file_lines, 1_000);
        assert_eq!(limits.max_function_lines, 200);
        assert_eq!(limits.exclude, vec!["docs/".to_string(), "gen/*.cs".to_string()]);
        assert!(parse_config("max_file_bytes = big").is_err());
        assert!(parse_config("exclude = [\"a\"").is_err());
    }

    #[test]
    fn exclusions_follow_the_skill() {
        let limits = Limits {
            exclude: vec!["docs/".into(), "src/gen/*.cs".into()],
            ..Limits::default()
        };
        for path in [
            "Cargo.lock",
            "web/package-lock.json",
            "a/node_modules/x/index.js",
            "vendor/lib.c",
            "x/third_party/y.h",
            "ui/Main.g.cs",
            "api/foo_pb2.py",
            "site/app.min.js",
            "assets/logo.png",
            "docs/guide.md",
            "src/gen/Model.cs",
            ".audit-size.toml",
        ] {
            assert!(excluded(&limits, path), "{path}");
        }
        for path in ["src/main.rs", "src/gen/sub/Model.cs", "vendored.rs", "docsy/x.rs"] {
            assert!(!excluded(&limits, path), "{path}");
        }
        assert!(glob(b"**/x.rs", b"x.rs") && glob(b"**/x.rs", b"a/b/x.rs") && !glob(b"**/x.rs", b"a/bx.rs"));
        for path in [
            "rust/x/tests/a.rs",
            "src/Shell.Tests/A.cs",
            "src/foo_test.go",
            "a/b.test.ts",
            "FooTests.cs",
        ] {
            assert!(is_test(path), "{path}");
        }
        assert!(!is_test("src/testing_utils.rs") && !is_test("src/attest.rs"));
    }
}
