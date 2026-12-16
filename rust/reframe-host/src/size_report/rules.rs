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

/// Reads `.audit-size.toml`: the four integer keys and the `exclude` string array (on one line or several). Anything
/// else (an unknown or repeated key, a table, a malformed value) rejects the whole file, so a typo never applies half
/// a configuration; the report then uses the defaults and says why.
pub(super) fn parse_config(text: &str) -> Result<Limits, String> {
    let mut limits = Limits::default();
    let mut seen: Vec<String> = Vec::new();
    let mut pending: Option<(String, String)> = None;
    for raw in text.lines() {
        let line = strip_toml_comment(raw);
        let line = line.trim();
        if let Some((key, mut value)) = pending.take() {
            value.push(' ');
            value.push_str(line);
            if line.contains(']') {
                set_key(&mut limits, &key, &value)?;
            } else {
                pending = Some((key, value));
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            return Err(format!("tables are not part of it (`{line}`)"));
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("`{line}` is not `key = value`"))?;
        let (key, value) = (key.trim().to_string(), value.trim().to_string());
        if seen.contains(&key) {
            return Err(format!("`{key}` is given twice"));
        }
        seen.push(key.clone());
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
        // TOML integers: digits, single underscores between digits, no leading zero.
        let b = value.as_bytes();
        let decimal = b.first().is_some_and(u8::is_ascii_digit)
            && b.last().is_some_and(u8::is_ascii_digit)
            && b.iter().all(|c| c.is_ascii_digit() || *c == b'_')
            && !value.contains("__")
            && !(b[0] == b'0' && b.len() > 1);
        if !decimal {
            return Err(format!("`{key}` must be a whole number, not `{value}`"));
        }
        value
            .replace('_', "")
            .parse::<u64>()
            .map_err(|_| format!("`{key}` is too large (`{value}`)"))
    };
    match key {
        "max_file_bytes" => limits.max_file_bytes = number()?,
        "max_file_lines" => limits.max_file_lines = number()?,
        "max_function_lines" => limits.max_function_lines = number()?,
        "growth_slack_bytes" => limits.growth_slack_bytes = number()?,
        "exclude" => limits.exclude = string_array(value).map_err(|why| format!("`exclude` {why}"))?,
        _ => return Err(format!("`{key}` is not a known key")),
    }
    Ok(())
}

/// `["a", 'b',]`: strings separated by commas (one trailing comma allowed), nothing after the `]`.
fn string_array(value: &str) -> Result<Vec<String>, String> {
    let wrong = || format!("must be an array of strings, not `{value}`");
    let inner = value.trim().strip_prefix('[').ok_or_else(wrong)?;
    let mut chars = inner.chars().peekable();
    let mut out = Vec::new();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.next() {
            Some(']') => break,
            Some(quote @ ('"' | '\'')) => {
                let mut text = String::new();
                loop {
                    match chars.next() {
                        Some(c) if c == quote => break,
                        Some(c) => text.push(c),
                        None => return Err("has a string that is not closed".into()),
                    }
                }
                out.push(text);
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                match chars.next() {
                    Some(',') => {}
                    Some(']') => break,
                    _ => return Err(wrong()),
                }
            }
            _ => return Err(wrong()),
        }
    }
    if chars.any(|c| !c.is_whitespace()) {
        return Err(wrong());
    }
    Ok(out)
}

/// `*` matches within a path segment, `**` across segments (`**/` also matches no folder), `?` one character. Each
/// (pattern, text) position is decided once, so a pattern with many stars stays quick.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let mut memo = vec![None; (pattern.len() + 1) * (text.len() + 1)];
    glob_at(pattern, text, 0, 0, &mut memo)
}

