//! Local prompt commands, adapted from OpenClaude (https://github.com/Twigpine/openclaude, 2fb88b8):
//! src/skills/loadSkillsDir.ts and src/utils/{markdownConfigLoader,argumentSubstitution}.ts.

use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

const MAX_FILE: usize = 64 * 1024;
const MAX_PROMPT: usize = 128 * 1024;
const MAX_ARGS: usize = 8 * 1024;
const MAX_ENTRIES: usize = 2048;
const MAX_COMMANDS: usize = 256;
const MAX_DEPTH: usize = 8;

struct Entry {
    path: PathBuf,
    base: PathBuf,
    skill: bool,
}

/// Expand a local `/name args` invocation. Ordinary prompts pass through unchanged.
pub fn expand(root: &Path, claude_home: &Path, prompt: &str) -> Result<String, String> {
    let Some(command) = prompt.trim_start().strip_prefix('/') else {
        return Ok(prompt.to_owned());
    };
    let (name, args) = command.split_once(char::is_whitespace).unwrap_or((command, ""));
    render(root, claude_home, name, args, false)
}

/// OpenClaude SkillTool: a model invocation is distinct from a typed command.
pub fn invoke(root: &Path, home: &Path, input: &serde_json::Value) -> Result<String, String> {
    let name = input["skill"].as_str().ok_or("Expected skill name")?.trim();
    let args = match input.get("args") {
        None | Some(serde_json::Value::Null) => "",
        Some(value) => value.as_str().ok_or("Expected string arguments")?,
    };
    render(root, home, name.strip_prefix('/').unwrap_or(name), args, true)
}

fn render(root: &Path, claude_home: &Path, name: &str, args: &str, by_model: bool) -> Result<String, String> {
    if name.len() > 256 || !name.split(':').all(valid_component) {
        return Err("invalid local slash command name".into());
    }
    let args = args.trim_start();
    if args.len() > MAX_ARGS {
        return Err("local command arguments exceed size limit".into());
    }
    let entries = if by_model {
        discover(root, claude_home)?
    } else {
        manual_entries(root, claude_home)?
    };
    let entry = entries
        .get(name)
        .ok_or_else(|| format!("unknown local command /{name}"))?;
    let text = load(entry)?;
    let doc = parse(&text)?;
    if by_model && !doc.model_invocable {
        return Err(format!("/{name} disables model invocation"));
    }
    if !by_model && !doc.invocable {
        return Err(format!("/{name} is not user-invocable"));
    }
    let dir = entry.path.parent().unwrap_or(&entry.base).to_string_lossy();
    let body = substitute(doc.body, args, &doc.arguments, entry.skill.then_some(dir.as_ref()))?;
    if has_shell_marker(&body) {
        return Err("inline shell substitution is not supported in local commands".into());
    }
    if entry.skill {
        Ok(format!("Base directory for this skill: {dir}\n\n{body}"))
    } else {
        Ok(body)
    }
}

fn manual_entries(root: &Path, legacy: &Path) -> Result<BTreeMap<String, Entry>, String> {
    let mut entries = discover(root, &crate::settings::home()?)?;
    for (name, entry) in discover(root, legacy)? {
        entries.entry(name).or_insert(entry);
    }
    Ok(entries)
}

/// List user-invocable local prompts in deterministic name order.
pub fn list(root: &Path, claude_home: &Path) -> Result<String, String> {
    let mut rows = Vec::new();
    for (name, entry) in manual_entries(root, claude_home)? {
        match load(&entry).and_then(|text| {
            let doc = parse(&text)?;
            if !doc.invocable {
                return Ok(None);
            }
            let description = doc
                .description
                .or_else(|| {
                    doc.body
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .map(|line| line.trim_start_matches('#').trim_start())
                })
                .unwrap_or("Custom command");
            let hint = doc.hint.unwrap_or("");
            Ok(Some(format!(
                "/{}{} — {}",
                name,
                if hint.is_empty() {
                    String::new()
                } else {
                    format!(" {}", display_text(hint, 80))
                },
                display_text(description, 120)
            )))
        }) {
            Ok(Some(row)) => rows.push(row),
            Ok(None) => (),
            Err(reason) => rows.push(format!("/{name} — unavailable: {reason}")),
        }
    }
    Ok(if rows.is_empty() {
        "No local skills or commands found.".into()
    } else {
        rows.join("\n")
    })
}

