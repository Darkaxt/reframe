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
  [--image WORKSPACE_FILE]... (first non-command prompt; PNG/JPEG/WebP, GIF except on Gemini; 20 images and 2 MiB total)
Start from the workspace. Default storage: %USERPROFILE%/.reframe-agent/sessions.
ChatGPT: reframe-agent --login-openai (browser), or CODEX_API_KEY and CODEX_ACCOUNT_ID. Anthropic: ANTHROPIC_API_KEY.
-V, --version: Rust package and Claude compatibility revisions.
Gemini: GEMINI_API_KEY (not Antigravity). --config enables the named file's commands.
--models: pinned Codex catalog (JSON), not live entitlements.
Interactive: /status, /models, /model [ID], /effort [LEVEL|default], /context, /usage, /skills, /commands, /search [help], /jobs [ID|stop ID], /tasks, /todos, /plan [DESCRIPTION], /repomap [--tokens N] [--focus PATH] [--focus-symbols NAME] [--stats|--invalidate], /export [-f text|markdown|json] FILE, /compact, /goal TEXT, /goal clear, /SKILL [args], /exit. -p never approves tools.";
struct Console {
    interactive: bool,
    notices: reframe_agent::JobNotice,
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
impl Ui for Console {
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
        if data["kind"] == "search" {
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
        let safe: String = text
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        let mut out = io::stdout().lock();
        write!(out, "{safe}")
            .and_then(|_| out.flush())
            .map_err(|e| e.to_string())
    }
    fn ask(&mut self, questions: &[Value]) -> Result<Value, String> {
        if !self.interactive {
            return Err("Questions require a terminal".into());
        }
        let mut rows = Vec::new();
        for q in questions {
            eprintln!("\n{}: {}", q["header"], q["question"]);
            for (index, option) in q["options"].as_array().ok_or("Missing choices")?.iter().enumerate() {
                eprintln!("{}. {} — {}", index + 1, option["label"], option["description"]);
                if q["multiSelect"] != true && option["preview"].is_string() {
                    eprintln!("{}", option["preview"]);
                }
            }
            eprintln!(
                "Enter {} or type other: TEXT. Empty cancels.",
                if q["multiSelect"] == true {
                    "comma-separated numbers"
                } else {
                    "one number"
                }
            );
            let mut line = String::new();
            io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
            let answer = line.trim();
            if answer.is_empty() {
                return Ok(Value::Null);
            }
            if let Some(other) = answer.strip_prefix("other:") {
                rows.push(serde_json::json!({"selected":[],"other":other.trim()}));
            } else {
                let selected = answer
                    .split(',')
                    .map(|s| {
                        s.trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|n| n.checked_sub(1))
                            .ok_or("Expected a choice number")
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                rows.push(serde_json::json!({"selected":selected}));
            }
        }
        Ok(Value::Array(rows))
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        if !self.interactive {
            return false;
        }
        if name == "ExitPlanMode" {
            let Some(plan) = input["plan"].as_str() else {
                return false;
            };
            let safe: String = plan
                .chars()
                .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                .collect();
            eprintln!("\nProposed plan:\n{safe}\n\nApprove this plan and leave plan mode? Tool permissions remain unchanged. Type yes:");
        } else {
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
    while let Some(flag) = args.next() {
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
    let mut ui = Console { interactive, notices };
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
    session.configure(config.as_deref(), &mut ui)?;
    let mut lifecycle = reframe_agent::Lifecycle::new(continuing);
    lifecycle.start(&mut session)?;
    eprintln!("Session: {}", path.display());
    let result = run_console(session, ui, prompt, attachments);
    let end = lifecycle.finish(if interactive { "prompt_input_exit" } else { "other" });
    result.and(end)
}
fn run_console(
    mut session: Session,
    mut ui: Console,
    prompt: Option<String>,
    mut images: reframe_agent::Attachments,
) -> Result<(), String> {
    let interactive = ui.interactive;
    let mut submit = |text: &str| session.console_input(text, &mut images, &mut ui);
    if let Some(text) = prompt {
        submit(&text)?;
        println!();
        return Ok(());
    }
    loop {
        if interactive {
            eprint!("\n> ");
        }
        let mut line = String::new();
        if io::stdin().read_line(&mut line).map_err(|e| e.to_string())? == 0 || line.trim() == "/exit" {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        if let Err(e) = submit(line.trim_end()) {
            if !interactive {
                return Err(e);
            }
            eprintln!("\n{e:?}");
        }
        println!();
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
