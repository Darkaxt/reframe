//! `/lsp` help and recommendation text. Adapted from
//! https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src
//! Files: commands/lsp/lsp.ts, utils/plugins/lspRecommendation.ts.
use super::document;
use crate::{files, process};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeSet, HashMap},
    fs::{self, Metadata},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) const HELP: &str = "Usage:
  /lsp status
  /lsp recommend [path-or-extension]
  /lsp install <plugin-id>
  /lsp uninstall <plugin-id>
  /lsp restart

Examples:
  /lsp status
  /lsp recommend .
  /lsp recommend src/main.ts
  /lsp recommend .ts
  /lsp install typescript-lsp@claude-plugins-official
  /lsp uninstall typescript-lsp@claude-plugins-official
  /lsp restart

Tip:
  Run /lsp recommend first and copy the plugin id from the recommendation output.";

const MAX_FILES: usize = 5_000;
const MAX_DEPTH: usize = 8;
/// The pin bounds files only; this also bounds trees made of directories.
const MAX_ENTRIES: usize = 20_000;
const MAX_EXTENSIONS: usize = 12;
const IGNORED_EXTENSIONS: &[&str] = &[
    ".eot", ".gif", ".ico", ".jpeg", ".jpg", ".lock", ".map", ".otf", ".png", ".svg", ".ttf", ".webp", ".woff",
    ".woff2",
];
const IGNORED_DIRECTORIES: &[&str] = &[
    ".cache",
    ".git",
    ".hg",
    ".next",
    ".openclaude",
    ".svn",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "out",
    "target",
    "vendor",
];

/// Extensions to look up, with their dot. Never `Ok` and empty: `Err` is the text to show.
pub(super) fn scope(at: files::At<'_>, arg: &str, cancel: &AtomicBool) -> Result<Vec<String>, String> {
    let arg = arg.trim();
    if arg.is_empty() {
        let found = discover(at, "", cancel)?;
        return if found.is_empty() {
            Err("No file extensions found in this workspace.".into())
        } else {
            Ok(found)
        };
    }
    if extension_literal(arg) {
        return Ok(vec![arg.to_lowercase()]);
    }
    // A named file needs no I/O, so it may also be missing or outside the workspace.
    if let Some(ext) = extension(arg) {
        return Ok(vec![ext]);
    }
    let reason = match relative(at, arg) {
        Ok(path) => {
            let found = discover(at, &path, cancel)?;
            if !found.is_empty() {
                return Ok(found);
            }
            String::new()
        }
        Err(error) => format!(" {error}"),
    };
    if arg
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
    {
        return Ok(vec![format!(".{}", arg.to_lowercase())]);
    }
    Err(format!("No file extensions found for {}.{reason}", Value::from(arg)))
}

fn extension_literal(value: &str) -> bool {
    value.strip_prefix('.').is_some_and(|name| {
        name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
    })
}

/// Node's `extname`, lowercased, without a lone trailing dot or unprintable names.
fn extension(path: &str) -> Option<String> {
    let name = path.trim().trim_end_matches(['/', '\\']);
    let name = name.rsplit(['/', '\\']).next()?;
    let dot = name.rfind('.')?;
    let ext = &name[dot..];
    if dot == 0 || ext.len() < 2 || ext.chars().any(|c| c.is_control() || c == '\u{fffd}') {
        return None;
    }
    Some(ext.to_lowercase())
}

/// Validated, slash-separated path under the workspace; empty for its root.
fn relative(at: files::At<'_>, raw: &str) -> Result<String, String> {
    let base = files::existing(at.boundary, Path::new(""))?;
    let path = document::resolve(at.boundary, &document::locate(at, raw)?)?;
    let path = path.strip_prefix(&base).map_err(|_| "Path is outside the workspace")?;
    Ok(path.to_str().ok_or("Non-Unicode path")?.replace('\\', "/"))
}

fn checkpoint(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("LSP recommendation cancelled".into());
    }
    Ok(())
}

