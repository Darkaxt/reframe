//! Skill discovery (user, project, installed plugins), YAML frontmatter parsing, classification (`management` vs
//! `operative`), and attached-copy comparison.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::role::Role;
use super::transcript::SkillCopy;

/// What the last line of an attached skill copy says when Claude Code cut it (at 20,000 characters): `[... skill content
/// truncated for compaction; use Read on the skill path …]`, or `… for compaction. Its Path is a label, not a file. …`.
pub(crate) const TRUNCATED_MARK: &str = "[... skill content truncated for compaction";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SkillKind {
    Management { roles: Vec<String> },
    Operative,
}

#[derive(Debug, Clone)]
pub(crate) struct SkillDoc {
    /// As the client names it: a plugin's is `plugin:skill`.
    pub name: String,
    pub kind: SkillKind,
    pub unlabelled_must_invoke: bool,
    /// The folders of the projects it is for (`metadata.projects`); None without that field: every project. A field that
    /// cannot be read gives an empty list: no folder counts.
    pub projects: Option<Vec<PathBuf>>,
    pub path: PathBuf,
    pub raw: String,
    pub body: String,
    pub hash8: String,
}

impl SkillDoc {
    /// Its name and file: another folder may have another skill of the same name.
    pub(crate) fn identity(&self) -> String {
        format!("{} {}", self.name.to_ascii_lowercase(), normalize_path_cmp(&self.path))
    }

    pub(crate) fn is_for_projects(&self) -> bool {
        self.projects.is_some()
    }

    /// Whether `cwd` is in one of its projects; true for a skill of every project.
    pub(crate) fn applies_in(&self, cwd: Option<&Path>) -> bool {
        self.projects
            .as_ref()
            .is_none_or(|projects| cwd.is_some_and(|cwd| projects.iter().any(|p| is_in(cwd, p))))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttachedStatus {
    Current,
    Outdated,
    Cut,
    Uncomparable,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SkillRoots {
    pub user_skills_dir: Option<PathBuf>,
    pub project_skills_dirs: Vec<PathBuf>,
    pub installed_plugins_json: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
}

impl SkillRoots {
    pub(crate) fn discover(is_agy: bool, cwd: Option<&Path>) -> Self {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from);
        let claude_home = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".claude")));

        let user_skills_dir = if is_agy {
            home.as_ref().map(|h| h.join(".agents").join("skills"))
        } else {
            claude_home.as_ref().map(|c| c.join("skills"))
        };
        let installed_plugins_json = (!is_agy)
            .then(|| {
                claude_home
                    .as_ref()
                    .map(|c| c.join("plugins").join("installed_plugins.json"))
            })
            .flatten();

        let mut project_skills_dirs = Vec::new();
        if let Some(dir) = cwd.filter(|p| !p.as_os_str().is_empty()) {
            let stop_at = git_root(dir);
            for ancestor in dir.ancestors() {
                let claude_skills = ancestor.join(".claude").join("skills");
                if claude_skills.is_dir() {
                    project_skills_dirs.push(claude_skills);
                }
                if is_agy {
                    let agents_skills = ancestor.join(".agents").join("skills");
                    if agents_skills.is_dir() {
                        project_skills_dirs.push(agents_skills);
                    }
                }
                if stop_at.is_none() || stop_at.as_deref() == Some(ancestor) {
                    break;
                }
            }
        }

        Self {
            user_skills_dir,
            project_skills_dirs,
            installed_plugins_json,
            cwd: cwd.map(Path::to_path_buf),
        }
    }
}

fn git_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors().find(|a| a.join(".git").exists()).map(Path::to_path_buf)
}

/// Loads skills from plugins (lowest precedence), user folder, and project folders (highest precedence).
pub(crate) fn load_all(roots: &SkillRoots) -> HashMap<String, SkillDoc> {
    let mut by_name: HashMap<String, SkillDoc> = HashMap::new();
    if let Some(plugins_file) = roots.installed_plugins_json.as_deref() {
        for (plugin, dir) in plugin_skill_dirs(plugins_file, roots.cwd.as_deref()) {
            load_skills_dir(&dir, Some(&plugin), &mut by_name);
        }
    }
    if let Some(user_dir) = roots.user_skills_dir.as_deref() {
        load_skills_dir(user_dir, None, &mut by_name);
    }
    // Ancestors are collected nearest-first; load farthest-first so closer project dirs override.
    for proj_dir in roots.project_skills_dirs.iter().rev() {
        load_skills_dir(proj_dir, None, &mut by_name);
    }
    by_name
}