fn display_text(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn valid_component(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !matches!(name, "." | "..")
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        } // Includes junctions.
    }
    meta.file_type().is_symlink()
}

fn metadata(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !is_link(&meta) => Ok(Some(meta)),
        Ok(_) => Ok(None),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("cannot inspect local command path: {err}")),
    }
}

fn contained(path: &Path, base: &Path) -> Result<PathBuf, String> {
    let resolved = path
        .canonicalize()
        .map_err(|e| format!("cannot resolve local command path: {e}"))?;
    if !resolved.starts_with(base) {
        return Err("local command path escapes its discovery root".into());
    }
    Ok(resolved)
}

/// Main checkout of a linked Git worktree. Both directions of Git's own link must agree.
pub(crate) fn main_checkout(root: &Path) -> Option<PathBuf> {
    let read = |path: &Path| {
        let mut text = String::new();
        File::open(path).ok()?.take(4097).read_to_string(&mut text).ok()?;
        (text.len() <= 4096).then(|| text.trim().to_owned())
    };
    let resolve = |base: &Path, raw: &str| base.join(raw).canonicalize().ok();
    let pointer = root.join(".git");
    if !metadata(&pointer).ok()??.is_file() {
        return None;
    }
    let admin = resolve(root, read(&pointer)?.strip_prefix("gitdir:")?.trim())?;
    let common = resolve(&admin, &read(&admin.join("commondir"))?)?;
    let back = resolve(&admin, &read(&admin.join("gitdir"))?)?;
    let linked = admin.parent() == Some(common.join("worktrees").as_path()) && back == pointer.canonicalize().ok()?;
    (linked && common.file_name()? == ".git").then(|| common.parent().map(Path::to_owned))?
}

/// OpenClaude markdownConfigLoader.ts: a sparse worktree without a subdirectory uses the main
/// checkout's copy. One that is present, even empty or unreadable, stands alone.
fn has_subdirectory(root: &Path, sub: &str) -> bool {
    [".openclaude", ".claude"].iter().any(
        |config| !matches!(root.join(config).join(sub).symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound),
    )
}

fn discover(root: &Path, home: &Path) -> Result<BTreeMap<String, Entry>, String> {
    let root = root
        .canonicalize()
        .map_err(|e| format!("cannot resolve project root: {e}"))?;
    let home = match home.canonicalize() {
        Ok(home) => Some(home),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(format!("cannot resolve user command root: {err}")),
    };
    let main = main_checkout(&root);
    let mut entries = BTreeMap::new();
    let mut remaining = MAX_ENTRIES;
    for (sub, skill) in [("skills", true), ("commands", false)] {
        if !skill {
            if let Some(home) = &home {
                scan_root(home, sub, skill, &mut remaining, &mut entries)?;
            }
        }
        let project = main.as_ref().filter(|_| !has_subdirectory(&root, sub)).unwrap_or(&root);
        for config in [".openclaude", ".claude"] {
            let path = project.join(config);
            if metadata(&path)?.is_some_and(|meta| meta.is_dir()) {
                scan_root(&contained(&path, project)?, sub, skill, &mut remaining, &mut entries)?;
            }
        }
        if skill {
            if let Some(home) = &home {
                scan_root(home, sub, skill, &mut remaining, &mut entries)?;
            }
        }
    }
    Ok(entries)
}

fn scan_root(
    config: &Path,
    sub: &str,
    skill: bool,
    remaining: &mut usize,
    entries: &mut BTreeMap<String, Entry>,
) -> Result<(), String> {
    let dir = config.join(sub);
    if metadata(&dir)?.is_some_and(|meta| meta.is_dir()) {
        let base = contained(&dir, config)?;
        scan(&base, &base, "", skill, 0, remaining, entries)?;
    }
    Ok(())
}

