// Hook conventions adapted from https://github.com/Twigpine/openclaude/blob/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src/types/hooks.ts
use crate::job::OwnedChild;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

const OUTPUT: usize = 128 * 1024;
pub(crate) const INPUT: usize = 64 * 1024;
const TICK: Duration = Duration::from_millis(20);
const RPC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TOOLS: usize = 128;

type Result<T> = std::result::Result<T, String>;

fn checkpoint(cancel: &AtomicBool, until: Instant) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("process cancelled".into())
    } else if Instant::now() >= until {
        Err("process deadline exceeded".into())
    } else {
        Ok(())
    }
}

fn io_error(e: std::io::Error) -> String {
    e.to_string()
}

#[derive(Clone, Default)]
struct Workspace {
    canonical: PathBuf,
    opened: PathBuf,
}

fn root_path(opened: &Path) -> Result<Workspace> {
    let root = opened.canonicalize().map_err(io_error)?;
    if !root.is_dir() {
        return Err("workspace is not a directory".into());
    }
    Ok(Workspace {
        canonical: root,
        opened: opened.to_owned(),
    })
}

fn inside(path: &Path, root: &Path) -> bool {
    path.components()
        .zip(root.components())
        .all(|(a, b)| a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase())
        && path.components().count() >= root.components().count()
}

pub(crate) fn search_path(root: &Path) -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .filter(|p| p.is_absolute())
        .filter_map(|p| p.canonicalize().ok())
        .filter(|p| p.is_dir() && !inside(p, root))
        .collect()
}

fn exe_at(path: &Path) -> Option<PathBuf> {
    let path = path.canonicalize().ok()?;
    (path.is_file() && path.extension()?.eq_ignore_ascii_case("exe")).then_some(path)
}

pub(crate) fn direct_command(root: &Path, exe: &Path) -> Result<Command> {
    command(&root_path(root)?, exe)
}

pub(crate) fn resolve(root: &Path, name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        return exe_at(path).ok_or_else(|| "configured executable is not an existing .exe".into());
    }
    if name.is_empty() || name.contains(['/', '\\', ':']) || name == "." || name == ".." {
        return Err("expected an absolute executable or a bare PATH executable name".into());
    }
    let file = if path.extension().is_none() {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    search_path(root)
        .iter()
        .find_map(|dir| exe_at(&dir.join(&file)).filter(|exe| !inside(exe, root)))
        .ok_or_else(|| format!("executable not found on absolute PATH: {name}"))
}

pub(crate) fn system_exe(relative: &str) -> Option<PathBuf> {
    let windows = PathBuf::from(std::env::var_os("SystemRoot")?);
    windows
        .is_absolute()
        .then(|| windows.join(relative))
        .and_then(|p| exe_at(&p))
}

// Canonical paths stay verbatim for containment. Only shorten a drive path
// when Win32 will resolve its ordinary spelling to the very same object.
fn drive_path(canonical: &Path) -> Option<&Path> {
    let text = canonical.to_str()?.strip_prefix(r"\\?\")?;
    verified_drive(Path::new(text), canonical)
}

fn verified_drive<'a>(plain: &'a Path, canonical: &Path) -> Option<&'a Path> {
    if !matches!(plain.components().next()?, std::path::Component::Prefix(p) if matches!(p.kind(), std::path::Prefix::Disk(_)))
        || !plain.is_absolute()
        || plain.to_str()?.encode_utf16().count() >= 259
    {
        return None;
    }
    (plain.canonicalize().ok()? == canonical).then_some(plain)
}

fn working_directory<'a>(root: &'a Workspace, exe: &Path) -> Result<&'a Path> {
    // Mapped drives may canonicalize to UNC. Recheck the mapping at launch.
    if let Some(plain) = drive_path(&root.canonical).or_else(|| verified_drive(&root.opened, &root.canonical)) {
        return Ok(plain);
    }
    if exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("cmd.exe")) {
        return Err(
            "cmd.exe requires a short local drive path for the workspace; refusing Windows directory fallback".into(),
        );
    }
    Ok(&root.canonical)
}