/// The skill folders of the plugins that apply in `cwd`, each with its plugin's name.
fn plugin_skill_dirs(plugins_file: &Path, cwd: Option<&Path>) -> Vec<(String, PathBuf)> {
    let Ok(text) = std::fs::read_to_string(plugins_file) else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(plugins) = root.get("plugins").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for (key, installs) in plugins {
        // "plugin@marketplace"
        let plugin = key.split('@').next().unwrap_or(key);
        let Some(list) = installs.as_array() else {
            continue;
        };
        for item in list {
            // Installed for one project (or for one person in it): there, and in the folders below it.
            if matches!(item["scope"].as_str(), Some("project" | "local")) {
                let project = item["projectPath"].as_str().filter(|p| !p.is_empty());
                if !project.is_some_and(|p| cwd.is_some_and(|c| is_in(c, Path::new(p)))) {
                    continue;
                }
            }
            if let Some(install_path) = item["installPath"].as_str().filter(|s| !s.is_empty()) {
                let skills_dir = Path::new(install_path).join("skills");
                if skills_dir.is_dir() {
                    dirs.push((plugin.to_owned(), skills_dir));
                }
            }
        }
    }
    dirs
}

/// Whether `path` is `folder` or below it: `app-old` is not in `app`.
fn is_in(path: &Path, folder: &Path) -> bool {
    let (path, folder) = (normalize_path_cmp(path), normalize_path_cmp(folder));
    path.strip_prefix(&folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A path to compare by its text: one case, one separator, and without `.` and `..`, which do not leave the drive or share.
pub(crate) fn normalize_path_cmp(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    let share = text.starts_with("//");
    let root = if share { 2 } else { 1 };
    let mut parts: Vec<&str> = Vec::new();
    for part in text.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if part != ".." {
            parts.push(part);
        } else if parts.len() > root {
            parts.pop();
        }
    }
    let lead = if share {
        "//"
    } else if text.starts_with('/') {
        "/"
    } else {
        ""
    };
    format!("{lead}{}", parts.join("/"))
}

fn load_skills_dir(dir: &Path, plugin: Option<&str>, out: &mut HashMap<String, SkillDoc>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for entry in paths {
        let skill_file = entry.join("SKILL.md");
        if !skill_file.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&skill_file) else {
            continue;
        };
        let fallback_name = entry.file_name().and_then(|n| n.to_str()).unwrap_or("").to_owned();
        if let Some(mut doc) = parse_skill(&raw, &skill_file, &fallback_name) {
            if let Some(plugin) = plugin {
                doc.name = format!("{plugin}:{}", doc.name);
            }
            out.insert(doc.name.to_ascii_lowercase(), doc);
        }
    }
}

/// Parses a `SKILL.md` file's frontmatter (`name`, `description`, `metadata.kind`, `metadata.roles`,
/// `metadata.projects`) and body.
pub(crate) fn parse_skill(raw: &str, path: &Path, fallback_name: &str) -> Option<SkillDoc> {
    let normalized = normalize_newlines(raw);
    let (front, body) = split_frontmatter(&normalized);
    let parsed = front.map(parse_frontmatter).unwrap_or_default();
    let name = if !parsed.name.is_empty() {
        parsed.name
    } else if !fallback_name.is_empty() {
        fallback_name.to_owned()
    } else {
        return None;
    };
    let kind = match parsed.kind.as_deref() {
        Some(k) if k.eq_ignore_ascii_case("management") => SkillKind::Management { roles: parsed.roles },
        _ => SkillKind::Operative,
    };
    let unlabelled_must_invoke = parsed.kind.is_none() && description_says_must_invoke(&parsed.description);
    let hash8 = short_hash(&normalized);
    Some(SkillDoc {
        name,
        kind,
        unlabelled_must_invoke,
        projects: parsed
            .projects
            .map(|list| list.into_iter().map(PathBuf::from).collect()),
        path: path.to_path_buf(),
        raw: raw.to_owned(),
        body: body.to_owned(),
        hash8,
    })
}

