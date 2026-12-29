//! The delete guard: Reframe's PreToolUse hook (matcher `Bash|PowerShell|Monitor|Write|Edit`, spawn_plan's
//! hook_settings_json) refuses a thread's delete of a protected path (LLM Coordinator, the elevation broker,
//! transactional-cleanup's state, Reframe's own install, drive roots and the Temp roots themselves) and of another
//! thread's scratch folder (a direct child of a Temp root). Threads run with permissions bypassed, so this hook is
//! what stops a broad `rm -rf` with a wildcard.
//!
//! A command is split into segments; a segment deletes when it runs rm/rmdir/rd/del/erase/Remove-Item, find with
//! -delete or -exec rm, git clean, git worktree remove, robocopy /MIR or /PURGE, or an interpreter one-liner with a
//! delete call. Its targets are resolved (msys and WSL forms, `~`, environment variables, the cwd tracked through
//! `cd`) and compared case-insensitively with `/` separators. Anything else is allowed: the guard never blocks a
//! command that only mentions a protected path. A heredoc's body is its command's input: code for an interpreter,
//! commands for a shell, data for anything else. rmdir/rd without /s or -Recurse only removes empty folders and is
//! allowed.
//!
//! Scratch ownership: the first session that creates, writes into, works in or names a not-yet-existing Temp child
//! claims it (never `llm-coordinator*`, the Coordinator's gate folders); ownership is kept in `scratch-owners.json` in
//! the host's folder and never moves. The folder ledger (ledger.rs) is recorded in the same step.

mod ledger;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::files::Files;

pub const ADVICE: &str = "Reframe blocks recursive/wildcard deletes of protected paths and of other threads' scratch. Use the transactional-cleanup skill (reviewed snapshot + exact-file ticket) for anything there.";
const STORE: &str = "scratch-owners.json";
const NEVER_CLAIMED: &str = "llm-coordinator";
const MAX_DEPTH: usize = 4;
/// Calls in interpreter code (python/node/PowerShell) that delete; lower case.
const DELETE_CALLS: [&str; 15] = [
    "shutil.rmtree",
    "os.remove",
    "os.unlink",
    "os.rmdir",
    ".unlink(",
    ".rmdir(",
    "rmsync",
    "rmdirsync",
    "unlinksync",
    "rimraf",
    "directory.delete",
    "file.delete",
    "]::delete",
    "remove-item",
    "fs.rm(",
];

/// Those that delete one file and fail on a folder.
const FILE_CALLS: [&str; 5] = ["os.remove", "os.unlink", ".unlink(", "unlinksync", "file.delete"];
/// Code that goes through a folder: what it deletes is not named.
const LISTINGS: [&str; 8] = [
    "walk",
    "listdir",
    "scandir",
    "iterdir",
    "glob",
    "readdir",
    "getfiles",
    "enumerate",
];

static GUARD: OnceLock<Guard> = OnceLock::new();

/// Sets the host's guard up: ownership kept in `dir`, denials logged to host.log.
pub fn install(dir: &Path, log: Files) {
    let roots = Roots::standard(&|name| std::env::var(name).ok());
    let _ = GUARD.set(Guard::new(roots, HashMap::new(), Some(dir.join(STORE)), Some(log)));
}

/// The PreToolUse answer that refuses the call, if the guard refuses it.
pub fn check(session: &str, payload: &Value) -> Option<Value> {
    let deny = GUARD.get()?.decide(session, payload)?;
    Some(deny_answer(&deny.reason))
}

pub fn deny_answer(reason: &str) -> Value {
    json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason,
    } })
}

/// Normalised (lower case, `/`, no trailing slash) roots.
pub struct Roots {
    /// Deleting in, at or above one is refused.
    pub protected: Vec<String>,
    /// Deleting one or above one is refused; their direct children are threads' scratch.
    pub temp: Vec<String>,
}

impl Roots {
    pub fn standard(env: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut protected = Vec::new();
        if let Some(local) = env("LOCALAPPDATA").filter(|l| !l.is_empty()) {
            protected.push(format!("{local}/Tools/llm-coordinator"));
            protected.push(format!("{local}/Tools/transactional-cleanup/state"));
        }
        protected.push("D:/Tools/llm-coordinator".into());
        protected.push("C:/Program Files/Darka.WindowsElevationBroker".into());
        protected.push("D:/Tools/Reframe".into());
        Self::new(&protected, &["D:/Temp".into(), "E:/Temp".into()])
    }