fn command(root: &Workspace, exe: &Path) -> Result<Command> {
    let mut cmd = Command::new(exe);
    cmd.current_dir(working_directory(root, exe)?).env_clear();
    for key in [
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOMEDRIVE",
        "HOMEPATH",
        "LOCALAPPDATA",
        "APPDATA",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "OS",
        "PATHEXT",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    if let Ok(path) = std::env::join_paths(search_path(&root.canonical).iter().map(|p| drive_path(p).unwrap_or(p))) {
        cmd.env("PATH", path);
    }
    Ok(cmd)
}

fn capture(reader: impl Read + Send + 'static, limit: usize) -> Receiver<Result<Vec<u8>>> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = reader
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(io_error)
            .and_then(|_| {
                if bytes.len() > limit {
                    Err("process output exceeded limit".into())
                } else {
                    Ok(bytes)
                }
            });
        let _ = tx.send(result);
    });
    rx
}

fn write_pipe(mut writer: impl Write + Send + 'static) -> (SyncSender<Vec<u8>>, Receiver<String>) {
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(1);
    let (error_tx, error_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        for bytes in rx {
            if let Err(e) = writer.write_all(&bytes).and_then(|_| writer.flush()) {
                let _ = error_tx.send(io_error(e));
                break;
            }
        }
    });
    (tx, error_rx)
}

fn shell_command(root: &Workspace, name: &str, script: &str) -> Result<Command> {
    if script.is_empty() || script.len() > INPUT || script.contains('\0') {
        return Err("invalid shell command length or content".into());
    }
    let mut cmd = match name {
        "Bash" => {
            let git_bash = resolve(&root.canonical, "git").ok().and_then(|git| {
                exe_at(&git.parent()?.parent()?.join("bin/bash.exe")).filter(|p| !inside(p, &root.canonical))
            });
            let exe = git_bash.map(Ok).unwrap_or_else(|| resolve(&root.canonical, "bash"))?;
            if system_exe("System32/bash.exe").as_ref() == Some(&exe) {
                return Err("Windows WSL Bash shim is not supported; install native Git Bash".into());
            }
            let mut cmd = command(root, drive_path(&exe).unwrap_or(&exe))?;
            cmd.args(["--noprofile", "--norc", "-c", script]);
            cmd
        }
        "PowerShell" => {
            let exe = resolve(&root.canonical, "pwsh").or_else(|_| {
                system_exe("System32/WindowsPowerShell/v1.0/powershell.exe")
                    .ok_or_else(|| "PowerShell executable not found".to_owned())
            })?;
            let mut cmd = command(root, drive_path(&exe).unwrap_or(&exe))?;
            cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script]);
            cmd
        }
        _ => return Err("unknown shell tool".into()),
    };
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    Ok(cmd)
}