fn short_hash(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    format!("{:02x}{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2], digest[3])
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(after_open) = text.strip_prefix("---\n") else {
        return (None, text);
    };
    let mut offset = 0usize;
    for line in after_open.split('\n') {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            let front = &after_open[..offset];
            let body_start = (offset + line.len() + 1).min(after_open.len());
            return (Some(front), &after_open[body_start..]);
        }
        offset += line.len() + 1;
    }
    (None, text)
}

#[derive(Default)]
struct Frontmatter {
    name: String,
    description: String,
    kind: Option<String>,
    roles: Vec<String>,
    projects: Option<Vec<String>>,
}

fn parse_frontmatter(front: &str) -> Frontmatter {
    let mut fm = Frontmatter::default();
    let lines: Vec<&str> = front.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let indent = leading_spaces(line);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if indent == 0 {
            if let Some((key, raw_val)) = trimmed.split_once(':') {
                let key = key.trim();
                let val = raw_val.trim();
                match key {
                    "name" => {
                        fm.name = unquote(val);
                        i += 1;
                    }
                    "description" => {
                        let (desc, next_i) = read_scalar_or_block(&lines, i, val);
                        fm.description = desc;
                        i = next_i;
                    }
                    "metadata" if val.is_empty() => {
                        i = parse_metadata_block(&lines, i + 1, &mut fm);
                    }
                    _ => i += 1,
                }
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    fm
}

fn parse_metadata_block(lines: &[&str], mut i: usize, fm: &mut Frontmatter) -> usize {
    let mut base_indent: Option<usize> = None;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        let indent = leading_spaces(line);
        if indent == 0 {
            break;
        }
        let base = *base_indent.get_or_insert(indent);
        if indent < base {
            break;
        }
        if indent == base {
            if let Some((key, raw_val)) = trimmed.split_once(':') {
                let key = key.trim();
                let val = raw_val.trim();
                match key {
                    "kind" => {
                        let v = unquote(val);
                        if !v.is_empty() {
                            fm.kind = Some(v);
                        }
                        i += 1;
                    }
                    "roles" | "projects" => {
                        let (list, next_i) = if val.is_empty() {
                            parse_block_list(lines, i + 1, indent)
                        } else {
                            (parse_inline_list_or_scalar(val), i + 1)
                        };
                        if key == "roles" {
                            fm.roles = list;
                        } else {
                            fm.projects = Some(list);
                        }
                        i = next_i;
                    }
                    _ => i += 1,
                }
                continue;
            }
        }
        i += 1;
    }
    i
}

fn parse_inline_list_or_scalar(val: &str) -> Vec<String> {
    let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        let scalar = unquote(val);
        let items = scalar.split(',').map(|item| unquote(item.trim()));
        return items.filter(|s| !s.is_empty()).collect();
    };
    // A comma in quotes belongs to its item.
    let mut quote = None;
    let items = inner.split(|c: char| {
        match quote {
            Some(open) if c == open => quote = None,
            None if matches!(c, '"' | '\'') => quote = Some(c),
            _ => {}
        }
        c == ',' && quote.is_none()
    });
    items
        .map(|item| unquote(item.trim()))
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_block_list(lines: &[&str], mut i: usize, parent_indent: usize) -> (Vec<String>, usize) {
    let mut out = Vec::new();
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        let indent = leading_spaces(line);
        // A list may stand as deep as its key.
        if indent < parent_indent || (indent == parent_indent && !trimmed.starts_with('-')) {
            break;
        }
        if let Some(item) = trimmed.strip_prefix('-') {
            let v = unquote(item.trim());
            if !v.is_empty() {
                out.push(v);
            }
            i += 1;
        } else {
            break;
        }
    }
    (out, i)
}

fn read_scalar_or_block(lines: &[&str], start: usize, val: &str) -> (String, usize) {
    if matches!(val, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
        let mut parts = Vec::new();
        let mut i = start + 1;
        while i < lines.len() {
            let line = lines[i];
            if !line.trim().is_empty() && leading_spaces(line) == 0 {
                break;
            }
            parts.push(line.trim());
            i += 1;
        }
        return (parts.join(" ").trim().to_owned(), i);
    }
    let mut text = unquote(val);
    let mut i = start + 1;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || leading_spaces(line) == 0 {
            break;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(trimmed);
        i += 1;
    }
    (text, i)
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ' || b == b'\t').count()
}