fn glob_at(p: &[u8], t: &[u8], i: usize, j: usize, memo: &mut [Option<bool>]) -> bool {
    let slot = i * (t.len() + 1) + j;
    if let Some(known) = memo[slot] {
        return known;
    }
    let matched = match p.get(i) {
        None => j == t.len(),
        Some(b'*') if p.get(i + 1) == Some(&b'*') => {
            if p.get(i + 2) == Some(&b'/') {
                (j..=t.len()).any(|k| (k == j || t[k - 1] == b'/') && glob_at(p, t, i + 3, k, memo))
            } else {
                (j..=t.len()).any(|k| glob_at(p, t, i + 2, k, memo))
            }
        }
        Some(b'*') => (j..=t.len())
            .take_while(|&k| k == j || t[k - 1] != b'/')
            .any(|k| glob_at(p, t, i + 1, k, memo)),
        Some(b'?') => t.get(j).is_some_and(|&c| c != b'/') && glob_at(p, t, i + 1, j + 1, memo),
        Some(&c) => t.get(j) == Some(&c) && glob_at(p, t, i + 1, j + 1, memo),
    };
    memo[slot] = Some(matched);
    matched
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

/// Test files are reported but never ratcheted: a test folder, or a test name (`test_x`, `x_test`, `x.test.ts`,
/// `XTests.cs`, `XTest.java`, a Rust `tests.rs` module; the capital marks the word, so `contests.rs` is no test).
pub(super) fn is_test(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let (name, folders) = parts.split_last().unwrap_or((&"", &[]));
    let in_test_folder = folders.iter().any(|f| {
        let f = f.to_ascii_lowercase();
        matches!(
            f.as_str(),
            "test" | "tests" | "__tests__" | "spec" | "testdata" | "fixtures"
        ) || f.ends_with(".tests")
            || f.ends_with(".test")
    });
    let stem = name.split('.').next().unwrap_or(name);
    let lower = stem.to_ascii_lowercase();
    let lower_name = name.to_ascii_lowercase();
    in_test_folder
        || stem == "tests"
        || stem == "test"
        || lower.starts_with("test_")
        || ["_test", "_tests", "-test", "-tests"]
            .iter()
            .any(|s| lower.ends_with(s))
        || ["Test", "Tests"]
            .iter()
            .any(|s| stem.ends_with(s) && stem.len() > s.len())
        || lower_name.contains(".test.")
        || lower_name.contains(".spec.")
        || lower_name.contains(".tests.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_reads_the_skill_keys() {
        let limits = parse_config(
            "# sizes\nmax_file_bytes = 65_536 # 64 KB\nmax_function_lines = 200\nexclude = [\n  \"docs/\", # docs\n  'gen/*.cs',\n]\n",
        )
        .unwrap();
        assert_eq!(limits.max_file_bytes, 65_536);
        assert_eq!(limits.max_file_lines, 1_000);
        assert_eq!(limits.max_function_lines, 200);
        assert_eq!(limits.exclude, vec!["docs/".to_string(), "gen/*.cs".to_string()]);
        assert!(parse_config("max_file_bytes = big").is_err());
        assert!(parse_config("exclude = [\"a\"").is_err());
        for bad in [
            "max_file_bytes = 1\nmax_file_bytes = 2",
            "exclude = [\"a\" \"b\"]",
            "exclude = [\"a\"] x",
            "max_file_byte = 1",
            "[table]",
            "growth_slack_bytes = -1",
            "max_file_bytes = _999999",
            "max_file_bytes = 49__152",
            "max_file_bytes = 0999999",
            "max_file_bytes = 49152_",
            "growth_slack_bytes = 99999999999999999999999",
        ] {
            assert!(parse_config(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_config("exclude = []").unwrap().exclude, Vec::<String>::new());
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
            "src/WidgetTest.cs",
            "src/Widget.Tests.cs",
            "rust/x/src/overview/tests.rs",
        ] {
            assert!(is_test(path), "{path}");
        }
        for path in [
            "src/testing_utils.rs",
            "src/attest.rs",
            "src/contests.rs",
            "src/Test.cs",
            "src/Latest.cs",
        ] {
            assert!(!is_test(path), "{path}");
        }
        let stars = format!("{}x", "*".repeat(30));
        assert!(!glob(stars.as_bytes(), "a".repeat(200).as_bytes()));
    }
}