    pub fn new(protected: &[String], temp: &[String]) -> Self {
        let norm = |list: &[String]| -> Vec<String> {
            list.iter()
                .filter_map(|p| clean(&to_drive(&p.replace('\\', "/").to_lowercase())?))
                .collect()
        };
        Self {
            protected: norm(protected),
            temp: norm(temp),
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Deny {
    pub matched: String,
    pub reason: String,
}

pub struct Guard {
    roots: Roots,
    /// Variables looked up before the environment (tests), upper case names.
    vars: HashMap<String, String>,
    owners: Mutex<BTreeMap<String, String>>,
    store: Option<PathBuf>,
    ledger: Option<ledger::Ledger>,
    log: Option<Files>,
}

#[derive(Default)]
struct Scan {
    deletes: Vec<String>,
    /// Paths a command names; a Temp child among them that does not exist is claimed.
    mentions: Vec<String>,
    /// Paths created or written into, and working folders: their Temp child is claimed.
    claims: Vec<String>,
}

impl Guard {
    pub fn new(roots: Roots, vars: HashMap<String, String>, store: Option<PathBuf>, log: Option<Files>) -> Self {
        let owners = store
            .as_ref()
            .and_then(|s| std::fs::read_to_string(s).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|v| v.get("owners").cloned())
            .and_then(|o| serde_json::from_value::<BTreeMap<String, String>>(o).ok())
            .unwrap_or_default();
        Self {
            roots,
            vars,
            owners: Mutex::new(owners),
            ledger: store.as_deref().and_then(Path::parent).map(ledger::Ledger::new),
            store,
            log,
        }
    }

    /// The refusal of the tool call in `payload` by `session`, if any. Claims scratch as a side effect.
    pub fn decide(&self, session: &str, payload: &Value) -> Option<Deny> {
        let tool = payload.get("tool_name")?.as_str()?;
        let input = payload.get("tool_input");
        let text = |key: &str| input.and_then(|i| i.get(key)).and_then(Value::as_str);
        let cwd = payload
            .get("cwd")
            .and_then(Value::as_str)
            .and_then(|c| self.resolve(c, None));
        let mut scan = Scan::default();
        if let Some(cwd) = &cwd {
            scan.claims.push(cwd.clone());
        }
        let command = match tool {
            "Bash" | "PowerShell" | "Monitor" => {
                let command = text("command")?;
                self.scan_command(command, cwd.clone(), &mut scan, 0);
                command
            }
            "Write" | "Edit" | "MultiEdit" => {
                if let Some(path) = text("file_path").and_then(|p| self.resolve(p, cwd.as_deref())) {
                    scan.claims.push(path);
                }
                ""
            }
            _ => return None,
        };
        self.claim(session, &scan);
        let deny = scan.deletes.iter().find_map(|target| self.judge(session, target))?;
        if let Some(log) = &self.log {
            log.log(
                "delete guard denied",
                json!({ "session": session, "tool": tool, "matched": deny.matched,
                    "command": command.chars().take(200).collect::<String>() }),
            );
        }
        Some(deny)
    }

    /// The owner of each Temp child, as stored.
    pub fn owner(&self, key: &str) -> Option<String> {
        self.owners.lock().ok()?.get(&key.to_lowercase()).cloned()
    }

    fn claim(&self, session: &str, scan: &Scan) {
        let mut wanted: Vec<String> = scan
            .claims
            .iter()
            .filter_map(|p| self.temp_child(p))
            .map(|(k, _)| k)
            .collect();
        wanted.extend(
            scan.mentions
                .iter()
                .filter_map(|p| self.temp_child(p))
                .filter(|(k, _)| !Path::new(k).exists())
                .map(|(k, _)| k)
                // A mention is text: a sentence or a printf template is not a folder.
                .filter(|k| !k.rsplit('/').next().unwrap_or("").contains(char::is_whitespace)),
        );
        let Ok(mut owners) = self.owners.lock() else { return };
        let mut claimed = Vec::new();
        for key in wanted {
            let name = key.rsplit('/').next().unwrap_or("");
            if name.starts_with(NEVER_CLAIMED) || has_glob(name) || !plausible_name(name) || owners.contains_key(&key) {
                continue;
            }
            owners.insert(key.clone(), session.to_string());
            claimed.push(key);
        }
        if !claimed.is_empty() {
            if let Some(store) = &self.store {
                let temp = store.with_extension("json.tmp");
                let text = json!({ "owners": &*owners }).to_string();
                if std::fs::write(&temp, text).is_ok() {
                    let _ = std::fs::rename(&temp, store);
                }
            }
        }
        drop(owners);
        if let Some(ledger) = &self.ledger {
            ledger.record(session, &claimed, &scan.claims, &scan.mentions);
        }
    }

    /// `path`'s Temp child: (its key `<temp root>/<name>`, the rest below it).
    fn temp_child(&self, path: &str) -> Option<(String, String)> {
        self.roots.temp.iter().find_map(|root| {
            let rest = path.strip_prefix(root.as_str())?.strip_prefix('/')?;
            let (name, below) = rest.split_once('/').unwrap_or((rest, ""));
            (!name.is_empty()).then(|| (format!("{root}/{name}"), below.to_string()))
        })
    }

    fn judge(&self, session: &str, target: &str) -> Option<Deny> {
        let deny = |matched: &str, why: String| {
            Some(Deny {
                matched: matched.to_string(),
                reason: format!("Reframe refused deleting {target}: {why}. {ADVICE}"),
            })
        };
        if let Some(at) = target.find(['*', '?', '[']) {
            let prefix = &target[..at];
            // A protected root: no wildcard in, at or above it. A Temp root: none that can match it or above it;
            // a wildcard among or inside its children is judged by the children below.
            for root in &self.roots.protected {
                if root.starts_with(prefix) || inside(prefix, root) {
                    return deny(root, format!("the wildcard can match the protected path {root}"));
                }
            }
            for root in &self.roots.temp {
                if root.starts_with(prefix) {
                    return deny(root, format!("the wildcard can match the protected path {root}"));
                }
            }
            for root in &self.roots.temp {
                let Some(rest) = prefix.strip_prefix(root.as_str()).and_then(|r| r.strip_prefix('/')) else {
                    continue;
                };
                if rest.contains('/') {
                    break; // the Temp child is literal: judged below
                }
                let pattern = target[root.len() + 1..].split('/').next().unwrap_or("");
                let children = std::fs::read_dir(root).into_iter().flatten().flatten();
                for child in children {
                    let name = child.file_name().to_string_lossy().to_lowercase();
                    if glob_match(pattern, &name) {
                        if let Some(why) = self.foreign(session, &format!("{root}/{name}")) {
                            return deny(&format!("{root}/{name}"), why);
                        }
                    }
                }
                return None;
            }
        } else {
            if is_drive(target) {
                return deny(target, "it is a drive root".into());
            }
            for root in &self.roots.protected {
                if target == root || inside(target, root) || inside(root, target) {
                    return deny(root, format!("the protected path {root} would be deleted"));
                }
            }
            for root in &self.roots.temp {
                if target == root || inside(root, target) {
                    return deny(root, format!("the shared scratch root {root} would be deleted"));
                }
            }
        }
        let (key, _) = self.temp_child(target)?;
        let why = self.foreign(session, &key)?;
        deny(&key, why)
    }

    /// Why the Temp child `key` is not `session`'s to delete in; None when it is (or does not exist).
    fn foreign(&self, session: &str, key: &str) -> Option<String> {
        match self.owner(key) {
            Some(owner) if owner == session => None,
            Some(owner) => Some(format!("{key} is the scratch of another thread ({owner})")),
            None if Path::new(key).exists() => Some(format!("{key} is scratch this thread has not claimed")),
            None => None,
        }
    }

    fn var(&self, name: &str, cwd: Option<&str>) -> Option<String> {
        let upper = name.to_uppercase();
        if let Some(v) = self.vars.get(&upper) {
            return Some(v.clone());
        }
        if upper == "PWD" {
            return cwd.map(str::to_string);
        }
        std::env::var(&upper)
            .ok()
            .or_else(|| (upper == "HOME").then(|| self.var("USERPROFILE", cwd)).flatten())
            .filter(|v| !v.is_empty())
    }

    /// `raw` with `~` and variables expanded; None if a variable is unknown.
    fn expand(&self, raw: &str, cwd: Option<&str>) -> Option<String> {
        let mut s = raw.to_string();
        if s == "~" || s.starts_with("~/") || s.starts_with("~\\") {
            s = format!("{}{}", self.var("HOME", cwd)?, &s[1..]);
        }
        let chars: Vec<char> = s.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        while i < chars.len() {
            let c = chars[i];
            if c == '$' {
                let (name, next) = if chars.get(i + 1) == Some(&'{') {
                    let end = chars[i + 2..].iter().position(|&c| c == '}')? + i + 2;
                    (chars[i + 2..end].iter().collect::<String>(), end + 1)
                } else {
                    let mut j = i + 1;
                    let rest: String = chars[j..].iter().collect::<String>().to_lowercase();
                    if rest.starts_with("env:") {
                        j += 4;
                    }
                    let start = j;
                    while j < chars.len() && is_name(chars[j]) {
                        j += 1;
                    }
                    (chars[start..j].iter().collect::<String>(), j)
                };
                let name = name
                    .strip_prefix("env:")
                    .or_else(|| name.strip_prefix("ENV:"))
                    .unwrap_or(&name)
                    .to_string();
                if name.is_empty() {
                    out.push(c);
                    i += 1;
                    continue;
                }
                out.push_str(&self.var(&name, cwd)?);
                i = next;
            } else if c == '%' {
                let end = chars[i + 1..].iter().position(|&c| c == '%').map(|p| p + i + 1);
                match end {
                    Some(end) if end > i + 1 && chars[i + 1..end].iter().all(|&c| is_name(c)) => {
                        let name: String = chars[i + 1..end].iter().collect();
                        out.push_str(&self.var(&name, cwd)?);
                        i = end + 1;
                    }
                    _ => {
                        out.push(c);
                        i += 1;
                    }
                }
            } else {
                out.push(c);
                i += 1;
            }
        }
        Some(out)
    }

    /// `raw` as a normalised absolute path; None when it cannot be told.
    pub fn resolve(&self, raw: &str, cwd: Option<&str>) -> Option<String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        let s = self.expand(raw, cwd)?.replace('\\', "/").to_lowercase();
        if s.starts_with("//") {
            return None;
        }
        let absolute = match to_drive(&s) {
            Some(path) => path,
            None if s.starts_with('/') => return None,
            None => format!("{}/{s}", cwd?),
        };
        clean(&absolute)
    }

    fn resolve_all(&self, words: &[String], cwd: Option<&str>) -> Vec<String> {
        words.iter().filter_map(|w| self.resolve(w, cwd)).collect()
    }

    fn scan_command(&self, command: &str, mut cwd: Option<String>, scan: &mut Scan, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let mut previous: Vec<String> = Vec::new();
        // A heredoc's body is its command's input, not commands: it is taken out before the command is split.
        let (outer, bodies) = heredocs(command);
        let mut bodies = bodies.into_iter();
        let mut previous_input: Option<String> = None;
        for (_, segment, piped) in segments(&outer) {
            let opens = heredoc_ops(&segment).len();
            let own: Vec<String> = bodies.by_ref().take(opens).collect();
            let input = if !own.is_empty() {
                Some(own.join("\n"))
            } else if piped {
                previous_input.take()
            } else {
                None
            };
            previous_input = if opens > 0 { input.clone() } else { None };
            let mut words = words(&segment);
            // Leading assignments and wrappers.
            while let Some(first) = words.first() {
                let lower = first.to_lowercase();
                if let Some((name, value)) = assignment(first) {
                    if matches!(name.to_uppercase().as_str(), "TEMP" | "TMP" | "TMPDIR") {
                        scan.claims.extend(self.resolve(&value, cwd.as_deref()));
                    }
                    words.remove(0);
                } else if (lower == "$env:temp" || lower == "$env:tmp") && words.get(1).map(String::as_str) == Some("=")
                {
                    if let Some(value) = words.get(2) {
                        scan.claims.extend(self.resolve(value, cwd.as_deref()));
                    }
                    words.clear();
                } else if matches!(
                    lower.as_str(),
                    "sudo" | "command" | "exec" | "nohup" | "time" | "env" | "nice" | "call" | "xargs"
                ) {
                    words.remove(0);
                    if lower == "xargs" {
                        while words.first().is_some_and(|w| w.starts_with('-')) {
                            words.remove(0);
                        }
                    }
                } else {
                    break;
                }
            }
            let Some(first) = words.first().cloned() else { continue };
            let args = &words[1..];
            let name = program(&first);
            let start_cwd = cwd.clone();
            let here = start_cwd.as_deref();
            for (i, arg) in args.iter().enumerate() {
                let value = arg.split_once('=').map(|(k, v)| (k.to_lowercase(), v.to_string()));
                match value {
                    Some((k, v)) if k == "--scratch-root" || k == "--work-directory" => {
                        scan.claims.extend(self.resolve(&v, here))
                    }
                    _ if matches!(arg.to_lowercase().as_str(), "--scratch-root" | "--work-directory") => {
                        if let Some(v) = args.get(i + 1) {
                            scan.claims.extend(self.resolve(v, here));
                        }
                    }
                    _ if pathlike(arg) && !arg.starts_with('-') => scan.mentions.extend(self.resolve(arg, here)),
                    _ => {}
                }
            }
            let mut deletes: Vec<String> = Vec::new();
            match name.as_str() {
                "cd" | "chdir" | "set-location" | "sl" | "pushd" => {
                    let to = args.iter().find(|a| !a.starts_with('-') && !cmd_flag(a));
                    let next = match to {
                        Some(to) => self.resolve(to, here),
                        None => self.var("HOME", here).and_then(|h| self.resolve(&h, None)),
                    };
                    if let Some(next) = next {
                        scan.claims.push(next.clone());
                        cwd = Some(next);
                    }
                }
                "mkdir" | "md" | "new-item" | "ni" | "touch" | "tee" | "out-file" | "set-content" => {
                    let paths = positional(
                        args,
                        &["-itemtype", "-type", "-value", "-encoding", "-m", "-mode"],
                        false,
                    );
                    scan.claims.extend(self.resolve_all(&paths, here));
                }
                // rmdir/rd without /s or -Recurse removes only empty folders: nothing can be lost.
                "rmdir" | "rd"
                    if !args.iter().any(|a| {
                        let a = a.to_lowercase();
                        a == "/s" || a.starts_with("-r")
                    }) => {}
                "rm" | "rmdir" | "rd" | "del" | "erase" | "remove-item" | "ri" | "unlink" => {
                    let cmd_style = matches!(name.as_str(), "rmdir" | "rd" | "del" | "erase");
                    let skip = ["-include", "-exclude", "-filter", "-erroraction", "-ea", "-stream"];
                    let paths = positional(args, &skip, cmd_style);
                    deletes = self.resolve_all(&paths, here);
                    if paths.is_empty() && piped {
                        deletes = previous.clone();
                    }
                }
                "find" => {
                    let lower: Vec<String> = args.iter().map(|a| a.to_lowercase()).collect();
                    let exec_rm = lower.windows(2).any(|w| {
                        matches!(w[0].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                            && matches!(program(&w[1]).as_str(), "rm" | "rmdir" | "del" | "unlink")
                    });
                    if lower.iter().any(|a| a == "-delete") || exec_rm {
                        let starts: Vec<String> = args
                            .iter()
                            .take_while(|a| !a.starts_with('-') && *a != "(" && *a != "!")
                            .cloned()
                            .collect();
                        deletes = if starts.is_empty() {
                            here.map(str::to_string).into_iter().collect()
                        } else {
                            self.resolve_all(&starts, here)
                        };
                    }
                }
                "git" => self.scan_git(args, here, scan, &mut deletes),
                "robocopy" => {
                    if args
                        .iter()
                        .any(|a| matches!(a.to_lowercase().as_str(), "/mir" | "/purge"))
                    {
                        let paths = positional(args, &[], true);
                        deletes.extend(paths.get(1).and_then(|d| self.resolve(d, here)));
                    }
                }
                "cmd" => {
                    if let Some(at) = args
                        .iter()
                        .position(|a| matches!(a.to_lowercase().as_str(), "/c" | "/k"))
                    {
                        self.scan_command(&args[at + 1..].join(" "), cwd.clone(), scan, depth + 1);
                    }
                }
                "bash" | "sh" | "zsh" | "dash" => {
                    if let Some(at) = args
                        .iter()
                        .position(|a| a.starts_with('-') && !a.starts_with("--") && a.ends_with('c'))
                    {
                        self.scan_command(&args[at + 1..].join(" "), cwd.clone(), scan, depth + 1);
                    } else if let Some(input) = &input {
                        // Commands given to a shell on its input.
                        self.scan_command(input, cwd.clone(), scan, depth + 1);
                    }
                }
                "wsl" => {
                    // wsl [-d distro] [-u user] [-e|--exec|--] command...
                    let mut at = 0;
                    while let Some(a) = args.get(at) {
                        match a.as_str() {
                            "-d" | "--distribution" | "-u" | "--user" | "--cd" => at += 2,
                            "-e" | "--exec" | "--" => at += 1,
                            _ => break,
                        }
                    }
                    if at < args.len() {
                        self.scan_command(&args[at..].join(" "), cwd.clone(), scan, depth + 1);
                    }
                }
                _ => {}
            }
            // PowerShell's -Command, and code given to an interpreter.
            if matches!(name.as_str(), "powershell" | "pwsh") {
                if let Some(at) = args.iter().position(|a| {
                    let a = a.to_lowercase();
                    a.len() >= 2 && "-command".starts_with(&a)
                }) {
                    self.scan_command(&args[at + 1..].join(" "), cwd.clone(), scan, depth + 1);
                }
            }
            let interpreter = matches!(
                name.as_str(),
                "python"
                    | "python3"
                    | "py"
                    | "pythonw"
                    | "node"
                    | "deno"
                    | "bun"
                    | "powershell"
                    | "pwsh"
                    | "ruby"
                    | "perl"
            ) || first.starts_with('[');
            if interpreter {
                // The code: its input (a heredoc's body, or piped from one), a PowerShell static call as written, else
                // its arguments.
                let code: Vec<&str> = if let Some(input) = &input {
                    vec![input.as_str()]
                } else if first.starts_with('[') {
                    vec![segment.as_str()]
                } else {
                    args.iter().map(String::as_str).collect()
                };
                for text in code {
                    deletes.extend(self.code_deletes(text, here));
                }
            }
            previous = self.resolve_all(&positional(args, &[], false), here);
            scan.deletes.extend(deletes);
        }
    }

    /// The paths interpreter code deletes: the path literals on its lines that make a delete call, or, when those
    /// lines name none (the path is in a variable), every path literal in it. Code without a delete call deletes nothing.
    /// Code that deletes single files and lists no folder leaves alone a folder above the protected ones (`~`, joined
    /// with a name elsewhere).
    fn code_deletes(&self, text: &str, cwd: Option<&str>) -> Vec<String> {
        let calls = |line: &str| {
            let lower = line.to_lowercase();
            DELETE_CALLS.iter().any(|call| lower.contains(call))
        };
        let paths = |line: &str| -> Vec<String> {
            literals(line)
                .into_iter()
                .chain(std::iter::once(line.to_string()))
                .filter(|l| pathlike(l) && !l.contains(char::is_whitespace) && !escapes_only(l))
                .collect()
        };
        let lines: Vec<&str> = text.lines().filter(|l| calls(l)).collect();
        if lines.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<String> = lines.iter().flat_map(|l| paths(l)).collect();
        if found.is_empty() {
            found = paths(text);
        }
        let lower = text.to_lowercase();
        let files_only = !LISTINGS.iter().any(|word| lower.contains(word))
            && !DELETE_CALLS
                .iter()
                .any(|call| !FILE_CALLS.contains(call) && lower.contains(call));
        let above = |path: &str| {
            let mut roots = self.roots.protected.iter().chain(&self.roots.temp);
            !has_glob(path) && (is_drive(path) || roots.any(|root| inside(root, path)))
        };
        let targets = found.iter().filter_map(|l| self.resolve(l, cwd));
        targets.filter(|path| !(files_only && above(path))).collect()
    }

    fn scan_git(&self, args: &[String], cwd: Option<&str>, scan: &mut Scan, deletes: &mut Vec<String>) {
        let mut dir = cwd.map(str::to_string);
        let mut i = 0;
        while i < args.len() && args[i].starts_with('-') {
            if args[i] == "-C" {
                dir = args.get(i + 1).and_then(|d| self.resolve(d, cwd));
                i += 1;
            } else if args[i] == "-c" {
                i += 1;
            }
            i += 1;
        }
        let Some(sub) = args.get(i) else { return };
        let rest = &args[i + 1..];
        let here = dir.as_deref();
        let value_flags = [
            "-b",
            "-B",
            "--branch",
            "--depth",
            "-o",
            "--origin",
            "--reference",
            "--config",
            "-c",
            "--filter",
            "-e",
            "--exclude",
            "--template",
            "--separate-git-dir",
        ];
        let paths = positional(rest, &value_flags, false);
        match sub.as_str() {
            "clean" => {
                if !rest.iter().any(|a| {
                    a == "-n" || a == "--dry-run" || (a.starts_with('-') && !a.starts_with("--") && a.contains('n'))
                }) {
                    if paths.is_empty() {
                        deletes.extend(dir.clone());
                    } else {
                        deletes.extend(self.resolve_all(&paths, here));
                    }
                }
            }
            "clone" => {
                if paths.len() >= 2 {
                    scan.claims.extend(self.resolve(&paths[paths.len() - 1], here));
                } else if let Some(url) = paths.first() {
                    let base = url.trim_end_matches('/').rsplit(['/', '\\', ':']).next().unwrap_or("");
                    scan.claims.extend(self.resolve(base.trim_end_matches(".git"), here));
                }
            }
            "worktree" => match paths.first().map(String::as_str) {
                Some("add") => scan.claims.extend(paths.get(1).and_then(|p| self.resolve(p, here))),
                Some("remove") => deletes.extend(paths.get(1).and_then(|p| self.resolve(p, here))),
                _ => {}
            },
            _ => {}
        }
    }
}

/// `inner` is strictly inside `outer`.
fn inside(inner: &str, outer: &str) -> bool {
    inner.len() > outer.len() && inner.starts_with(outer) && inner.as_bytes()[outer.len()] == b'/'
}

fn is_drive(path: &str) -> bool {
    path.len() == 2 && path.ends_with(':')
}

fn has_glob(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

/// A folder name, not a command fragment the parse took for one (`$(ls`, `2>`, `|`, `%s`, `"x"`).
fn plausible_name(name: &str) -> bool {
    !name.contains(['$', '|', '<', '>', '%', '"', '\'', '`', ';', '&', '(', ')', ':', '\n'])
}

/// A lower-case `/` path in drive form (`d:/x`) from drive, msys (`/d/x`, `/cygdrive/d/x`) or WSL (`/mnt/d/x`) forms.
fn to_drive(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Some(format!("{}:/{}", &s[..1], &s[2..]));
    }
    for prefix in ["/mnt/", "/cygdrive/", "/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            let r = rest.as_bytes();
            if !r.is_empty() && r[0].is_ascii_alphabetic() && (r.len() == 1 || r[1] == b'/') {
                return Some(format!("{}:/{}", &rest[..1], rest.get(2..).unwrap_or("")));
            }
        }
    }
    None
}

/// `d:/a/./b/../c/` → `d:/a/c`; a drive alone is `d:`.
fn clean(path: &str) -> Option<String> {
    let (drive, rest) = path.split_at(2);
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let mut out = drive.to_string();
    for p in parts {
        out.push('/');
        out.push_str(p.trim_end_matches(['"', '\'']));
    }
    Some(out)
}

/// A command's name: its file name, lower case, without .exe/.cmd/.bat.
fn program(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word).to_lowercase();
    for ext in [".exe", ".cmd", ".bat"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    base
}

fn assignment(word: &str) -> Option<(String, String)> {
    let (name, value) = word.split_once('=')?;
    let mut chars = name.chars();
    let ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then(|| (name.to_string(), value.to_string()))
}

/// A cmd.exe switch (`/s`, `/q`, `/MIR`): a slash and a short word without another slash.
fn cmd_flag(word: &str) -> bool {
    word.starts_with('/')
        && word.len() <= 7
        && !word[1..].contains(['/', '\\'])
        && word[1..].chars().all(|c| c.is_ascii_alphanumeric() || c == ':')
}

/// A code literal made only of escape sequences (`"\n"`, `"\r\n"`, `'\t'`): text, not a path (as an MSYS path, `\n`
/// would be the root of drive N:).
fn escapes_only(literal: &str) -> bool {
    let b = literal.as_bytes();
    !b.is_empty() && b.len() % 2 == 0 && b.chunks(2).all(|c| c[0] == b'\\' && c[1].is_ascii_alphanumeric())
}

fn pathlike(word: &str) -> bool {
    let b = word.as_bytes();
    word.contains(['/', '\\'])
        || word.starts_with(['~', '$', '%'])
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// A command's arguments that are not switches (nor redirections), skipping the values of `value_flags`.
fn positional(args: &[String], value_flags: &[&str], cmd_style: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut dashes = false;
    while i < args.len() {
        let a = &args[i];
        let lower = a.to_lowercase();
        let switch = !dashes && ((a.starts_with('-') && a.len() > 1) || (cmd_style && cmd_flag(a)));
        if !dashes && a == "--" {
            dashes = true;
        } else if a.contains(['>', '<']) || a.is_empty() {
            if a.ends_with('>') || a.ends_with('<') {
                i += 1; // the redirection's file
            }
        } else if !dashes && value_flags.iter().any(|f| f.eq_ignore_ascii_case(&lower)) {
            i += 1;
        } else if !switch {
            // -Path / -LiteralPath are switches before their value: the value is positional.
            out.push(a.clone());
        }
        i += 1;
    }
    out
}

/// The command's segments, split on unquoted `&&`, `||`, `;`, `|`, `&` and newlines: (start, text, piped into).
fn segments(command: &str) -> Vec<(usize, String, bool)> {
    let chars: Vec<(usize, char)> = command.char_indices().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let (mut start, mut piped) = (0, false);
    let (mut single, mut double) = (false, false);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i].1;
        let next = chars.get(i + 1).map(|x| x.1);
        if single {
            single = c != '\'';
        } else if double {
            if (c == '\\' || c == '`') && next == Some('"') {
                current.push(c);
                current.push('"');
                i += 2;
                continue;
            }
            double = c != '"';
        } else if c == '\'' {
            single = true;
        } else if c == '"' {
            double = true;
        } else if matches!(c, ';' | '\n' | '\r' | '|' | '&') {
            let redirect = c == '&' && (current.ends_with(['>', '<']) || next == Some('>'));
            if !redirect {
                let pair = (c == '|' || c == '&') && next == Some(c);
                if !current.trim().is_empty() {
                    out.push((start, std::mem::take(&mut current), piped));
                }
                current.clear();
                piped = c == '|' && !pair;
                i += if pair { 2 } else { 1 };
                start = chars.get(i).map_or(command.len(), |x| x.0);
                continue;
            }
        }
        current.push(c);
        i += 1;
    }
    if !current.trim().is_empty() {
        out.push((start, current, piped));
    }
    out
}

/// The heredoc operators (`<<WORD`, `<<-'WORD'`, not `<<<`) of a line, as their delimiters.
fn heredoc_ops(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < chars.len() {
        if chars[i] != '<' || chars[i + 1] != '<' || chars.get(i + 2) == Some(&'<') || (i > 0 && chars[i - 1] == '<') {
            i += 1;
            continue;
        }
        let mut j = i + 2;
        if chars.get(j) == Some(&'-') {
            j += 1;
        }
        while chars.get(j).is_some_and(|c| *c == ' ' || *c == '\t') {
            j += 1;
        }
        let mut word = String::new();
        if let Some(&quote) = chars.get(j).filter(|c| **c == '\'' || **c == '"') {
            j += 1;
            while let Some(&c) = chars.get(j) {
                j += 1;
                if c == quote {
                    break;
                }
                word.push(c);
            }
        } else {
            while let Some(&c) = chars.get(j) {
                if c.is_whitespace() || matches!(c, ';' | '|' | '&' | ')' | '<' | '>') {
                    break;
                }
                if c != '\\' {
                    word.push(c);
                }
                j += 1;
            }
        }
        if !word.is_empty() {
            out.push(word);
        }
        i = j;
    }
    out
}

/// The command without its heredoc bodies, and the bodies in order. A body whose closing line never comes is left in
/// the command (it was not a heredoc: `<<` in a string, say), so nothing is hidden from the scan.
fn heredocs(command: &str) -> (String, Vec<String>) {
    let lines: Vec<&str> = command.split('\n').collect();
    let mut outer: Vec<&str> = Vec::new();
    let mut bodies = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        outer.push(line);
        i += 1;
        let ops = heredoc_ops(line);
        if ops.is_empty() {
            continue;
        }
        let mut at = i;
        let mut found = Vec::new();
        for delimiter in &ops {
            let Some(end) = (at..lines.len()).find(|k| lines[*k].trim() == delimiter.as_str()) else {
                break;
            };
            found.push(lines[at..end].join("\n"));
            at = end + 1;
        }
        if found.len() == ops.len() {
            bodies.extend(found);
            i = at;
        }
    }
    (outer.join("\n"), bodies)
}