fn unquote(text: &str) -> String {
    let t = text.trim();
    if t.len() >= 2 && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\''))) {
        t[1..t.len() - 1].to_owned()
    } else {
        t.to_owned()
    }
}

fn description_says_must_invoke(desc: &str) -> bool {
    let lower = desc.to_ascii_lowercase();
    lower.contains("must be invoked")
        || lower.contains("must invoke")
        || lower.contains("must be used")
        || lower.contains("must be read")
}

/// The file a copy came from: by the folder it names, else by the client's own name for it.
pub(crate) fn find_doc<'a>(copy: &SkillCopy, skills: &'a HashMap<String, SkillDoc>) -> Option<&'a SkillDoc> {
    let folder = copy.folder.as_deref().map(|f| normalize_path_cmp(Path::new(f)));
    let by_folder = folder.and_then(|f| {
        skills
            .values()
            .find(|doc| doc.path.parent().is_some_and(|p| normalize_path_cmp(p) == f))
    });
    by_folder.or_else(|| {
        copy.named
            .then(|| skills.get(&copy.name.to_ascii_lowercase()))
            .flatten()
    })
}

/// The file a copy is known to come from: when it names its folder, only the skill in it.
pub(crate) fn source_doc<'a>(copy: &SkillCopy, skills: &'a HashMap<String, SkillDoc>) -> Option<&'a SkillDoc> {
    let doc = find_doc(copy, skills)?;
    let own = doc.path.parent().map(normalize_path_cmp);
    let named = copy.folder.as_deref().map(|f| normalize_path_cmp(Path::new(f)));
    (named.is_none() || named == own).then_some(doc)
}

/// Compares a client-attached skill copy against the current disk file.
pub(crate) fn compare_attached(attached_content: &str, disk_skill: Option<&SkillDoc>) -> AttachedStatus {
    let normalized = normalize_newlines(attached_content);
    let last_line = normalized.trim_end().rsplit('\n').next().unwrap_or("");
    if last_line.contains(TRUNCATED_MARK) {
        return AttachedStatus::Cut;
    }
    let Some(disk) = disk_skill else {
        return AttachedStatus::Uncomparable;
    };
    let attached_body = strip_base_dir_header(&normalized).trim();
    let folder = disk.path.parent().map(|p| p.to_string_lossy().replace('\\', "/"));
    let disk_body = disk
        .body
        .replace("${CLAUDE_SKILL_DIR}", folder.as_deref().unwrap_or_default());
    if same_body(attached_body, disk_body.trim()) {
        AttachedStatus::Current
    } else {
        AttachedStatus::Outdated
    }
}

/// Whether the client's copy is this file's text: it fills in `$ARGUMENTS`, or adds `ARGUMENTS: …` at the end when the
/// skill was called with some and does not name them.
fn same_body(attached: &str, disk: &str) -> bool {
    let mut parts = disk.split("$ARGUMENTS");
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = attached.strip_prefix(first) else {
        return false;
    };
    let mut parts = parts.peekable();
    if parts.peek().is_none() {
        let extra = rest.trim();
        return extra.is_empty() || extra.starts_with("ARGUMENTS:");
    }
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return rest.ends_with(part);
        }
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    true
}

fn strip_base_dir_header(text: &str) -> &str {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("Base directory for this skill:") {
        match rest.find('\n') {
            Some(nl) => &rest[nl + 1..],
            None => "",
        }
    } else {
        trimmed
    }
}

/// Returns management skills applicable to `role`, sorted by skill name.
pub(crate) fn management_skills_for_role(skills: &HashMap<String, SkillDoc>, role: Role) -> Vec<&SkillDoc> {
    let mut out: Vec<&SkillDoc> = skills
        .values()
        .filter(|doc| match &doc.kind {
            SkillKind::Management { roles } => roles.iter().any(|r| role.matches_metadata_role(r)),
            SkillKind::Operative => false,
        })
        .collect();
    out.sort_by_key(|a| a.name.to_ascii_lowercase());
    out
}

/// Returns `(name, path)` of unlabelled skills whose description says they must be invoked, sorted by name.
pub(crate) fn unlabelled_must_invoke(skills: &HashMap<String, SkillDoc>) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = skills
        .values()
        .filter(|doc| doc.unlabelled_must_invoke)
        .map(|doc| (doc.name.clone(), doc.path.clone()))
        .collect();
    out.sort_by_key(|(name, _)| name.to_ascii_lowercase());
    out
}