fn collect(slot: &mut Option<Vec<u8>>, rx: &Receiver<Result<Vec<u8>>>) -> Result<()> {
    if slot.is_none() {
        match rx.try_recv() {
            Ok(result) => *slot = Some(result?),
            Err(mpsc::TryRecvError::Disconnected) => return Err("output reader disappeared".into()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
    Ok(())
}

pub(crate) use search::{lsp_paths, lsp_visible};

pub(crate) fn repo_paths(root: &Path, cancel: &AtomicBool) -> Result<Vec<String>> {
    let root = root_path(root)?;
    for dir in root.canonical.ancestors() {
        if !dir.join(".git").try_exists().map_err(io_error)? {
            continue;
        }
        // Never replace a failed Git enumeration with a traversal of ignored files.
        let git = resolve(&root.canonical, "git")?;
        let mut cmd = command(&root, drive_path(&git).unwrap_or(&git))?;
        cmd.args([
            "-c",
            "core.fsmonitor=false",
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let (paths, _) = run_bounded(cmd, None, Instant::now() + RPC_TIMEOUT, cancel, 10 * 1024 * 1024)
            .map_err(|_| "Git source enumeration failed, cancelled or exceeded 10 MiB")?;
        if paths.contains('\u{fffd}') || paths.bytes().filter(|b| *b == 0).count() > 100_000 {
            return Err("Invalid or oversized Git file list".into());
        }
        return Ok(paths.split_terminator('\0').map(str::to_owned).collect());
    }
    crate::files::repo_walk(&root.canonical, cancel)
}

fn one_shot(cmd: Command, input: Option<Vec<u8>>, until: Instant, cancel: &AtomicBool) -> Result<(String, String)> {
    run_bounded(cmd, input, until, cancel, OUTPUT)
}
pub(crate) fn preview(data: Vec<u8>, ext: &str, pages: &str, cancel: &AtomicBool) -> Result<Value> {
    let exe = std::env::current_exe().map_err(io_error)?;
    let mut cmd = Command::new(&exe);
    cmd.current_dir(exe.parent().ok_or("Missing preview location")?)
        .env_clear();
    for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.args(["--preview-worker", ext, pages])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (out, _) = run_limited(
        cmd,
        Some(data),
        Instant::now() + RPC_TIMEOUT,
        cancel,
        3 << 20,
        768 << 20,
    )?;
    let reply: Value = serde_json::from_str(&out).map_err(|_| "Invalid preview reply")?;
    if let Some(message) = reply.as_str() {
        return Err(message.to_owned());
    }
    Ok(reply)
}

fn run_bounded(
    cmd: Command,
    input: Option<Vec<u8>>,
    until: Instant,
    cancel: &AtomicBool,
    limit: usize,
) -> Result<(String, String)> {
    run_limited(cmd, input, until, cancel, limit, 0)
}
fn run_limited(
    mut cmd: Command,
    input: Option<Vec<u8>>,
    until: Instant,
    cancel: &AtomicBool,
    limit: usize,
    memory: usize,
) -> Result<(String, String)> {
    checkpoint(cancel, until)?;
    cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let child = OwnedChild::spawn_limited(&mut cmd, memory).map_err(io_error)?;
    supervise(child, input, until, cancel, limit)
}

fn supervise(
    child: OwnedChild,
    input: Option<Vec<u8>>,
    until: Instant,
    cancel: &AtomicBool,
    limit: usize,
) -> Result<(String, String)> {
    let (status, out, err) = capture_child(child, input, until, cancel, limit)?;
    let a = String::from_utf8_lossy(&out).into_owned();
    let b = String::from_utf8_lossy(&err).into_owned();
    if status.success() {
        Ok((a, b))
    } else {
        Err(format!("process exited with {status}\n{a}\n{b}"))
    }
}

pub(crate) fn plugin_output(mut cmd: Command, cancel: &AtomicBool, limit: usize) -> Result<Vec<u8>> {
    let until = Instant::now() + Duration::from_secs(60);
    checkpoint(cancel, until)?;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = OwnedChild::spawn_limited(&mut cmd, 512 * 1024 * 1024).map_err(io_error)?;
    let (status, out, _) = capture_child(child, None, until, cancel, limit)?;
    status
        .success()
        .then_some(out)
        .ok_or_else(|| format!("Plugin acquisition failed: {status}"))
}

fn capture_child(
    mut child: OwnedChild,
    input: Option<Vec<u8>>,
    until: Instant,
    cancel: &AtomicBool,
    limit: usize,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    let write_error = input.map(|bytes| {
        let (tx, rx) = write_pipe(child.0.stdin.take().expect("piped stdin"));
        let _ = tx.try_send(bytes);
        rx
    });
    let out = capture(child.0.stdout.take().expect("piped stdout"), limit);
    let err = capture(child.0.stderr.take().expect("piped stderr"), OUTPUT);
    let (mut stdout, mut stderr) = (None, None);
    loop {
        checkpoint(cancel, until)?;
        if let Some(error) = write_error.as_ref().and_then(|rx| rx.try_recv().ok()) {
            return Err(format!("stdin write failed: {error}"));
        }
        collect(&mut stdout, &out)?;
        collect(&mut stderr, &err)?;
        if let Some(status) = child.0.try_wait().map_err(io_error)? {
            // A surviving grandchild may hold either output pipe open.
            child.settle().map_err(io_error)?;
            if let (Some(out), Some(err)) = (&mut stdout, &mut stderr) {
                return Ok((status, std::mem::take(out), std::mem::take(err)));
            }
        }
        thread::sleep(TICK);
    }
}

pub(crate) mod background;
pub(crate) mod execute;
mod redact;

fn read_frames(stdout: impl Read + Send + 'static) -> Receiver<Result<Value>> {
    let (tx, rx) = mpsc::sync_channel(4);
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut bytes = Vec::new();
            let frame = match reader.by_ref().take((OUTPUT + 1) as u64).read_until(b'\n', &mut bytes) {
                Ok(0) => break,
                Ok(n) if n > OUTPUT || bytes.last() != Some(&b'\n') => {
                    Err("oversized or unterminated MCP frame".into())
                }
                Ok(_) => serde_json::from_slice(&bytes).map_err(|e| format!("invalid MCP JSON: {e}")),
                Err(e) => Err(io_error(e)),
            };
            let invalid = frame.is_err();
            if tx.send(frame).is_err() || invalid {
                break;
            }
        }
    });
    rx
}

mod discovery;
mod resources;
mod search;

struct Server {
    name: String,
    watch_tools: bool,
    dirty: bool,
    resources: bool,
    tools: bool,
    _child: OwnedChild,
    writer: SyncSender<Vec<u8>>,
    write_errors: Receiver<String>,
    frames: Receiver<Result<Value>>,
    id: u64,
}

impl Server {
    fn send(&self, frame: &Value, until: Instant, cancel: &AtomicBool) -> Result<()> {
        let mut bytes = message_bytes(frame)?;
        bytes.push(b'\n');
        loop {
            checkpoint(cancel, until)?;
            match self.writer.try_send(bytes) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(returned)) => bytes = returned,
                Err(TrySendError::Disconnected(_)) => return Err("MCP stdin closed".into()),
            }
            thread::sleep(TICK);
        }
    }

    fn request(&mut self, method: &str, params: Value, until: Instant, cancel: &AtomicBool) -> Result<Value> {
        self.id = self.id.checked_add(1).ok_or("MCP request ID overflow")?;
        let id = self.id;
        self.send(
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            until,
            cancel,
        )?;
        loop {
            checkpoint(cancel, until)?;
            if let Ok(error) = self.write_errors.try_recv() {
                return Err(format!("MCP stdin write failed: {error}"));
            }
            let frame = match self.frames.recv_timeout(TICK) {
                Ok(frame) => frame?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err("MCP stdout closed".into()),
            };
            if frame["jsonrpc"] != "2.0" {
                return Err("invalid MCP JSON-RPC version".into());
            }
            if frame.get("method").is_some() {
                self.notification(&frame, until, cancel)?;
                continue;
            }
            if frame["id"].as_u64() != Some(id) {
                return Err("unexpected MCP response ID".into());
            }
            if let Some(error) = frame.get("error") {
                return Err(format!("MCP error: {error}"));
            }
            return frame.get("result").cloned().ok_or_else(|| "missing MCP result".into());
        }
    }

    fn open(root: &Workspace, name: &str, config: &Value, until: Instant, cancel: &AtomicBool) -> Result<Self> {
        let config = config.as_object().ok_or("expected MCP server configuration object")?;
        if config
            .keys()
            .any(|key| !matches!(key.as_str(), "type" | "command" | "args"))
            || config.get("type").is_some_and(|v| v != "stdio")
        {
            return Err("MCP supports only stdio command/args configuration (no env overrides)".into());
        }
        let exe = resolve(
            &root.canonical,
            config
                .get("command")
                .and_then(Value::as_str)
                .ok_or("MCP command required")?,
        )?;
        let mut cmd = command(root, drive_path(&exe).unwrap_or(&exe))?;
        if let Some(args) = config.get("args") {
            for arg in args.as_array().ok_or("expected MCP args array")? {
                cmd.arg(arg.as_str().ok_or("expected MCP argument string")?);
            }
        }
        checkpoint(cancel, until)?;
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = OwnedChild::spawn(&mut cmd).map_err(io_error)?;
        let (writer, write_errors) = write_pipe(child.0.stdin.take().expect("piped stdin"));
        let frames = read_frames(child.0.stdout.take().expect("piped stdout"));
        let mut server = Self {
            name: name.into(),
            dirty: false,
            watch_tools: false,
            resources: false,
            tools: false,
            _child: child,
            writer,
            write_errors,
            frames,
            id: 0,
        };
        let result = server.request("initialize", json!({"protocolVersion":"2025-03-26","clientInfo":{"name":"reframe-agent","version":env!("CARGO_PKG_VERSION")},"capabilities":{}}), until, cancel)?;
        match result["protocolVersion"].as_str() {
            Some("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25") => {}
            _ => return Err("unsupported MCP protocol version".into()),
        }
        server.resources = result["capabilities"]["resources"].is_object();
        server.tools = result["capabilities"]["tools"].is_object();
        server.watch_tools = result["capabilities"]["tools"]["listChanged"] == true;
        server.send(
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            until,
            cancel,
        )?;
        Ok(server)
    }
}

