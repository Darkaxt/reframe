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
Interactive: /mcp [prepare [reconnect]|discard|status|list [SERVER]|templates [SERVER]|read SERVER URI|help], /lsp [help], /diagnostics (also -p), /reload-plugins, /status, /models, /model [ID], /effort [LEVEL|default], /context, /usage, /skills, /commands, /search [help], /jobs [ID|stop ID], /tasks, /todos, /plan [DESCRIPTION|open|export|leave|audit-mode|audit-inputs|audit-direct], /clear, /repomap [--tokens N] [--focus PATH] [--focus-symbols NAME] [--stats|--invalidate], /export [-f text|markdown|json] FILE, /compact, /goal TEXT, /goal clear, /SKILL [args], /exit. -p and redirected input never approve tools or expand @ mentions.
MCP resources: /mcp prepare then @ to complete listed resources for your next message; /mcp read SERVER URI for exact or binary reads; /mcp list SERVER or /mcp templates SERVER to retry a failed live server (/mcp prepare reconnect for a full reconnect); Read with the saved mcp-result:<id> token (also after --resume).";
mod composer;
mod interview;
mod streamlined;
struct Console {
    outcome: String,
    stream: bool,
    counts: Option<streamlined::Counts>,
    interactive: bool,
    notices: reframe_agent::JobNotice,
    /// Esc cancels an independent review only between its send and `review_finished` or the next plan view.
    reviewing: bool,
    review_cancelled: std::cell::Cell<bool>,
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
        interview::questions(&view)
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
        let reply = interview::plan(&view)?;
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
        let mut reply = String::new();
        io::stdin().read_line(&mut reply).is_ok() && reply.trim() == "yes"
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
    let mut ui = Console {
        interactive,
        notices,
        outcome: String::new(),
        stream,
        counts,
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
    let root = env::current_dir().map_err(|e| e.to_string())?;
    let attachments = reframe_agent::Attachments::from_paths(&root, &images)?;
    attachments.validate(&provider.name)?;
    if !images.is_empty() && prompt.as_deref().is_some_and(|s| s.trim_start().starts_with('/')) {
        return Err("Use --image with a message, not a slash command".into());
    }
    let continuing = resume.is_some() || import.is_some() || fork.is_some();
    let path = if let Some(path) = resume {
        if dir.is_some() || import.is_some() {
            return Err(HELP.into());
        }
        path
    } else {
        let folder = match dir {
            Some(d) => d,
            None => {
                PathBuf::from(env::var_os("USERPROFILE").ok_or("Missing USERPROFILE")?).join(".reframe-agent/sessions")
            }
        };
        fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        folder.join(format!("{}.jsonl", uuid::Uuid::new_v4()))
    };
    if let (Some(source), Some((at, before))) = (fork, point) {
        reframe_agent::fork_session(&source, &path, &root, &provider.name, &at, before)?;
        eprintln!("Forked into {} (source unchanged; goals not inherited)", path.display());
    }
    if let Some(source) = import {
        reframe_agent::import_native_branch(&source, &path, &root, &provider.name, leaf)?;
        eprintln!("Imported into {} (source unchanged)", path.display());
    }
    let mut session = Session::open(&root, &path, continuing, provider, Arc::default())?;
    session.language_options(plugin_dirs, bare);
    session.configure(config.as_deref(), &mut ui)?;
    let mut lifecycle = reframe_agent::Lifecycle::new(continuing);
    lifecycle.start(&mut session)?;
    eprintln!("Session: {}", path.display());
    let result = run_console(&mut lifecycle, config.as_deref(), session, ui, prompt, attachments);
    let end = lifecycle.finish(if interactive { "prompt_input_exit" } else { "other" });
    result.and(end)
}
fn run_console(
    lifecycle: &mut reframe_agent::Lifecycle,
    config: Option<&std::path::Path>,
    mut session: Session,
    mut ui: Console,
    prompt: Option<String>,
    mut images: reframe_agent::Attachments,
) -> Result<(), String> {
    let interactive = ui.interactive;
    let stream = ui.stream;
    let submit = |lifecycle: &mut reframe_agent::Lifecycle,
                  session: &mut Session,
                  ui: &mut Console,
                  images: &mut reframe_agent::Attachments,
                  text: &str|
     -> Result<(), String> {
        ui.outcome.clear();
        let result = lifecycle.console_input(session, config, text, images, ui);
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
        submit(lifecycle, &mut session, &mut ui, &mut images, &text)?;
        if !stream {
            println!();
        }
        return Ok(());
    }
    loop {
        let line = if interactive {
            eprintln!();
            match composer::read_line(&mut session)? {
                composer::ReadOutcome::Line(line) => line,
                composer::ReadOutcome::Cancelled => {
                    let _ = lifecycle.cancel_console(&mut session, &mut ui);
                    continue;
                }
                composer::ReadOutcome::Eof => break,
            }
        } else {
            let mut line = String::new();
            if io::stdin().read_line(&mut line).map_err(|e| e.to_string())? == 0 {
                break;
            }
            line
        };
        if line.trim() == "/exit" {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        if let Err(e) = submit(lifecycle, &mut session, &mut ui, &mut images, line.trim_end()) {
            if !interactive {
                return Err(e);
            }
            eprintln!("\n{e:?}");
        }
        if !stream {
            println!();
        }
    }
    Ok(())
}
fn main() {
    reframe_agent::preview_worker();
    if let Err(e) = run() {
        eprintln!("{e:?}");
        std::process::exit(1)
    }
}