fn discover(at: files::At<'_>, scope: &str, cancel: &AtomicBool) -> Result<Vec<String>, String> {
    checkpoint(cancel)?;
    // As in the pin, a failed listing and one without usable extensions both fall back.
    if let Ok(paths) = process::lsp_paths(at.boundary, scope, cancel) {
        let found = rank(paths.iter().map(String::as_str));
        if !found.is_empty() {
            return Ok(found);
        }
    }
    checkpoint(cancel)?;
    let start = files::existing(at.boundary, Path::new(scope))?;
    let mut names = Vec::new();
    if start.is_file() {
        names.extend(start.file_name().map(|n| n.to_string_lossy().into_owned()));
    } else if start.is_dir() {
        let mut budget = MAX_ENTRIES;
        let cwd = (at.cwd != at.boundary)
            .then(|| files::existing(at.cwd, Path::new("")))
            .transpose()?;
        walk(&start, cwd.as_deref(), 0, &mut names, &mut budget, cancel)?;
    }
    Ok(rank(names.iter().map(String::as_str)))
}

fn rank<'a>(files: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut counts = HashMap::<String, usize>::new();
    for ext in files.filter_map(extension) {
        if !IGNORED_EXTENSIONS.contains(&ext.as_str()) {
            *counts.entry(ext).or_default() += 1;
        }
    }
    let mut ranked: Vec<_> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().take(MAX_EXTENSIONS).map(|(ext, _)| ext).collect()
}

fn reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn walk(
    directory: &Path,
    // Set below the workspace: checkouts beside it are skipped.
    cwd: Option<&Path>,
    depth: usize,
    names: &mut Vec<String>,
    budget: &mut usize,
    cancel: &AtomicBool,
) -> Result<(), String> {
    checkpoint(cancel)?;
    if depth > MAX_DEPTH || names.len() >= MAX_FILES {
        return Ok(());
    }
    // Unreadable directories are skipped, as in the pin.
    let Ok(listing) = fs::read_dir(directory) else {
        return Ok(());
    };
    let mut entries = Vec::new();
    for entry in listing {
        checkpoint(cancel)?;
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        entries.extend(entry.ok());
    }
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if names.len() >= MAX_FILES {
            break;
        }
        // DirEntry metadata describes the link itself, never its target.
        let Ok(meta) = entry.metadata() else { continue };
        if reparse(&meta) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if meta.is_file() {
            names.push(name);
        } else if meta.is_dir() && !IGNORED_DIRECTORIES.iter().any(|d| name.eq_ignore_ascii_case(d)) {
            let path = entry.path();
            if !cwd.is_some_and(|cwd| files::beside(cwd, &path)) {
                walk(&path, cwd, depth + 1, names, budget, cancel)?;
            }
        }
    }
    Ok(())
}

/// First command and all extensions a marketplace entry declares inline.
/// Paths to separate files are unreadable before installation and are skipped.
pub(super) fn extract(entry: &Value) -> Option<(String, Vec<String>)> {
    match entry.get("lspServers")? {
        Value::Object(servers) => extract_servers(servers),
        Value::Array(items) => items.iter().filter_map(Value::as_object).find_map(extract_servers),
        _ => None,
    }
}

fn extract_servers(servers: &Map<String, Value>) -> Option<(String, Vec<String>)> {
    let mut command = None;
    let mut extensions = BTreeSet::new();
    for config in servers.values().filter_map(Value::as_object) {
        if command.is_none() {
            command = config
                .get("command")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
        }
        if let Some(languages) = config.get("extensionToLanguage").and_then(Value::as_object) {
            extensions.extend(languages.keys().map(|ext| ext.to_lowercase()));
        }
    }
    if extensions.is_empty() {
        return None;
    }
    Some((command?, extensions.into_iter().collect()))
}

/// Text for candidates the caller has already matched, ordered and resolved.
pub(super) fn render(exts: &[String], candidates: &[Value]) -> String {
    let requested: BTreeSet<&str> = exts.iter().map(String::as_str).collect();
    if candidates.is_empty() {
        return format!("No LSP plugin candidates found for {}.", join(&requested));
    }
    let matched: BTreeSet<&str> = candidates
        .iter()
        .flat_map(extensions)
        .filter(|ext| requested.contains(ext))
        .collect();
    let scope = if matched.is_empty() { &requested } else { &matched };
    let mut lines = vec![format!("LSP recommendations for {}", join(scope))];
    for candidate in candidates {
        render_candidate(candidate, &mut lines);
    }
    lines.join("\n")
}