fn message_bytes(value: &Value) -> Result<Vec<u8>> {
    bounded_message(value, INPUT)
}
fn bounded_message(value: &Value, limit: usize) -> Result<Vec<u8>> {
    struct Limited(Vec<u8>, usize);
    impl Write for Limited {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.1 - self.0.len() {
                return Err(std::io::Error::other("process input exceeded limit"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Limited(Vec::new(), limit);
    serde_json::to_writer(&mut output, value).map_err(|e| e.to_string())?;
    Ok(output.0)
}

struct Tool {
    always: bool,
    server: usize,
    remote: String,
    schema: Value,
}

#[derive(Clone)]
struct Hook {
    event: String,
    matcher: Option<regex::Regex>,
    command: String,
    timeout: Duration,
}

#[derive(Default)]
pub struct Extensions {
    web_search: Option<Value>,
    pub(crate) lsp: Option<Value>,
    pub(crate) interactions: Vec<Value>,
    pending: Option<discovery::Pending>,
    selected: std::collections::HashSet<String>,
    updated: bool,
    root: Workspace,
    servers: Vec<Option<Server>>,
    resource_servers: std::collections::BTreeMap<String, usize>,
    tools: Vec<Tool>,
    hooks: Vec<Hook>,
}

fn hook_list(config: &Value) -> Result<Vec<Hook>> {
    let mut out = Vec::new();
    let Some(events) = config.get("hooks") else {
        return Ok(out);
    };
    for (event, groups) in events.as_object().ok_or("expected hooks object")? {
        if !matches!(
            event.as_str(),
            "PreToolUse"
                | "PostToolUse"
                | "PostToolUseFailure"
                | "PermissionRequest"
                | "PermissionDenied"
                | "SessionStart"
                | "SessionEnd"
                | "UserPromptSubmit"
                | "TaskCreated"
                | "TaskCompleted"
                | "SubagentStart"
                | "SubagentStop"
                | "PreCompact"
                | "PostCompact"
                | "Stop"
        ) {
            return Err(format!(
                "Unsupported hook event: {event}; not starting with incomplete hooks"
            ));
        }
        for group in groups.as_array().ok_or("expected hook groups array")? {
            if group
                .as_object()
                .is_none_or(|fields| fields.keys().any(|key| !matches!(key.as_str(), "matcher" | "hooks")))
            {
                return Err("Unsupported command hook group condition".into());
            }
            let matcher = match group.get("matcher") {
                None => "",
                Some(m) => m.as_str().ok_or("expected matcher string")?,
            };
            // OpenClaude utils/hooks.ts matchesPattern: plain alternatives are
            // exact, other patterns search. Reject unsupported JS regexes rather
            // than silently dropping a configured enforcement hook.
            let matcher = if matches!(matcher, "" | "*" | ".*") {
                None
            } else {
                let pattern = if matcher
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'|'))
                {
                    format!(r"\A(?:{matcher})\z")
                } else {
                    matcher.to_owned()
                };
                Some(
                    regex::RegexBuilder::new(&pattern)
                        .size_limit(256 * 1024)
                        .dfa_size_limit(256 * 1024)
                        .build()
                        .map_err(|_| "Invalid or unsupported hook matcher")?,
                )
            };
            for hook in group
                .get("hooks")
                .and_then(Value::as_array)
                .ok_or("expected nested hooks array")?
            {
                let fields = hook.as_object().ok_or("expected command hook object")?;
                if hook["type"] != "command"
                    || fields
                        .keys()
                        .any(|k| !matches!(k.as_str(), "type" | "command" | "timeout"))
                {
                    return Err("only synchronous command hooks with optional timeout are supported".into());
                }
                let command = hook["command"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= INPUT && !s.contains('\0'))
                    .ok_or("expected valid hook command string")?;
                let seconds = match hook.get("timeout") {
                    None => 30,
                    Some(v) => v
                        .as_u64()
                        .filter(|n| (1..=60).contains(n))
                        .ok_or("hook timeout must be 1..=60 seconds")?,
                };
                if out.len() >= 32 {
                    return Err("too many command hooks".into());
                }
                out.push(Hook {
                    event: event.clone(),
                    matcher: matcher.to_owned(),
                    command: command.to_owned(),
                    timeout: Duration::from_secs(seconds),
                });
            }
        }
    }
    Ok(out)
}

#[derive(Default)]
pub struct HookOutput {
    pub context: String,
    pub ask: bool,
    pub denied: bool,
    pub interrupt: bool,
}

fn hook_decision(event: &str, stdout: &str, output: &mut HookOutput) -> Result<()> {
    let stdout = stdout.trim();
    if stdout.is_empty() {
        return Ok(());
    }
    let response: Value = serde_json::from_str(stdout).map_err(|_| "non-empty hook stdout must be a JSON object")?;
    let fields = response.as_object().ok_or("expected hook response object")?;
    for (key, value) in fields {
        let allowed = match key.as_str() {
            "continue" => value == true,
            "decision" => value == "approve",
            "reason" | "stopReason" | "systemMessage" => value.is_string(),
            "suppressOutput" => value.is_boolean(),
            "hookSpecificOutput" => value.as_object().is_some_and(|fields| {
                fields.iter().all(|(key, value)| match key.as_str() {
                    "hookEventName" => value == event,
                    "permissionDecisionReason" if event == "PreToolUse" => value.is_string(),
                    "permissionDecision" if event == "PreToolUse" => {
                        matches!(value.as_str(), Some("allow" | "passthrough" | "ask" | "deny"))
                    }
                    "decision" if event == "PermissionRequest" => {
                        fields.get("hookEventName").is_some_and(|v| v == event)
                            && value.as_object().is_some_and(|d| match value["behavior"].as_str() {
                                Some("allow") => d.len() == 1,
                                Some("deny") => d.iter().all(|(k, v)| match k.as_str() {
                                    "behavior" => true,
                                    "message" => v.is_string(),
                                    "interrupt" => v.is_boolean(),
                                    _ => false,
                                }),
                                _ => false,
                            })
                    }
                    "additionalContext" if matches!(event, "SessionStart" | "UserPromptSubmit" | "SubagentStart") => {
                        value.is_string()
                    }
                    _ => false,
                })
            }),
            _ => false,
        };
        if !allowed {
            return Err(format!("hook blocked execution or returned unsupported field: {key}"));
        }
    }
    // A later hook can add a restriction, never erase an earlier one.
    let specific = &response["hookSpecificOutput"];
    output.ask |= specific["permissionDecision"] == "ask";
    output.denied |= specific["permissionDecision"] == "deny" || specific["decision"]["behavior"] == "deny";
    output.interrupt |= specific["decision"]["interrupt"] == true;
    let context = &mut output.context;
    if let Some(extra) = specific["additionalContext"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if context.len() + extra.len() + 1 > 65536 {
            return Err("Hook context exceeds 64 KiB".into());
        }
        if !context.is_empty() {
            context.push('\n');
        }
        context.push_str(extra);
    }
    Ok(())
}

fn tool_component(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

impl Extensions {
    pub fn open(root: &Path, config: &Value, cancel: &AtomicBool) -> Result<Self> {
        if !config.is_object() && !config.is_null() {
            return Err("expected extension configuration object".into());
        }
        let mut ext = Self {
            root: root_path(root)?,
            hooks: hook_list(config)?,
            ..Self::default()
        };
        let Some(servers) = config.get("mcpServers") else {
            return Ok(ext);
        };
        let servers = servers.as_object().ok_or("expected mcpServers object")?;
        if servers.len() > 8 {
            return Err("too many MCP servers".into());
        }
        let until = Instant::now() + RPC_TIMEOUT;
        for (name, config) in servers {
            if !tool_component(name) || name.len() > 64 || name.contains("__") {
                return Err("invalid MCP server name".into());
            }
            let mut server =
                Server::open(&ext.root, name, config, until, cancel).map_err(|e| format!("MCP {name}: {e}"))?;
            let index = ext.servers.len();
            if server.resources {
                ext.resource_servers.insert(name.clone(), index);
            }
            ext.tools
                .extend(server.discover(index, MAX_TOOLS - ext.tools.len(), until, cancel)?);
            ext.servers.push(Some(server));
        }
        Ok(ext)
    }

    pub fn schemas(&self) -> Vec<Value> {
        let mut schemas: Vec<_> = self.tools.iter().map(|tool| tool.schema.clone()).collect();
        if !self.resource_servers.is_empty() {
            schemas.extend(resources::schemas());
        }
        schemas
    }

    pub fn run(&mut self, name: &str, input: &Value, cancel: &AtomicBool) -> Result<String> {
        if !input.is_object() {
            return Err("MCP tool arguments must be an object".into());
        }
        let tool = self
            .tools
            .iter()
            .find(|t| t.schema["name"] == name)
            .ok_or("unknown MCP tool")?;
        let server = &mut self.servers[tool.server];
        let until = Instant::now() + RPC_TIMEOUT;
        let live = server.as_mut().ok_or("MCP server is disconnected")?;
        if let Err(error) = live.drain(until, cancel) {
            *server = None;
            return Err(error);
        }
        if live.dirty {
            return Err("MCP tool list changed; call not dispatched, review the refreshed tools".into());
        }
        let params = json!({"name":tool.remote,"arguments":input});
        let result = live.request("tools/call", params, until, cancel);
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                *server = None;
                return Err(error);
            }
        };
        if !result.is_object() {
            return Err("invalid MCP tool result".into());
        }
        if result["isError"] == true {
            return Err(format!("MCP tool failed: {result}"));
        }
        // Preserve structured content and non-text content instead of pretending
        // all MCP responses are a single text block.
        let serialized = result.to_string();
        if serialized.len() > OUTPUT {
            return Err("MCP result exceeded output limit".into());
        }
        Ok(serialized)
    }

    pub fn end_hooks(&self) -> Option<Self> {
        let hooks: Vec<_> = self.hooks.iter().filter(|h| h.event == "SessionEnd").cloned().collect();
        (!hooks.is_empty()).then(|| Self {
            root: self.root.clone(),
            hooks,
            ..Self::default()
        })
    }

    pub fn hook(&mut self, event: &str, payload: &Value, cancel: &AtomicBool) -> Result<HookOutput> {
        let mut output = HookOutput::default();
        let discriminator = [
            "tool_name",
            "source",
            "trigger",
            "notification_type",
            "agent_type",
            "reason",
        ]
        .iter()
        .find_map(|key| payload.get(key).and_then(Value::as_str));
        let mut hooks = Vec::new();
        for hook in self.hooks.iter().filter(|h| h.event == event) {
            // A wildcard or Bash enforcement hook must see a real background
            // Bash payload, not a new spelling that a watchdog may ignore.
            let bash = payload["tool_name"] == "Monitor" && hook.matcher.as_ref().is_none_or(|m| m.is_match("Bash"));
            if let Some(pattern) = &hook.matcher {
                let name = discriminator.ok_or("missing event discriminator for scoped hook")?;
                let matched = if payload.get("tool_name").is_some() {
                    crate::permissions::matches_tool(pattern, name)
                } else {
                    pattern.is_match(name)
                };
                if !matched && !bash {
                    continue;
                }
            }
            hooks.push((hook, bash));
        }
        if hooks.is_empty() {
            return Ok(output);
        }
        let mut input = payload.as_object().cloned().ok_or("expected hook payload object")?;
        input.insert("hook_event_name".into(), json!(event));
        // Interview hooks include the trusted input and derived text/annotations, never image bytes.
        let interview = matches!(payload["tool_name"].as_str(), Some("AskUserQuestion" | "ExitPlanMode"))
            || payload["tool_input"]["file_path"] == "session://plan.md";
        let mut bytes = bounded_message(
            &Value::Object(input.clone()),
            if interview { 512 * 1024 } else { INPUT },
        )?;
        bytes.push(b'\n');
        let mut bash_bytes = Vec::new();
        if hooks.iter().any(|(_, bash)| *bash) {
            input.insert("tool_name".into(), json!("Bash"));
            bash_bytes = message_bytes(&Value::Object(input))?;
            bash_bytes.push(b'\n');
        }
        let overall = Instant::now() + Duration::from_secs(60);
        for (hook, bash) in hooks {
            let bytes = if bash { &bash_bytes } else { &bytes };
            let until = overall.min(Instant::now() + hook.timeout);
            let cmd = shell_command(&self.root, "Bash", &hook.command)?;
            let (stdout, _) =
                one_shot(cmd, Some(bytes.clone()), until, cancel).map_err(|e| format!("{event} hook failed: {e}"))?;
            hook_decision(event, &stdout, &mut output)?;
            if output.interrupt {
                break;
            }
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_policy_fails_closed() {
        for output in [
            "",
            "{}",
            r#"{"continue":true}"#,
            r#"{"hookSpecificOutput":{"permissionDecision":"allow"}}"#,
        ] {
            assert!(
                hook_decision("PreToolUse", output, &mut HookOutput::default()).is_ok(),
                "{output}"
            );
        }
        for output in [
            "not JSON",
            "null",
            r#"{"continue":false}"#,
            r#"{"decision":"block"}"#,
            r#"{"async":true}"#,
            r#"{"hookSpecificOutput":{"permissionDecision":"unknown"}}"#,
            r#"{"hookSpecificOutput":{"permissionDecision":"allow","updatedInput":{}}}"#,
        ] {
            assert!(
                hook_decision("PreToolUse", output, &mut HookOutput::default()).is_err(),
                "{output}"
            );
        }
    }

    #[test]
    fn hook_config_rejects_unsupported_matchers_and_actions() {
        for (matcher, action) in [
            ("Bash|PowerShell", "command"),
            (".*", "command"),
            ("B.*", "command"),
            ("[", "command"),
            ("Bash", "http"),
        ] {
            let config =
                json!({"hooks":{"PreToolUse":[{"matcher":matcher,"hooks":[{"type":action,"command":"true"}]}]}});
            assert_eq!(hook_list(&config).is_ok(), (matcher != "[") && action == "command");
        }
    }

    #[test]
    fn frame_bound_and_line_end() {
        let valid = read_frames(&b"{\"id\":1}\r\n"[..]);
        assert_eq!(valid.recv().unwrap().unwrap()["id"], 1);
        assert!(read_frames(&b"{}"[..]).recv().unwrap().is_err());
        assert!(read_frames(std::io::Cursor::new(vec![b' '; OUTPUT + 1]))
            .recv()
            .unwrap()
            .is_err());
        assert!(message_bytes(&json!("X".repeat(INPUT - 2))).is_ok());
        assert!(message_bytes(&json!("X".repeat(INPUT))).is_err());
    }
}