fn scan(
    dir: &Path,
    base: &Path,
    prefix: &str,
    skills_only: bool,
    depth: usize,
    remaining: &mut usize,
    entries: &mut BTreeMap<String, Entry>,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("local command directory depth limit exceeded".into());
    }
    let mut has_skill = false;
    if depth > 0 {
        let skill = dir.join("SKILL.md");
        has_skill = metadata(&skill)?.is_some_and(|meta| meta.is_file());
        if has_skill {
            register(prefix.to_owned(), skill, base, true, entries)?;
        }
        if skills_only {
            return Ok(());
        }
    }
    for item in fs::read_dir(dir).map_err(|e| format!("cannot scan local commands: {e}"))? {
        *remaining = remaining
            .checked_sub(1)
            .ok_or("local command scan entry limit exceeded")?;
        let item = item.map_err(|e| format!("cannot read local command directory entry: {e}"))?;
        let Some(name) = item.file_name().into_string().ok() else {
            continue;
        };
        let path = item.path();
        let Some(meta) = metadata(&path)? else { continue };
        let qualify = |name: &str| {
            if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}:{name}")
            }
        };
        if meta.is_dir() && valid_component(&name) {
            scan(
                &contained(&path, base)?,
                base,
                &qualify(&name),
                skills_only,
                depth + 1,
                remaining,
                entries,
            )?;
        } else if !skills_only && !has_skill && meta.is_file() && name != "SKILL.md" {
            if let Some(stem) = name.strip_suffix(".md").filter(|stem| valid_component(stem)) {
                // A legacy directory skill takes priority over an adjacent same-name .md.
                let skill_dir = dir.join(stem);
                if metadata(&skill_dir)?.is_some_and(|meta| meta.is_dir())
                    && metadata(&skill_dir.join("SKILL.md"))?.is_some_and(|meta| meta.is_file())
                {
                    continue;
                }
                register(qualify(stem), path, base, false, entries)?;
            }
        }
    }
    Ok(())
}

fn register(
    name: String,
    path: PathBuf,
    base: &Path,
    skill: bool,
    entries: &mut BTreeMap<String, Entry>,
) -> Result<(), String> {
    if name.len() <= 256 && !entries.contains_key(&name) {
        if entries.len() == MAX_COMMANDS {
            return Err("local command count limit exceeded".into());
        }
        contained(&path, base)?;
        entries.insert(
            name,
            Entry {
                path,
                base: base.to_owned(),
                skill,
            },
        );
    }
    Ok(())
}

fn load(entry: &Entry) -> Result<String, String> {
    let path = contained(&entry.path, &entry.base)?;
    if path != entry.path || !metadata(&path)?.is_some_and(|meta| meta.is_file()) {
        return Err("local command is no longer a contained regular file".into());
    }
    let file = File::open(path).map_err(|e| format!("cannot open local command: {e}"))?;
    let mut bytes = Vec::new();
    file.take((MAX_FILE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read local command: {e}"))?;
    if bytes.len() > MAX_FILE {
        return Err("local command file exceeds size limit".into());
    }
    String::from_utf8(bytes).map_err(|_| "local command file is not UTF-8".into())
}

struct Document<'a> {
    body: &'a str,
    description: Option<&'a str>,
    hint: Option<&'a str>,
    arguments: Vec<&'a str>,
    invocable: bool,
    model_invocable: bool,
}

fn has_shell_marker(s: &str) -> bool {
    s.contains("!`") || s.contains("```!")
}

fn scalar(s: &str) -> &str {
    let s = s.trim();
    for quote in ['"', '\''] {
        if let Some(value) = s.strip_prefix(quote).and_then(|s| s.strip_suffix(quote)) {
            return value;
        }
    }
    s.split_once(" #").map_or(s, |(value, _)| value.trim_end())
}

fn parse(text: &str) -> Result<Document<'_>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut doc = Document {
        body: text,
        description: None,
        hint: None,
        arguments: Vec::new(),
        invocable: true,
        model_invocable: true,
    };
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(|line| line.trim_end_matches(['\r', '\n'])) == Some("---") {
        let mut offset = text.find('\n').ok_or("unterminated local command frontmatter")? + 1;
        let mut current = "";
        let mut closed = false;
        for line in lines {
            offset += line.len();
            let line = line.trim_end_matches(['\r', '\n']);
            if line == "---" {
                doc.body = &text[offset..];
                closed = true;
                break;
            }
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            if line.starts_with(char::is_whitespace) {
                if current == "arguments" {
                    let item = line
                        .trim_start()
                        .strip_prefix("- ")
                        .ok_or("unsupported arguments frontmatter")?;
                    doc.arguments.push(scalar(item));
                } else if current == "description" && doc.description.is_none() {
                    doc.description = Some(line.trim());
                } else if current == "user-invocable" {
                    return Err("unsupported user-invocable frontmatter".into());
                }
                continue;
            }
            let (key, value) = line.split_once(':').ok_or("invalid local command frontmatter")?;
            let key = scalar(key);
            if !valid_component(key) {
                return Err("invalid local command frontmatter key".into());
            }
            current = key;
            let value = scalar(value);
            match key {
                "allowed-tools" | "hooks" | "shell" | "agent" | "permission-mode" | "permissionMode" => {
                    return Err(format!("unsupported local command frontmatter: {key}"));
                }
                "context" if value != "inline" => return Err("unsupported local command context".into()),
                "model" if value != "inherit" => return Err("unsupported local command model override".into()),
                "disable-model-invocation" => match value {
                    "true" => doc.model_invocable = false,
                    "false" => (),
                    _ => return Err("unsupported disable-model-invocation frontmatter".into()),
                },
                "user-invocable" => match value {
                    "true" => (),
                    "false" => doc.invocable = false,
                    _ => return Err("unsupported user-invocable frontmatter".into()),
                },
                "description" => doc.description = (!matches!(value, "" | ">" | ">-" | "|" | "|-")).then_some(value),
                "argument-hint" => doc.hint = Some(value),
                "arguments" => {
                    doc.arguments.clear();
                    if let Some(list) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                        doc.arguments
                            .extend(list.split(',').map(scalar).filter(|s| !s.is_empty()));
                    } else {
                        doc.arguments.extend(value.split_whitespace());
                    }
                }
                _ => (), // Metadata never changes the runtime configuration.
            }
        }
        if !closed {
            return Err("unterminated local command frontmatter".into());
        }
    }
    if doc.arguments.len() > 64 || doc.arguments.iter().any(|arg| arg.len() > 64) {
        return Err("local command argument name limit exceeded".into());
    }
    if has_shell_marker(doc.body) {
        return Err("inline shell substitution is not supported in local commands".into());
    }
    Ok(doc)
}