fn extensions(candidate: &Value) -> impl Iterator<Item = &str> {
    candidate["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn join(values: &BTreeSet<&str>) -> String {
    line(&values.iter().copied().collect::<Vec<_>>().join(", "))
}

/// Catalog text is untrusted: keep each field on its own line, without terminal controls.
fn line(value: &str) -> String {
    let clean: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    clean.trim().to_owned()
}

fn render_candidate(candidate: &Value, lines: &mut Vec<String>) {
    let field = |key: &str| line(candidate[key].as_str().unwrap_or_default());
    let flag = |key: &str| candidate[key].as_bool().unwrap_or(false);
    let (id, command) = (field("id"), field("command"));
    let (installed, binary) = (flag("installed"), flag("binaryInstalled"));
    lines.push(format!(
        "- {id} ({}, {})",
        if installed { "installed" } else { "not installed" },
        if binary { "binary: found" } else { "binary: missing" },
    ));
    lines.push(format!("  command: {command}"));
    let resolution = field("resolution");
    if !resolution.is_empty() {
        lines.push(format!("  resolution: {resolution}"));
    }
    lines.push(format!("  extensions: {}", join(&extensions(candidate).collect())));
    let description = field("description");
    if !description.is_empty() {
        lines.push(format!("  description: {description}"));
    }
    if !binary {
        lines.push("  next: install the language server binary".into());
        lines.extend(binary_hint(&command).into_iter().map(|hint| format!("    {hint}")));
    }
    if !installed {
        lines.push(format!("  next: /lsp install {id}"));
    }
}

struct Hint {
    /// Platform label, empty for the generic instruction, and what to run.
    install: &'static [(&'static str, &'static str)],
    verify: &'static str,
    note: Option<&'static str>,
}

/// The pin's table has no Windows-specific install commands.
fn known_hint(command: &str) -> Option<Hint> {
    let (install, verify, note): (
        &'static [(&'static str, &'static str)],
        &'static str,
        Option<&'static str>,
    ) = match command {
        "clangd" => (
            &[
                ("Arch/Manjaro", "sudo pacman -S clang"),
                ("Debian/Ubuntu", "sudo apt install clangd"),
                ("macOS", "brew install llvm"),
            ],
            "clangd --version",
            None,
        ),
        "vtsls" => (
            &[("", "npm install -g @vtsls/language-server typescript")],
            "vtsls --version",
            None,
        ),
        "typescript-language-server" => (
            &[("", "npm install -g typescript typescript-language-server")],
            "typescript-language-server --version",
            None,
        ),
        "pyright-langserver" => (&[("", "npm install -g pyright")], "pyright-langserver --help", None),
        "rust-analyzer" => (
            &[("", "rustup component add rust-analyzer")],
            "rust-analyzer --version",
            None,
        ),
        "gopls" => (
            &[("", "go install golang.org/x/tools/gopls@latest")],
            "gopls version",
            Some("Ensure $(go env GOPATH)/bin is on PATH."),
        ),
        "csharp-ls" => (
            &[("", "dotnet tool install --global csharp-ls")],
            "csharp-ls --version",
            Some("Ensure ~/.dotnet/tools is on PATH."),
        ),
        "jdtls" => (
            &[
                ("macOS", "brew install jdtls"),
                ("", "Install Eclipse JDT LS/jdtls and ensure jdtls is on PATH"),
            ],
            "jdtls --version",
            None,
        ),
        "kotlin-lsp" => (
            &[
                ("macOS", "brew install JetBrains/utils/kotlin-lsp"),
                ("", "Install kotlin-lsp manually and ensure kotlin-lsp is on PATH"),
            ],
            "kotlin-lsp --version",
            Some("Requires Java 17+."),
        ),
        "lua-language-server" => (
            &[
                ("macOS", "brew install lua-language-server"),
                (
                    "",
                    "Install LuaLS/lua-language-server and ensure lua-language-server is on PATH",
                ),
            ],
            "lua-language-server --version",
            None,
        ),
        "intelephense" => (&[("", "npm install -g intelephense")], "intelephense --version", None),
        "ruby-lsp" => (&[("", "gem install ruby-lsp")], "ruby-lsp --version", None),
        "sourcekit-lsp" => (
            &[
                ("macOS", "Install Xcode so sourcekit-lsp is available"),
                ("", "Install the Swift toolchain and ensure sourcekit-lsp is on PATH"),
            ],
            "sourcekit-lsp --help",
            None,
        ),
        _ => return None,
    };
    Some(Hint { install, verify, note })
}

fn binary_hint(command: &str) -> Vec<String> {
    let mut lines = vec![format!("Binary missing: {command}"), String::new(), "Install:".into()];
    let Some(hint) = known_hint(command) else {
        lines.extend([
            format!("  Install {command} and ensure it is on PATH"),
            String::new(),
            "Verify:".into(),
            format!("  {command} --version"),
        ]);
        return lines;
    };
    for (platform, text) in hint.install {
        lines.push(if platform.is_empty() {
            format!("  {text}")
        } else {
            format!("  {platform}: {text}")
        });
    }
    lines.extend([String::new(), "Verify:".into(), format!("  {}", hint.verify)]);
    if let Some(note) = hint.note {
        lines.extend([String::new(), "Notes:".into(), format!("  - {note}")]);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scope_falls_back_to_a_bounded_walk_and_never_leaves_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for file in [
            "src/main.ts",
            "src/other.TS",
            "src/style.css",
            "src/logo.png",
            "node_modules/x/a.js",
            "0/1/2/3/4/5/6/7/in.go",
            "0/1/2/3/4/5/6/7/8/out.rb",
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let live = AtomicBool::new(false);
        let run = |arg: &str| scope(files::At::root(root), arg, &live);
        assert_eq!(run("").unwrap(), [".ts", ".css", ".go"]);
        assert_eq!(run(" . ").unwrap(), [".ts", ".css", ".go"]);
        assert_eq!(run("src").unwrap(), [".ts", ".css"]);
        assert_eq!(run("missing/Main.TSX").unwrap(), [".tsx"]);
        assert_eq!(run(".Ts").unwrap(), [".ts"]);
        assert_eq!(run("PY").unwrap(), [".py"]);
        assert!(run("missing/path")
            .unwrap_err()
            .starts_with("No file extensions found for \"missing/path\"."));
        for bad in ["..", "src/../..", r"\\server\share", "//server/share", r"C:\", "src:x"] {
            assert!(run(bad).is_err(), "{bad}");
        }
        let cwd = root.join("src");
        fs::create_dir_all(root.join("clone/.git")).unwrap();
        fs::write(root.join("clone/x.zig"), "").unwrap();
        fs::write(root.join("other.kt"), "").unwrap();
        let at = files::At {
            cwd: &cwd,
            boundary: root,
        };
        let below = |arg: &str| scope(at, arg, &live);
        assert_eq!(below("").unwrap(), [".ts", ".css", ".go", ".kt"]);
        assert_eq!(below(".").unwrap(), [".ts", ".css"]);
        // One level nearer, so the bounded walk also gets to the last file.
        assert_eq!(below("../0").unwrap(), [".go", ".rb"]);
        assert!(below("../clone").is_err() && below("../..").is_err());
        // Cancellation must not turn into the bare-extension fallback.
        assert!(scope(files::At::root(root), "src", &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn extract_skips_paths_and_joins_one_inline_map() {
        let entry = json!({"lspServers":["./.lsp.json", {"broken":{"command":"x"}}, {
            "a":{"command":"","extensionToLanguage":{".TS":"typescript"}},
            "b":{"command":"first","extensionToLanguage":{".js":"javascript"}},
            "c":{"command":"second","extensionToLanguage":{".ts":"typescript"}}
        }]});
        assert_eq!(
            extract(&entry),
            Some(("first".into(), vec![".js".into(), ".ts".into()]))
        );
        assert_eq!(extract(&json!({"lspServers":"./.lsp.json"})), None);
    }

    #[test]
    fn render_shows_state_hints_and_next_steps_without_forged_lines() {
        let exts = [".zig".to_owned(), ".go".to_owned()];
        assert_eq!(render(&exts, &[]), "No LSP plugin candidates found for .go, .zig.");
        let text = render(
            &exts,
            &[
                json!({"id":"go@m","command":"gopls","extensions":[".go"],"description":"Go\n- fake\u{1b}[2J",
                    "installed":false,"binaryInstalled":false,"resolution":"gopls.cmd is an unsupported shim"}),
                json!({"id":"x@m","command":"other","extensions":[".go",".mod"],"description":"",
                    "installed":true,"binaryInstalled":true,"resolution":""}),
            ],
        );
        // The pin indents blank hint lines too.
        assert_eq!(
            text.replace("    \n", "\n"),
            "LSP recommendations for .go
- go@m (not installed, binary: missing)
  command: gopls
  resolution: gopls.cmd is an unsupported shim
  extensions: .go
  description: Go - fake [2J
  next: install the language server binary
    Binary missing: gopls

    Install:
      go install golang.org/x/tools/gopls@latest

    Verify:
      gopls version

    Notes:
      - Ensure $(go env GOPATH)/bin is on PATH.
  next: /lsp install go@m
- x@m (installed, binary: found)
  command: other
  extensions: .go, .mod"
        );
    }
}
