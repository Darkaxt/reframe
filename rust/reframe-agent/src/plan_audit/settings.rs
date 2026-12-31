//! Owner choices only. Never read a project configuration file for review consent.
use super::*;
use std::io::{Read, Write};

const MODES: [&str; 4] = ["inherit", "manual", "audit", "audit-and-revise"];

pub(super) fn project(root: &Path) -> String {
    digest(&root.to_string_lossy().to_lowercase())
}
fn location(root: &Path, id: Option<uuid::Uuid>) -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Some(dir) = super::tests::FIXTURE.with(|p| p.borrow().clone()) {
        return Ok(dir.join(format!(
            "{}.json",
            id.map(|v| v.to_string()).unwrap_or_else(|| "project".into())
        )));
    }
    let home = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("No user data directory")?);
    if !home.is_absolute() {
        return Err("User directory is not absolute".into());
    }
    let dir = home.join("ReframeAgent").join("plan-review").join(project(root));
    if dir.starts_with(root) {
        return Err("Review settings cannot live in the workspace".into());
    }
    Ok(dir.join(format!(
        "{}.json",
        id.map(|v| v.to_string()).unwrap_or_else(|| "project".into())
    )))
}
fn read(path: &Path) -> Result<Value, String> {
    let mut bytes = Vec::new();
    match std::fs::File::open(path) {
        Ok(f) => {
            f.take(16385).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(e) => return Err(e.to_string()),
    }
    if bytes.len() > 16384 {
        return Err("Review settings exceed 16 KiB".into());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if !value.is_object() {
        return Err("Invalid review settings".into());
    }
    Ok(value)
}
fn update(path: &Path, key: &str, value: Value) -> Result<(), String> {
    let dir = path.parent().ok_or("Missing review settings folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(|e| e.to_string())?;
    fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "Review settings are busy")?;
    let mut current = read(path)?;
    current[key] = value;
    let bytes = serde_json::to_vec(&current).map_err(|e| e.to_string())?;
    if bytes.len() > 16384 {
        return Err("Review settings exceed 16 KiB".into());
    }
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    file.write_all(&bytes)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}
fn mode(value: &Value, default: &str) -> Result<String, String> {
    match value.get("mode") {
        None => Ok(default.into()),
        Some(v) => v
            .as_str()
            .filter(|s| MODES.contains(s))
            .map(str::to_owned)
            .ok_or_else(|| "Invalid review mode".into()),
    }
}
fn effective(project: &str, thread: &str) -> &'static str {
    let selected = if thread == "inherit" { project } else { thread };
    match selected {
        "audit" => "audit",
        "audit-and-revise" => "audit-and-revise",
        _ => "manual",
    }
}
impl Session {
    pub(crate) fn audit_settings(&self) -> Result<Value, String> {
        let global = read(&location(self.history.launch_root(), None)?)?;
        let local = read(&location(self.history.launch_root(), Some(self.history.id))?)?;
        let p = mode(&global, "manual")?;
        let t = mode(&local, "inherit")?;
        Ok(
            json!({"project":p,"thread":t,"effective":effective(&p,&t),"inputs":local["inputs"],"direct":local["direct"]==true}),
        )
    }
    /// Typed relative to the current directory, kept relative to the workspace.
    fn input_path(&self, raw: &str) -> Option<String> {
        use std::path::Component;
        let boundary = self.boundary(&self.root);
        let below = self.root.strip_prefix(&boundary).ok()?;
        let mut path = below.to_owned();
        for part in Path::new(raw).components() {
            match part {
                Component::Normal(name) => path.push(name),
                Component::ParentDir if !below.as_os_str().is_empty() => {
                    if !path.pop() {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        if raw.is_empty() || path.as_os_str().is_empty() {
            return None;
        }
        // Unchanged spelling where nothing moved.
        if below.as_os_str().is_empty() {
            return Some(raw.to_owned());
        }
        path.to_str().map(str::to_owned)
    }
    pub(crate) fn audit_command(&self, args: &str) -> Result<String, String> {
        let thread = location(self.history.launch_root(), Some(self.history.id))?;
        let command = args.split_whitespace().collect::<Vec<_>>();
        match command.as_slice(){
            ["audit-mode"]=>(),
            ["audit-mode",scope,value] if matches!(*scope,"project"|"thread") && MODES.contains(value) && !(*scope=="project" && *value=="inherit")=>{
                let file=location(self.history.launch_root(),(*scope=="thread").then_some(self.history.id))?;
                update(&file,"mode",json!(value))?;
            },
            ["audit-direct",choice] if matches!(*choice,"codex-subscription"|"off")=>update(&thread,"direct",json!(*choice=="codex-subscription"))?,
            ["audit-inputs",..]=>{
                let input=args.trim_start_matches("audit-inputs").trim();
                let paths=input.split('|').map(|p| self.input_path(p.trim())).collect::<Option<Vec<_>>>().filter(|p| (2..=9).contains(&p.len()));
                let Some(paths)=paths else {
                    return Err("Use /plan audit-inputs criteria.md | source.rs [| more files]. Only workspace-relative paths.".into());
                };
                update(&thread,"inputs",json!(paths))?;
            },
            _=>return Err("Use /plan audit-mode [project|thread manual|audit|audit-and-revise] (thread also accepts inherit), /plan audit-inputs criteria.md | source.rs, or /plan audit-direct codex-subscription|off".into()),
        }
        Ok(format!(
            "Plan review: {}. Direct mode uses only subscription quota; no paid API or automatic fallback.",
            self.audit_settings()?
        ))
    }
}
#[test]
fn thread_choice_wins_and_unknown_is_manual() {
    assert_eq!(effective("audit", "inherit"), "audit");
    assert_eq!(effective("audit-and-revise", "manual"), "manual");
    assert_eq!(effective("manual", "audit-and-revise"), "audit-and-revise");
    assert_eq!(effective("invalid", "inherit"), "manual");
}