fn tokenize(args: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut active = false;
    let mut chars = args.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => {
                quote = Some(c);
                active = true;
            }
            (Some(q), c) if q == c => quote = None,
            (None | Some('"'), '\\')
                if chars
                    .peek()
                    .is_some_and(|c| c.is_whitespace() || matches!(c, '\\' | '\'' | '"')) =>
            {
                word.push(chars.next().unwrap());
                active = true;
            }
            (None, c) if c.is_whitespace() => {
                if active {
                    words.push(std::mem::take(&mut word));
                    active = false;
                }
            }
            _ => {
                word.push(c);
                active = true;
            }
        }
    }
    if quote.is_some() {
        return args.split_whitespace().map(str::to_owned).collect();
    }
    if active {
        words.push(word);
    }
    words
}

fn substitute(body: &str, args: &str, names: &[&str], dir: Option<&str>) -> Result<String, String> {
    fn word(c: char) -> bool {
        c.is_ascii_alphanumeric() || c == '_'
    }
    fn index(s: &str) -> Option<usize> {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then_some(s.len())
    }
    let words = tokenize(args);
    let get = |digits: &str| {
        digits
            .parse::<usize>()
            .ok()
            .and_then(|n| words.get(n))
            .map_or("", String::as_str)
    };
    let mut out = String::new();
    let mut rest = body;
    let mut replaced_args = false;
    while let Some((before, after)) = rest.split_once('$') {
        out.push_str(before);
        let named = names.iter().enumerate().find_map(|(n, &key)| {
            if key.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            after
                .strip_prefix(key)
                .filter(|tail| !tail.starts_with(|c| word(c) || c == '['))
                .map(|tail| (words.get(n).map_or("", String::as_str), tail))
        });
        let positional = || {
            if let Some(tail) = after.strip_prefix("ARGUMENTS") {
                if let Some((digits, suffix)) = tail.strip_prefix('[').and_then(|s| s.split_once(']')) {
                    if index(digits).is_some() {
                        return Some((get(digits), suffix));
                    }
                }
                return Some((args, tail));
            }
            let digits = after.trim_start_matches(|c: char| c.is_ascii_digit());
            let n = after.len() - digits.len();
            (n > 0 && !digits.starts_with(word)).then(|| (get(&after[..n]), digits))
        };
        if let Some((value, tail)) = named.or_else(positional) {
            out.push_str(value);
            rest = tail;
            replaced_args = true;
        } else if let Some((dir, tail)) = dir.zip(after.strip_prefix("{CLAUDE_SKILL_DIR}")) {
            out.push_str(&dir.replace('\\', "/"));
            rest = tail;
        } else {
            out.push('$');
            rest = after;
        }
        if out.len() > MAX_PROMPT {
            return Err("expanded local command exceeds size limit".into());
        }
    }
    out.push_str(rest);
    if !replaced_args && !args.is_empty() {
        out.push_str("\n\nARGUMENTS: ");
        out.push_str(args);
    }
    if out.len() > MAX_PROMPT {
        return Err("expanded local command exceeds size limit".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_and_named_arguments_are_inserted_without_reinterpretation() {
        let doc =
            parse("---\r\narguments: [first, second]\r\n---\r\n$first / $ARGUMENTS[1] / $0 / $3 / $ARGUMENTS").unwrap();
        assert_eq!(
            substitute(doc.body, "'$1' \"two words\"", &doc.arguments, None).unwrap(),
            "$1 / two words / $1 /  / '$1' \"two words\""
        );
        assert_eq!(
            substitute("No placeholders", "raw args", &[], None).unwrap(),
            "No placeholders\n\nARGUMENTS: raw args"
        );
    }

    #[test]
    fn shell_snippets_and_privilege_frontmatter_are_rejected() {
        for text in [
            "Run !`example`",
            "```!\nexample\n```",
            "---\n'allowed-tools': [Bash]\n---\nbody",
            "---\ncontext: fork\n---\nbody",
            "---\nhooks:\n  PreToolUse: []\n---\nbody",
        ] {
            assert!(parse(text).is_err(), "accepted {text}");
        }
        assert!(!parse("---\nuser-invocable: false\n---\nbody").unwrap().invocable);
    }

    #[test]
    fn typed_and_model_skill_permissions_are_independent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let home = root.join("user");
        let skill = root.join(".openclaude/skills/demo");
        fs::create_dir_all(&skill).unwrap();
        let path = skill.join("SKILL.md");
        let input = serde_json::json!({"skill":"/demo", "args":"hello"});
        fs::write(&path, "---\ndisable-model-invocation: true\n---\n$0").unwrap();
        assert!(invoke(root, &home, &input).is_err());
        assert!(expand(root, &home, "/demo hello").unwrap().ends_with("hello"));
        fs::write(&path, "---\nuser-invocable: false\n---\n$0").unwrap();
        assert!(expand(root, &home, "/demo hello").is_err());
        assert!(invoke(root, &home, &input).unwrap().ends_with("hello"));
    }

    #[test]
    fn a_linked_worktree_borrows_only_missing_subdirectories() {
        let dir = tempfile::tempdir().unwrap();
        let (main, tree, home) = (
            dir.path().join("main"),
            dir.path().join("tree"),
            dir.path().join("user"),
        );
        let admin = main.join(".git/worktrees/tree");
        for path in [
            &admin,
            &tree,
            &main.join(".openclaude/skills/shared"),
            &main.join(".openclaude/commands"),
        ] {
            fs::create_dir_all(path).unwrap();
        }
        fs::write(main.join(".openclaude/skills/shared/SKILL.md"), "from main").unwrap();
        fs::write(main.join(".openclaude/commands/hello.md"), "from main").unwrap();
        fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        fs::write(admin.join("gitdir"), format!("{}\n", tree.join(".git").display())).unwrap();

        // Present but empty: no holes filled. The other subdirectory is still borrowed.
        fs::create_dir_all(tree.join(".claude/commands")).unwrap();
        let found = discover(&tree, &home).unwrap();
        assert!(found.contains_key("shared"));
        assert!(!found.contains_key("hello"));
        fs::create_dir_all(tree.join(".openclaude/skills")).unwrap();
        assert!(discover(&tree, &home).unwrap().is_empty());

        // A pointer that Git does not confirm from the other side borrows nothing.
        fs::remove_dir(tree.join(".openclaude/skills")).unwrap();
        fs::write(admin.join("gitdir"), main.join("elsewhere").to_str().unwrap()).unwrap();
        assert!(discover(&tree, &home).unwrap().is_empty());
    }

    #[test]
    fn repeated_placeholders_cannot_amplify_arguments_past_output_budget() {
        assert!(substitute(&"$ARGUMENTS".repeat(32), &"x".repeat(MAX_ARGS), &[], None).is_err());
    }
}