/// A segment's words, quotes removed.
fn words(segment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let (mut single, mut double) = (false, false);
    let chars: Vec<char> = segment.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if single {
            if c == '\'' {
                single = false;
            } else {
                word.push(c);
            }
        } else if double {
            if (c == '\\' || c == '`') && chars.get(i + 1) == Some(&'"') {
                word.push('"');
                i += 1;
            } else if c == '"' {
                double = false;
            } else {
                word.push(c);
            }
        } else if c == '\'' {
            single = true;
            started = true;
        } else if c == '"' {
            double = true;
            started = true;
        } else if c.is_whitespace() {
            if started || !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
            started = false;
        } else {
            word.push(c);
        }
        i += 1;
    }
    if started || !word.is_empty() {
        out.push(word);
    }
    out
}

/// The string literals in code: '…', "…" and `…`.
fn literals(code: &str) -> Vec<String> {
    let chars: Vec<char> = code.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let quote = chars[i];
        if matches!(quote, '\'' | '"' | '`') {
            let mut text = String::new();
            let mut j = i + 1;
            while j < chars.len() && chars[j] != quote {
                if chars[j] == '\\' && chars.get(j + 1) == Some(&quote) {
                    j += 1;
                }
                text.push(chars[j]);
                j += 1;
            }
            out.push(text);
            i = j + 1;
        } else {
            i += 1;
        }
    }
    out
}

