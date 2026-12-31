//! Portable recovery console. Inspiration: https://github.com/Twigpine/openclaude @ 2fb88b8.
use reframe_agent::{Provider, Session, Ui};
use serde_json::Value;
use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    sync::Arc,
};

const HELP: &str = "reframe-agent --provider chatgpt|anthropic|gemini --model ID [--effort LEVEL]
  [--session-dir DIR] [--resume UUID.jsonl | --import-claude STOPPED.jsonl [--leaf MESSAGE_UUID] | --fork UUID.jsonl --before|--after MESSAGE_UUID] [--config TRUSTED.json] [-p PROMPT]
  [--output-format text|stream-json] [--plugin-dir TRUSTED_DIR]... [--bare] (disable language plugins)
  [--image WORKSPACE_FILE]... (first non-command prompt; PNG/JPEG/WebP, GIF except on Gemini; 20 images and 2 MiB total)
Start from the workspace. Default storage: %USERPROFILE%/.reframe-agent/sessions.
ChatGPT: reframe-agent --login-openai (browser), or CODEX_API_KEY and CODEX_ACCOUNT_ID. Anthropic: ANTHROPIC_API_KEY.
-V, --version: Rust package and Claude compatibility revisions.
Gemini: GEMINI_API_KEY (not Antigravity). --config enables the named file's commands.
--models: pinned Codex catalog (JSON), not live entitlements.
Interactive: /mcp [prepare [reconnect]|discard|status|list [SERVER]|templates [SERVER]|read SERVER URI|help], /lsp [help], /diagnostics (also -p), /reload-plugins, /status, /models, /model [ID], /effort [LEVEL|default], /context, /usage, /skills, /commands, /search [help], /jobs [ID|stop ID], /tasks, /todos, /plan [DESCRIPTION|open|export|leave|audit-mode|audit-inputs|audit-direct], /clear, /cd [PATH], /worktree [status|enter [NAME]|keep|remove [--discard]], /ide open, /sessions [--current|--siblings|--all] [--provider NAME] [--query TEXT] [--limit N] [--offset N], /replay ID [--current|--siblings|--all], /report ID [--current|--siblings|--all] [-f|--format json|markdown], /resume ID [--current|--siblings|--all], /branch [MESSAGE_UUID], /repomap [--tokens N] [--focus PATH] [--focus-symbols NAME] [--stats|--invalidate], /export [-f text|markdown|json] FILE, /compact, /goal TEXT, /goal clear, /SKILL [args], /quit, /exit. -p and redirected input never approve tools or expand @ mentions.
Stage commands: /stage [status] reads only the local cache, without GitHub requests or queued delivery. /stage update <JSON> requires foreground approval and a verified original writer; omit repository (it comes from the active checkout). To recover writer access, start in the original workspace and explicitly --resume the registered <profile>/agent-sessions/UUID.jsonl in an interactive console. In-console /resume, fork, import and redirected input do not acquire writer authority.
MCP resources: /mcp prepare then @ to complete listed resources for your next message; /mcp read SERVER URI for exact or binary reads; /mcp list [SERVER] or /mcp templates [SERVER] offers to retry a failed live server before it ends and releases the servers (/mcp prepare reconnect for a full reconnect); Read with the saved mcp-result:<id> token (also after --resume).";
mod composer;
mod console_stage;
mod console_worktree;
mod interview;
mod streamlined;
struct Console {
    outcome: String,
    stream: bool,
    counts: Option<streamlined::Counts>,
    interactive: bool,
    notices: reframe_agent::JobNotice,
    cwd: PathBuf,
    boundary: PathBuf,
    last_worktree_hint: Option<String>,
    /// Esc cancels an independent review only between its send and `review_finished` or the next plan view.
    reviewing: bool,
    review_cancelled: std::cell::Cell<bool>,
}
impl Console {
    fn sync_session(&mut self, session: &Session) {
        let (cwd, boundary) = session.attachment_context();
        self.cwd = cwd;
        self.boundary = boundary;
        self.update_worktree_hint(&session.status());
    }

    fn update_worktree_hint(&mut self, status: &Value) {
        let hint = console_worktree::status_hint(status);
        if hint != self.last_worktree_hint {
            if let Some(ref text) = hint {
                if self.interactive {
                    eprintln!("\n{text}");
                }
            }
            self.last_worktree_hint = hint;
        }
    }
}
fn hidden_line(prompt: &str) -> Result<Value, String> {
    use windows_sys::Win32::System::Console::*;
    struct Restore(windows_sys::Win32::Foundation::HANDLE, u32);
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: restore the mode saved from this borrowed console handle, including on cancellation.
            unsafe {
                SetConsoleMode(self.0, self.1);
            }
            eprintln!();
        }
    }
    // SAFETY: use only the console input handle. Read one UTF-16 code unit into an initialized buffer.
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(handle, &mut mode) == 0
            || SetConsoleMode(
                handle,
                mode & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT),
            ) == 0
        {
            return Err("Cannot disable console echo; no key accepted".into());
        }
        let _restore = Restore(handle, mode);
        eprintln!("{prompt}");
        let mut units = Vec::new();
        loop {
            let mut unit = 0u16;
            let mut n = 0;
            if ReadConsoleW(handle, (&mut unit as *mut u16).cast(), 1, &mut n, std::ptr::null()) == 0 || n != 1 {
                return Err("Key entry interrupted".into());
            }
            match unit {
                3 | 27 => return Ok(Value::Null),
                10 | 13 => {
                    return String::from_utf16(&units)
                        .map(Value::String)
                        .map_err(|_| "Invalid key text".into())
                }
                8 => {
                    if units.pop().is_some() {
                        eprint!("\x08 \x08");
                    }
                }
                32.. if units.len() < 4096 => {
                    units.push(unit);
                    eprint!("*");
                }
                _ => {}
            }
        }
    }
}
fn recommendation(view: &Value) -> Result<Value, String> {
    use std::time::{Duration, Instant};
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{Console::*, Threading::WaitForSingleObject},
    };
    eprintln!(
        "\nLSP Plugin Recommendation: {} ({})\n{}\n{}",
        view["plugin"], view["extension"], view["description"], view["prompt"]
    );
    for (i, option) in view["choices"].as_array().ok_or("Missing choices")?.iter().enumerate() {
        eprintln!("{}: {}", i + 1, option);
    }
    eprintln!("Press 1–4. Esc, Enter or 30 seconds without a choice means No.");
    let deadline = Instant::now() + Duration::from_secs(30);
    // SAFETY: single foreground consumer of the borrowed input handle. No reader survives dismissal.
    unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        while Instant::now() < deadline {
            match WaitForSingleObject(
                handle,
                deadline.saturating_duration_since(Instant::now()).as_millis() as u32,
            ) {
                WAIT_TIMEOUT => break,
                WAIT_OBJECT_0 => {}
                _ => return Err("Console unavailable".into()),
            }
            let mut record: INPUT_RECORD = std::mem::zeroed();
            let mut n = 0;
            if PeekConsoleInputW(handle, &mut record, 1, &mut n) == 0 || n != 1 {
                return Err("Input interrupted".into());
            }
            if record.EventType == KEY_EVENT as u16 {
                let key = record.Event.KeyEvent;
                if key.bKeyDown != 0 && !matches!(key.uChar.UnicodeChar, 0 | 3 | 13 | 27 | 49..=52) {
                    // Leave the first character in the console for the next prompt.
                    break;
                }
            }
            if ReadConsoleInputW(handle, &mut record, 1, &mut n) == 0 || n != 1 {
                return Err("Input interrupted".into());
            }
            if record.EventType != KEY_EVENT as u16 {
                continue;
            }
            let key = record.Event.KeyEvent;
            if key.bKeyDown == 0 {
                continue;
            }
            match key.uChar.UnicodeChar {
                3 | 13 | 27 => break,
                c @ 49..=52 => return Ok(Value::from(c - 49)),
                _ => {}
            }
        }
    }
    Ok(Value::from(1))
}
impl Ui for Console {
    fn assistant(&mut self, message: &Value, session: uuid::Uuid, id: Option<&str>) {
        if !self.stream {
            return;
        }
        self.outcome = message["content"].as_str().map(str::to_owned).unwrap_or_else(|| {
            message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        });
        let mut row = if let Some(counts) = &mut self.counts {
            let Some(row) = counts.transform(message) else {
                return;
            };
            row
        } else {
            serde_json::json!({"type":"assistant","message":message})
        };
        row["uuid"] = Value::from(id);
        row["session_id"] = Value::from(session.to_string());
        println!("{row}");
    }
    fn local(&mut self, text: &str) -> Result<(), String> {
        if !self.stream {
            return self.delta(text);
        }
        self.outcome = text.into();
        Ok(())
    }
    fn language_notice(&self) -> Arc<dyn Fn(String) + Send + Sync> {
        Arc::new(|text| eprintln!("\n{text}"))
    }
    fn lsp_setup(&mut self, view: Value) -> Result<Value, String> {
        if !self.interactive {
            return Err("Language setup requires a terminal".into());
        }
        if view["kind"] == "recommend" {
            return recommendation(&view);
        }
        if view["kind"] != "options" {
            return Err("Unsupported language setup".into());
        }
        eprintln!(
            "Configure {}. Leave blank to keep; type /cancel to discard.",
            view["plugin"]
        );
        let mut reply = serde_json::json!({});
        for field in view["fields"].as_array().ok_or("Missing option fields")? {
            let key = field["key"].as_str().ok_or("Missing option name")?;
            eprintln!(
                "{} ({}, required: {}) — {}",
                field["title"], field["type"], field["required"], field["description"]
            );
            if let Some(range) = field["range"].as_str().filter(|s| !s.is_empty()) {
                eprintln!("{range}");
            }
            if field["multiple"] == true {
                eprintln!("Enter a JSON array of strings.");
            }
            if field["options"].as_array().is_some_and(|a| !a.is_empty()) {
                eprintln!("Choices: {}", field["options"]);
            }
            let value = if field["sensitive"] == true {
                hidden_line("Hidden value:")?
            } else {
                eprintln!("Current: {}", field["value"]);
                let mut line = String::new();
                if io::stdin().read_line(&mut line).map_err(|_| "Input interrupted")? == 0 {
                    return Ok(Value::Null);
                }
                let entry = line.trim_end_matches(['\r', '\n']);
                if entry.is_empty() {
                    field["value"].clone()
                } else {
                    Value::from(entry)
                }
            };
            if value.is_null() || value == "/cancel" {
                return Ok(Value::Null);
            }
            reply[key] = value;
        }
        Ok(reply)
    }
    fn search_setup(&mut self, view: Value) -> Result<Value, String> {
        if !self.interactive {
            return Err("Search setup requires a terminal".into());
        }
        eprintln!("\n{}", view["title"].as_str().unwrap_or_default());
        if view["secret"] == true {
            return hidden_line(view["prompt"].as_str().unwrap_or_default());
        }
        if let Some(prompt) = view["prompt"].as_str() {
            eprintln!("{prompt}");
        }
        if let Some(options) = view["choices"].as_array() {
            for (i, label) in options.iter().enumerate() {
                eprintln!("{}. {}", i + 1, label.as_str().unwrap_or_default());
            }
            eprintln!("Enter a choice number, or leave blank to cancel.");
        }
        let mut line = String::new();
        io::stdin()
            .read_line(&mut line)
            .map_err(|_| "Search setup interrupted")?;
        let value = line.trim();
        if value.is_empty() || value.contains('\x1b') {
            return Ok(Value::Null);
        }
        if view["choices"].is_array() {
            return value
                .parse::<usize>()
                .ok()
                .and_then(|v| v.checked_sub(1))
                .map(Value::from)
                .ok_or_else(|| "Invalid choice".into());
        }
        Ok(Value::String(value.into()))
    }
    fn status(&mut self, data: Value) -> Result<(), String> {
        if let Some(line) = composer::format_status(&data) {
            eprintln!("{line}");
            return Ok(());
        }
        if data["kind"] == "status" {
            self.update_worktree_hint(&data);
        }
        if matches!(
            data["kind"].as_str(),
            Some("plan_notice" | "search" | "lsp_notice" | "lsp_diagnostics" | "lsp_result")
        ) {
            eprintln!("{}", data["text"].as_str().unwrap_or_default());
        }
        if data["kind"] == "task_wait" {
            eprintln!("Waiting for background job {}", data["task_id"]);
        }
        Ok(())
    }
    fn job_notice(&self) -> reframe_agent::JobNotice {
        self.notices.clone()
    }
    fn interactive(&self) -> bool {
        self.interactive
    }
    fn delta(&mut self, text: &str) -> Result<(), String> {
        if self.stream {
            return Ok(());
        }
        let safe: String = text
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        let mut out = io::stdout().lock();
        write!(out, "{safe}")
            .and_then(|_| out.flush())
            .map_err(|e| e.to_string())
    }
    fn interview(&mut self, view: Value) -> Result<Value, String> {
        if !self.interactive {
            return Err("Questions require a terminal".into());
        }
        interview::questions_in(&view, &self.cwd, &self.boundary)
    }
    fn review_seat(&self) -> Result<Option<Box<dyn reframe_agent::ReviewSeat>>, String> {
        if !self.interactive {
            return Err("An interactive terminal is required".into());
        }
        Ok(None)
    }
    fn plan_review(&mut self, view: Value) -> Result<Value, String> {
        if !self.interactive {
            return Err("Plan review requires a terminal".into());
        }
        self.review_finished();
        let reply = interview::plan_in(&view, &self.cwd, &self.boundary)?;
        self.reviewing = view["action"] == "audit-preview" && reply["outcome"] == "send";
        Ok(reply)
    }
    fn review_cancelled(&self) -> bool {
        if self.reviewing && !self.review_cancelled.get() && interview::escape_waiting() {
            self.review_cancelled.set(true);
            let _ = writeln!(io::stderr(), "Cancelling the review; any late result is discarded.");
        }
        self.review_cancelled.get()
    }
    fn review_finished(&mut self) -> bool {
        let completed = !self.review_cancelled();
        self.reviewing = false;
        self.review_cancelled.set(false);
        completed
    }
    fn interview_notice(&mut self, text: &str) {
        // Not eprintln: a closed stderr must not undo an outcome that is already saved.
        let _ = writeln!(io::stderr().lock(), "\n{}", interview::inline(text));
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        if !self.interactive || matches!(name, "EnterPlanMode" | "ExitPlanMode") {
            return false;
        }
        {
            if name == "WebFetch" {
                eprintln!(
                    "Fetch this URL and share page content with the current model for a separate extraction request?"
                );
            }
            if name == "Monitor" {
                eprintln!("Run background Bash for up to 30 minutes and share stdout with the model?");
            }
            eprintln!("\nTool: {name:?}\nArguments: {input}\nAllow once? Type yes to proceed:");
        }
        matches!(
            console_worktree::input::read_modal_line(true),
            Ok(console_worktree::input::ModalInput::Line(reply)) if reply.trim() == "yes"
        )
    }
}
fn run() -> Result<(), String> {
    if env::args().skip(1).eq(["--models"]) {
        println!("{}", reframe_agent::models::catalog());
        return Ok(());
    }
    if env::args().skip(1).eq(["--login-openai"]) {
        return reframe_agent::login_openai();
    }
    let mut args = env::args().skip(1);
    let mut provider = None;
    let mut model = None;
    let mut effort = None;
    let mut resume = None;
    let mut import = None;
    let mut leaf = None;
    let mut fork = None;
    let mut point = None;
    let mut dir = None;
    let mut prompt = None;
    let mut images = Vec::new();
    let mut config = None;
    let mut stream = false;
    let mut plugin_dirs = Vec::new();
    let mut bare = false;
    while let Some(flag) = args.next() {
        if flag == "--bare" {
            bare = true;
            continue;
        }
        if flag == "--tmux" {
            return Err("--tmux is not supported on native Windows".into());
        }
        if matches!(flag.as_str(), "-V" | "--version") {
            println!(
                "reframe-agent {} (Claude compatibility {})",
                env!("CARGO_PKG_VERSION"),
                reframe_agent::CLAUDE_COMPAT_VERSION
            );
            return Ok(());
        }
        if matches!(flag.as_str(), "-h" | "--help") {
            println!("{HELP}");
            return Ok(());
        }
        let arg = args.next().ok_or(HELP)?;
        match flag.as_str() {
            "--output-format" if matches!(arg.as_str(), "stream-json" | "text") => stream = arg == "stream-json",
            "--provider" => provider = Some(arg),
            "--model" => model = Some(arg),
            "--effort" => effort = Some(arg),
            "--resume" => resume = Some(PathBuf::from(arg)),
            "--fork" if fork.is_none() => fork = Some(PathBuf::from(arg)),
            "--before" | "--after" if point.is_none() => point = Some((arg, flag == "--before")),
            "--import-claude" if import.is_none() => import = Some(PathBuf::from(arg)),
            "--leaf" if leaf.is_none() => leaf = Some(uuid::Uuid::parse_str(&arg).map_err(|_| HELP)?),
            "--session-dir" => dir = Some(PathBuf::from(arg)),
            "--config" => config = Some(PathBuf::from(arg)),
            "--plugin-dir" if !arg.is_empty() && !arg.starts_with('-') => {
                plugin_dirs.push(env::current_dir().map_err(|e| e.to_string())?.join(arg))
            }
            "--image" => images.push(PathBuf::from(arg)),
            "-p" | "--print" => prompt = Some(arg),
            _ => return Err(HELP.into()),
        }
    }
    let provider = Provider::new(&provider.ok_or(HELP)?, &model.ok_or(HELP)?, effort)?;
    let interactive = prompt.is_none() && io::stdin().is_terminal() && io::stderr().is_terminal();
    let notices: reframe_agent::JobNotice = if interactive {
        reframe_agent::console_notices(io::stderr()).map_err(|e| e.to_string())?
    } else {
        Arc::new(|_, _| {})
    };
    let counts = (stream
        && env::var("OPENCLAUDE_STREAMLINED_OUTPUT")
            .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")))
    .then(streamlined::Counts::default);
    let root = env::current_dir().map_err(|e| e.to_string())?;
    let mut ui = Console {
        interactive,
        notices,
        outcome: String::new(),
        stream,
        counts,
        boundary: root.clone(),
        cwd: root.clone(),
        last_worktree_hint: None,
        reviewing: false,
        review_cancelled: std::cell::Cell::new(false),
    };
    if let Some(path) = &config {
        config = Some(path.canonicalize().map_err(|e| e.to_string())?);
    }
    if leaf.is_some() && import.is_none()
        || point.is_some() != fork.is_some()
        || fork.is_some() && (resume.is_some() || import.is_some())
    {
        return Err(HELP.into());
    }
    if !images.is_empty() && prompt.as_deref().is_some_and(|s| s.trim_start().starts_with('/')) {
        return Err("Use --image with a message, not a slash command".into());
    }
    let recovery_resume = interactive && resume.is_some() && dir.is_none() && import.is_none() && fork.is_none();
    let continuing = resume.is_some() || import.is_some() || fork.is_some();
    let (store_dir, path) = if let Some(path) = resume {
        if dir.is_some() || import.is_some() {
            return Err(HELP.into());
        }
        let abs = std::path::absolute(&path).map_err(|e| e.to_string())?;
        let parent = abs.parent().ok_or("Invalid resume transcript path")?.to_path_buf();
        (parent, abs)
    } else {
        let folder = match dir {
            Some(d) => std::path::absolute(d).map_err(|e| e.to_string())?,
            None => {
                PathBuf::from(env::var_os("USERPROFILE").ok_or("Missing USERPROFILE")?).join(".reframe-agent/sessions")
            }
        };
        fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let file = folder.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        (folder, file)
    };
    let provider_name = provider.name.clone();
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let (Some(source), Some((at, before))) = (fork, point) {
        reframe_agent::fork_session(&source, &path, &root, &provider.name, &at, before)?;
        eprintln!("Forked into {} (source unchanged; goals not inherited)", path.display());
    }
    if let Some(source) = import {
        reframe_agent::import_native_branch(&source, &path, &root, &provider.name, leaf)?;
        eprintln!("Imported into {} (source unchanged)", path.display());
    }
    let mut session = Session::open(&root, &path, continuing, provider, Arc::clone(&cancel))?;
    let (attach_cwd, attach_boundary) = session.attachment_context();
    let attachments = reframe_agent::Attachments::from_paths_at(&attach_cwd, &attach_boundary, &images)?;
    attachments.validate(&provider_name)?;
    session.language_options(plugin_dirs.clone(), bare);
    let lifecycle = reframe_agent::Lifecycle::new(continuing);
    let stage = console_stage::RecoveryStage::initial(&session, &path, recovery_resume);
    ui.sync_session(&session);
    eprintln!("Session: {}", path.display());
    let mut state = ConsoleState {
        session,
        lifecycle,
        stage,
        store_dir,
        launch_root: root,
        transcript_path: path,
        provider_name,
        explicit_config: config,
        plugin_dirs,
        bare,
        cancel,
    };
    let result = run_console(&mut state, ui, prompt, attachments);
    let end = state.lifecycle.finish(result.as_ref().copied().unwrap_or("other"));
    result.map(|_| ()).and(end)
}

struct ConsoleState {
    session: Session,
    lifecycle: reframe_agent::Lifecycle,
    stage: console_stage::RecoveryStage,
    store_dir: PathBuf,
    launch_root: PathBuf,
    transcript_path: PathBuf,
    provider_name: String,
    explicit_config: Option<PathBuf>,
    plugin_dirs: Vec<PathBuf>,
    bare: bool,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

fn adopt_switch(
    adopted: console_worktree::history::AdoptedSwitch,
    state: &mut ConsoleState,
    ui: &mut Console,
) -> Result<(), String> {
    state.lifecycle.cancel_console(&mut state.session, ui);
    let mut prev = std::mem::replace(&mut state.lifecycle, adopted.lifecycle);
    let prev_end = prev.finish("other");
    state.session = adopted.session;
    state.transcript_path = adopted.transcript_path;
    state.launch_root = adopted.launch_root;
    state.stage.switched();
    ui.sync_session(&state.session);
    let mut msg = adopted.message;
    if let Err(end_err) = prev_end {
        msg.push_str(&format!("\nWarning: previous session end failed: {end_err}"));
    }
    ui.local(&msg)
}

fn dispatch_local_console_command(
    line: &str,
    state: &mut ConsoleState,
    ui: &mut Console,
) -> Option<Result<(), String>> {
    let trimmed = line.trim();
    let (cmd, rest) = trimmed.split_once(char::is_whitespace).unwrap_or((trimmed, ""));
    let rest = rest.trim();
    match cmd {
        "/stage" => state
            .stage
            .command(
                &mut state.session,
                line,
                state.explicit_config.as_deref(),
                &state.cancel,
                ui,
            )
            .map(|result| result.and_then(|message| ui.local(&message))),
        "/ide" => {
            let res = console_worktree::ide::handle_ide_command(rest, &state.session, ui.interactive)
                .and_then(|msg| ui.local(&msg));
            Some(res)
        }
        "/sessions" | "/replay" | "/report" => {
            let res = console_worktree::history::handle_readonly_history(
                cmd,
                rest,
                &state.store_dir,
                &state.launch_root,
                &state.cancel,
            )
            .and_then(|msg| ui.local(&msg));
            Some(res)
        }
        "/resume" => {
            let ctx = console_worktree::history::SwitchContext {
                store_dir: &state.store_dir,
                current_root: &state.launch_root,
                current_transcript: &state.transcript_path,
                provider_name: &state.provider_name,
                explicit_config: state.explicit_config.as_deref(),
                plugin_dirs: &state.plugin_dirs,
                bare: state.bare,
                cancel: &state.cancel,
            };
            let res = match console_worktree::history::handle_resume(rest, &state.session, &ctx, ui) {
                Ok(Ok(adopted)) => adopt_switch(adopted, state, ui),
                Ok(Err(handoff_notice)) => ui.local(&handoff_notice),
                Err(e) => Err(e),
            };
            Some(res)
        }
        "/branch" => {
            let ctx = console_worktree::history::SwitchContext {
                store_dir: &state.store_dir,
                current_root: &state.launch_root,
                current_transcript: &state.transcript_path,
                provider_name: &state.provider_name,
                explicit_config: state.explicit_config.as_deref(),
                plugin_dirs: &state.plugin_dirs,
                bare: state.bare,
                cancel: &state.cancel,
            };
            let res = match console_worktree::history::handle_branch(rest, &state.session, &ctx, ui) {
                Ok(adopted) => adopt_switch(adopted, state, ui),
                Err(e) => Err(e),
            };
            Some(res)
        }
        _ => None,
    }
}

fn run_console(
    state: &mut ConsoleState,
    mut ui: Console,
    prompt: Option<String>,
    mut images: reframe_agent::Attachments,
) -> Result<&'static str, String> {
    use console_worktree::exit::ExitOutcome;

    let interactive = ui.interactive;
    let stream = ui.stream;
    let image_transcript = state.transcript_path.clone();
    let image_context = state.session.attachment_context();
    let mut submit = |text: &str, state: &mut ConsoleState, ui: &mut Console| -> Result<(), String> {
        ui.outcome.clear();
        ui.sync_session(&state.session);
        let _interrupt = if interactive {
            Some(composer::TurnInterrupt::enter(&state.cancel)?)
        } else {
            None
        };
        let matches_images = |state: &ConsoleState| {
            state.transcript_path == image_transcript && state.session.attachment_context() == image_context
        };
        let same_context = matches_images(state);
        let result = if let Some(local_res) = dispatch_local_console_command(text, state, ui) {
            local_res
        } else {
            let mut empty = reframe_agent::Attachments::default();
            // Launch attachments belong to their original conversation and workspace. Do not send
            // them from another checkout, and do not throw the draft away on a transition.
            state.lifecycle.console_input(
                &mut state.session,
                state.explicit_config.as_deref(),
                text,
                if same_context { &mut images } else { &mut empty },
                ui,
            )
        };
        ui.sync_session(&state.session);
        if interactive && same_context && !matches_images(state) && !images.is_empty() {
            eprintln!("\nPending image attachments are held for the original conversation and workspace.");
        }
        if stream {
            let output = result.as_ref().err().unwrap_or(&ui.outcome);
            writeln!(
                io::stdout().lock(),
                "{}",
                serde_json::json!({"type":"result","is_error":result.is_err(),"result":output})
            )
            .map_err(|e| e.to_string())?;
        }
        result
    };
    if let Some(text) = prompt {
        submit(&text, state, &mut ui)?;
        if !stream {
            println!();
        }
        return Ok("other");
    }
    let mut idle_exit = console_worktree::input::IdleExitTracker::default();
    loop {
        let line = if interactive {
            eprintln!();
            match composer::read_line(&mut state.session)? {
                composer::ReadOutcome::Line(line) => {
                    idle_exit.reset();
                    line
                }
                composer::ReadOutcome::Cancelled => {
                    idle_exit.reset();
                    state.lifecycle.cancel_console(&mut state.session, &mut ui);
                    continue;
                }
                composer::ReadOutcome::IdleInterrupt => {
                    state.lifecycle.cancel_console(&mut state.session, &mut ui);
                    if !idle_exit.record_press(std::time::Instant::now()) {
                        eprintln!("Press Ctrl+C or Ctrl+D again to exit.");
                        continue;
                    }
                    "/exit".into()
                }
                composer::ReadOutcome::Eof => return Ok("other"),
            }
        } else {
            let mut line = String::new();
            if io::stdin().read_line(&mut line).map_err(|e| e.to_string())? == 0 {
                return Ok("other");
            }
            line
        };
        if line.trim().is_empty() {
            continue;
        }
        if console_worktree::is_exit_command(line.trim()) {
            if !interactive {
                return Ok("other");
            }
            let _interrupt = composer::TurnInterrupt::enter(&state.cancel)?;
            match console_worktree::exit::handle_interactive_exit(
                &mut state.lifecycle,
                &mut state.session,
                state.explicit_config.as_deref(),
                &mut ui,
            ) {
                ExitOutcome::Close => return Ok("prompt_input_exit"),
                ExitOutcome::ClosePreserve => return Ok("other"),
                ExitOutcome::Stay => continue,
            }
        }
        if let Err(e) = submit(line.trim_end(), state, &mut ui) {
            if !interactive {
                return Err(e);
            }
            eprintln!("\n{e:?}");
        }
        if !stream {
            println!();
        }
    }
}
fn main() {
    reframe_agent::preview_worker();
    if let Err(e) = run() {
        eprintln!("{e:?}");
        std::process::exit(1)
    }
}