/// Shell wildcard match (`*`, `?`, `[set]`, `[!set]`) of a lower-case name.
fn glob_match(pattern: &str, name: &str) -> bool {
    fn go(p: &[char], n: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|k| go(&p[1..], &n[k..])),
            Some('?') => !n.is_empty() && go(&p[1..], &n[1..]),
            Some('[') => {
                let Some(end) = p.iter().skip(1).position(|&c| c == ']').map(|e| e + 1) else {
                    return n.first() == Some(&'[') && go(&p[1..], &n[1..]);
                };
                let Some(&c) = n.first() else { return false };
                let set = &p[1..end];
                let (negate, set) = match set.first() {
                    Some('!' | '^') => (true, &set[1..]),
                    _ => (false, set),
                };
                let mut hit = false;
                let mut k = 0;
                while k < set.len() {
                    if k + 2 < set.len() && set[k + 1] == '-' {
                        hit |= set[k] <= c && c <= set[k + 2];
                        k += 3;
                    } else {
                        hit |= set[k] == c;
                        k += 1;
                    }
                }
                hit != negate && go(&p[end + 1..], &n[1..])
            }
            Some(&c) => n.first() == Some(&c) && go(&p[1..], &n[1..]),
        }
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.chars().collect();
    go(&p, &n)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) struct Fixture {
        pub(super) dir: PathBuf,
        guard: Guard,
        pub(super) dtemp: String,
        etemp: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    pub(super) fn fixture(tag: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("reframe-deleteguard-{tag}-{}", crate::files::random_hex(6)));
        let slash = |p: PathBuf| p.to_string_lossy().replace('\\', "/");
        let dtemp = slash(dir.join("dtemp"));
        let etemp = slash(dir.join("etemp"));
        std::fs::create_dir_all(dir.join("dtemp")).unwrap();
        std::fs::create_dir_all(dir.join("etemp")).unwrap();
        let local = slash(dir.join("home").join("AppData").join("Local"));
        let vars: HashMap<String, String> = [
            ("LOCALAPPDATA".to_string(), local.clone()),
            ("HOME".into(), slash(dir.join("home"))),
        ]
        .into();
        let standard = Roots::standard(&|n| vars.get(n).cloned());
        let roots = Roots {
            protected: standard.protected,
            temp: Roots::new(&[], &[dtemp.clone(), etemp.clone()]).temp,
        };
        let guard = Guard::new(roots, vars, Some(dir.join(STORE)), None);
        Fixture {
            dir,
            guard,
            dtemp,
            etemp,
        }
    }

    pub(super) fn bash(command: &str, cwd: &str) -> Value {
        json!({ "tool_name": "Bash", "tool_input": { "command": command }, "cwd": cwd })
    }

    /// `c:/x/y` as msys `/c/x/y`.
    fn msys(path: &str) -> String {
        format!("/{}{}", path[..1].to_lowercase(), &path[2..])
    }

    #[test]
    fn denies_protected_and_foreign_deletes() {
        let f = fixture("deny");
        std::fs::create_dir_all(format!("{}/other", f.etemp)).unwrap();
        std::fs::create_dir_all(format!("{}/llm-coordinator-gate", f.dtemp)).unwrap();
        let cwd = "C:/work";
        for command in [
            r#"rm -rf "$LOCALAPPDATA/Tools/llm-coordinator/bin""#.to_string(),
            "cd /d/Tools/llm-coordinator && rm -rf runtime".into(),
            format!("find {} -name 'llm-*' -delete", f.dtemp),
            format!(r"Remove-Item -Recurse -Force {}\other", f.etemp.replace('/', "\\")),
            r#"python -c "import shutil; shutil.rmtree(r'D:\Tools\llm-coordinator')""#.into(),
            format!("rm -rf {}/*", msys(&f.dtemp)),
            r"cmd /c rmdir /s /q D:\Tools\Reframe".into(),
            "rm -rf D:/Tools".into(),
            "rm -rf /d/T*".into(),
            "cd D:/ && rm -rf *".into(),
            "rm -rf ~".into(),
            format!("rm -rf {}", f.dtemp),
            format!("ls {} | xargs rm -rf", f.etemp),
            "git -C D:/Tools/Reframe/hooks clean -fdx".into(),
            r"cmd /c rd /s /q D:\Tools\Reframe".into(),
            // A heredoc's code still counts, the commands after it too.
            "python - <<'EOF'\nimport shutil\nshutil.rmtree(r'D:\\Tools\\Reframe')\nEOF".into(),
            "python - <<'EOF'\nimport shutil\np = 'D:/Tools/Reframe'\nshutil.rmtree(p)\nEOF".into(),
            "python - <<'EOF'\nimport os\nr = os.path.expanduser('~')\nfor d, _, n in os.walk(r):\n  for f in n: os.remove(os.path.join(d, f))\nEOF".into(),
            "python - <<'EOF'\nimport os\np = 'D:/Tools/Reframe/x.json'\nos.remove(p)\nEOF".into(),
            "cat <<'EOF' > x.txt\nhello\nEOF\nrm -rf D:/Tools/Reframe".into(),
            "bash <<'EOF'\nrm -rf D:/Tools/Reframe\nEOF".into(),
        ] {
            let deny = f.guard.decide("s1", &bash(&command, cwd));
            assert!(deny.is_some(), "allowed: {command}");
            assert!(deny.unwrap().reason.ends_with(ADVICE));
        }
        let ps = |tool: &str| json!({ "tool_name": tool, "tool_input": { "command": "Get-ChildItem $env:LOCALAPPDATA\\Tools\\llm-coordinator | Remove-Item -Recurse" }, "cwd": cwd });
        assert!(["PowerShell", "Monitor"]
            .iter()
            .all(|tool| f.guard.decide("s1", &ps(tool)).is_some()));
        // Another thread's claimed scratch stays its own.
        let mine = format!("{}/mine", f.dtemp);
        assert!(f.guard.decide("s2", &bash(&format!("mkdir -p {mine}"), cwd)).is_none());
        std::fs::create_dir_all(&mine).unwrap();
        let deny = f
            .guard
            .decide("s1", &bash(&format!("rm -rf {mine}/build"), cwd))
            .unwrap();
        assert_eq!(deny.matched, mine.to_lowercase());
        assert!(deny.reason.contains("another thread (s2)"));
    }

    #[test]
    fn allows_own_scratch_and_harmless_commands() {
        let f = fixture("allow");
        let cwd = "C:/work";
        // A Write claims a new Temp folder; its thread may then delete it, a wildcard over it included.
        let file = format!("{}/job/notes.txt", f.dtemp);
        let write = json!({ "tool_name": "Write", "tool_input": { "file_path": file, "content": "x" }, "cwd": cwd });
        assert!(f.guard.decide("s1", &write).is_none());
        std::fs::create_dir_all(format!("{}/job", f.dtemp)).unwrap();
        assert_eq!(f.guard.owner(&format!("{}/job", f.dtemp)).as_deref(), Some("s1"));
        for command in [
            format!("rm -rf {}/job", f.dtemp),
            format!("rm -rf {}/job/*", msys(&f.dtemp)),
            format!("rm -rf {}/j*", f.dtemp),
            format!("cd {}/job && rm -rf out", f.dtemp),
            "ls D:/Tools/llm-coordinator".into(),
            "cat D:/Tools/Reframe/profiles/x.json | grep rm".into(),
            "grep -r 'shutil.rmtree' D:/Tools/llm-coordinator".into(),
            "rm file.txt".into(),
            "rm -rf build/ && cargo build 2>&1 | tail".into(),
            r"del /q C:\work\old.log".into(),
            // Empty-only folder removal, and delete words that are data, not calls.
            format!("rmdir {}/other-thread/a {}/other-thread", f.dtemp, f.dtemp),
            "cat > notes.md <<'EOF'\nrm -rf D:/Tools/Reframe\nEOF\nls".into(),
            "cd C:/work && python - <<'EOF'\ns = s.replace('Remove-Item -LiteralPath $x', 'Remove-Item $y')\nEOF\nC=\"$LOCALAPPDATA/Tools/llm-coordinator/bin/coordinator-client.exe\"; \"$C\" gate status".into(),
            // One file below a folder named elsewhere in the code.
            "python - <<'EOF'\nimport os\nh = os.path.expanduser('~')\nm = h + '/notes/'\nos.remove(m + 'old.md')\nEOF".into(),
            // Escape-sequence literals in code that only writes a delete call as text are not drive roots.
            r#"cd C:/work && python - <<'EOF'
nl = "\r\n" if x else "\n"
t = "        Directory.Delete(root, true);"
EOF"#
                .into(),
        ] {
            assert_eq!(f.guard.decide("s1", &bash(&command, cwd)), None, "denied: {command}");
        }
        // The owner is kept across restarts; the gate folders are never claimed.
        let again = Guard::new(
            Roots::new(&[], std::slice::from_ref(&f.dtemp)),
            HashMap::new(),
            Some(f.dir.join(STORE)),
            None,
        );
        assert_eq!(again.owner(&format!("{}/job", f.dtemp)).as_deref(), Some("s1"));
        let gate = format!("{}/llm-coordinator-x", f.dtemp);
        assert!(f.guard.decide("s1", &bash(&format!("mkdir {gate}"), cwd)).is_none());
        assert_eq!(f.guard.owner(&gate), None);
        // Command fragments and sentences are not folders.
        for name in ["out%s", "two words"] {
            let command = format!("printf '%s\\n' \"{}/{name}\"", f.dtemp);
            assert!(f.guard.decide("s1", &bash(&command, cwd)).is_none());
            assert_eq!(f.guard.owner(&format!("{}/{name}", f.dtemp)), None, "claimed: {name}");
        }
        assert!(!plausible_name("$(ls") && !plausible_name("2>") && plausible_name("build-20261205"));
    }

    #[test]
    fn paths_normalise() {
        let f = fixture("norm");
        let g = &f.guard;
        assert_eq!(g.resolve(r"D:\Temp\X\..\y\", None).as_deref(), Some("d:/temp/y"));
        assert_eq!(g.resolve("/mnt/e/Temp/a", None).as_deref(), Some("e:/temp/a"));
        assert_eq!(g.resolve("/d", None).as_deref(), Some("d:"));
        assert_eq!(g.resolve("sub/x", Some("d:/w")).as_deref(), Some("d:/w/sub/x"));
        assert_eq!(g.resolve("/dev/null", None), None);
        assert_eq!(g.resolve("$NO_SUCH_VAR_REFRAME/x", None), None);
        let local = f
            .dir
            .join("home")
            .join("AppData")
            .join("Local")
            .to_string_lossy()
            .replace('\\', "/")
            .to_lowercase();
        for form in [
            "$LOCALAPPDATA/a",
            "${LOCALAPPDATA}/a",
            "%LOCALAPPDATA%\\a",
            "$env:LOCALAPPDATA\\a",
        ] {
            assert_eq!(g.resolve(form, None), Some(format!("{local}/a")), "{form}");
        }
        assert!(glob_match("llm-*", "llm-coordinator"));
        assert!(glob_match("[a-c]?", "b1"));
        assert!(!glob_match("a*b", "ac"));
    }
}
