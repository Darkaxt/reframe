//! The thread tools: `reframe-host --thread-tools <url> <token>`, an MCP server (JSON-RPC over standard input and
//! output, one message per line) that the sessions reframe starts get through `--mcp-config` (reframe-services'
//! spawn_plan). Its one tool, `open_thread`, asks reframe to open another thread (a session of its own, in a tile the
//! user sees and can take over), on OpenAI or Claude, with a first prompt: it posts the request to the host's hook
//! server as the session's `OpenThread` event, and the attached reframe creates the thread as its New session dialog
//! would. The two threads then talk with message_thread, whatever their providers (SendMessage, tagged with each one's
//! provider and model by msgtag.rs, reaches only Claude sessions).

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use reframe_services::usage;
use serde_json::{json, Value};

use crate::statusline;
use crate::tasks::{self, Tasks};

/// Characters: reframe takes a first prompt of up to 20000 (NewSession.MaxPrompt), with the line saying who opened it.
const MAX_PROMPT: usize = 19_000;
/// Claude Code's /goal takes a condition of at most 4000 characters.
const MAX_GOAL: usize = 4_000;

pub fn run(args: &[String]) -> i32 {
    let (url, token, tasks) = match args {
        [url, token] => (url, token, None),
        [url, token, dir] => (
            url,
            token,
            session_of(url).map(|session_id| Tasks {
                dir: dir.into(),
                session_id,
            }),
        ),
        _ => return 2,
    };
    let stdin = std::io::stdin();
    let stdout = Arc::new(Mutex::new(std::io::stdout()));
    let write = |stdout: &Mutex<std::io::Stdout>, answer: &Value| {
        let mut out = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        writeln!(out, "{answer}").and_then(|_| out.flush()).is_ok()
    };
    // request_audit's waits, by request id: a cancel from the client ends one.
    let waiting: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> = Arc::default();
    let mut listed = false;
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message["method"] == "notifications/cancelled" {
            let id = message["params"]["requestId"].to_string();
            if let Some(flag) = waiting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&id)
            {
                flag.store(true, Ordering::Relaxed);
            }
            continue;
        }
        // A wait for an audit's verdict runs on a thread of its own: the other tools go on meanwhile.
        if let (Some(tasks), true, Some(id)) = (tasks.as_ref(), crate::audit::waits(&message), message.get("id")) {
            let (tasks, id) = (
                Tasks {
                    dir: tasks.dir.clone(),
                    session_id: tasks.session_id.clone(),
                },
                id.clone(),
            );
            let flag = Arc::new(AtomicBool::new(false));
            waiting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id.to_string(), flag.clone());
            let (stdout, waiting) = (stdout.clone(), waiting.clone());
            let arguments = message["params"]["arguments"].clone();
            std::thread::spawn(move || {
                let result =
                    crate::audit::wait_status(&tasks, &arguments, &|| flag.load(Ordering::Relaxed), tasks::now_ms());
                waiting
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id.to_string());
                // A cancelled request is not answered (MCP).
                if !flag.load(Ordering::Relaxed) {
                    let result = match result {
                        Ok(text) => text_result(false, &text),
                        Err(text) => text_result(true, &text),
                    };
                    let _ = write(&stdout, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                }
            });
            continue;
        }
        if let Some(answer) = answer(&message, tasks.as_ref(), &mut |body| {
            statusline::post(url, token, body).unwrap_or(false)
        }) {
            if !write(&stdout, &answer) {
                break;
            }
        }
        // The client has the tools now: reframe gives a thread that waits for them (agy, which takes its first
        // prompt before its MCP servers are up) that prompt from now on.
        if !listed && message.get("method").and_then(Value::as_str) == Some("tools/list") {
            listed = true;
            let _ = statusline::post(url, token, json!({ "toolsReady": true }).to_string().as_bytes());
        }
    }
    0
}

/// The answer to one JSON-RPC message (none for a notification). `post` sends the request to reframe and says
/// whether the host took it.
/// The reframe session of the hook address `http://…/hook/<session id>/OpenThread`.
fn session_of(url: &str) -> Option<String> {
    let rest = &url[url.find("/hook/")? + 6..];
    crate::hooks::decode_uri_component(rest.split('/').next()?)
}

fn answer(message: &Value, tasks: Option<&Tasks>, post: &mut dyn FnMut(&[u8]) -> bool) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => {
            let mut result = json!({
                "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "reframe", "version": env!("CARGO_PKG_VERSION") },
            });
            result["instructions"] = json!(if tasks.is_some() {
                format!("{} {}", tasks::INSTRUCTIONS, MESSAGING)
            } else {
                MESSAGING.to_owned()
            });
            result
        }
        "ping" => json!({}),
        "tools/list" => {
            let mut tools = vec![
                tool(catalog(tasks).as_ref()),
                message_tool(),
                wake_tool(),
                read_tool(),
                close_tool(),
                move_tool(),
                rename_tool(),
                goal_tool(),
                model_tool(),
            ];
            if tasks.is_some() {
                tools.push(list_tool());
                tools.push(inbox_tool());
                tools.push(crate::audit::tool());
                tools.extend(tasks::tools());
            }
            json!({ "tools": tools })
        }
        "tools/call" if message["params"]["name"] == "open_thread" => {
            call(&message["params"]["arguments"], catalog(tasks).as_ref(), post)
        }
        "tools/call" if message["params"]["name"] == "message_thread" => {
            let arguments = &message["params"]["arguments"];
            let mut result = wake(arguments, arguments["wake"].as_bool().unwrap_or(false), post);
            // A verdict line in a message Reframe took goes in the audit ledger (request_audit), and the answer says so.
            if let (Some(tasks), Some(text), false) = (tasks, arguments["message"].as_str(), result["isError"] == true)
            {
                if let Some(note) = crate::audit::note_verdict(tasks, text, tasks::now_ms()) {
                    if let Some(Value::String(answer)) = result.pointer_mut("/content/0/text") {
                        answer.push_str(&note);
                    }
                }
            }
            result
        }
        "tools/call" if message["params"]["name"] == "wake_thread" => wake(&message["params"]["arguments"], true, post),
        "tools/call" if message["params"]["name"] == "read_thread" => read(&message["params"]["arguments"], post),
        "tools/call" if message["params"]["name"] == "close_thread" => close(&message["params"]["arguments"], post),
        "tools/call" if message["params"]["name"] == "move_thread" => {
            move_thread(&message["params"]["arguments"], post)
        }
        "tools/call" if message["params"]["name"] == "rename_thread" => {
            rename_thread(&message["params"]["arguments"], post)
        }
        "tools/call" if message["params"]["name"] == "set_goal" => set_goal(&message["params"]["arguments"], post),
        "tools/call" if message["params"]["name"] == "set_thread_model" => {
            set_model(&message["params"]["arguments"], post)
        }
        "tools/call" if message["params"]["name"] == "read_message" => match tasks {
            Some(tasks) => read_message(tasks, &message["params"]["arguments"]),
            None => text_result(
                true,
                "Reframe gave this thread no inbox: read the file the message names.",
            ),
        },
        "tools/call" if message["params"]["name"] == "request_audit" => match tasks {
            Some(tasks) => {
                let models = catalog(Some(tasks)).map(|c| c.openai);
                // Reframe's own quota monitor (the profile's quota.json, shared with the host), read again when due; a
                // failed Codex read is an error, not low quota (see audit::request).
                let mut quota = || {
                    let profile = tasks.dir.parent().unwrap_or(&tasks.dir);
                    usage::require_codex(usage::quota(
                        &usage::file_in(profile),
                        Some(std::path::Path::new(usage::COORDINATOR_INBOX)),
                        &usage::now,
                        || usage::read_codex(usage::CODEX_TIMEOUT),
                    ))
                };
                match crate::audit::request(
                    tasks,
                    &message["params"]["arguments"],
                    models.as_deref(),
                    &mut quota,
                    post,
                    tasks::now_ms(),
                ) {
                    Ok(text) => text_result(false, &text),
                    Err(text) => text_result(true, &text),
                }
            }
            None => text_result(true, "Reframe gave this thread no audit ledger."),
        },
        "tools/call" if message["params"]["name"] == "list_threads" => match tasks {
            Some(tasks) => list(&tasks.dir),
            None => text_result(true, "Reframe gave this thread no thread list."),
        },
        "tools/call" => match (tasks, message["params"]["name"].as_str()) {
            (Some(tasks), Some(name)) if tasks::NAMES.contains(&name) => {
                match tasks.call(name, &message["params"]["arguments"]) {
                    Ok(text) => text_result(false, &text),
                    Err(text) => text_result(true, &text),
                }
            }
            _ => text_result(true, "Unknown tool."),
        },
        _ => {
            return Some(json!({ "jsonrpc": "2.0", "id": id,
                "error": { "code": -32601, "message": format!("Unknown method {method}") } }))
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// The models the subscriptions offer, as the shell last found them (ModelCatalog.cs writes `models.json` beside the
/// tasks folder): Gemini families and the proxy's ids. Read at each use, since the shell refreshes it.
struct Catalog {
    gemini: Vec<String>,
    openai: Vec<String>,
}

const LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];

fn catalog(tasks: Option<&Tasks>) -> Option<Catalog> {
    let dir = &tasks?.dir;
    catalog_from(&std::fs::read_to_string(dir.parent().unwrap_or(dir).join("models.json")).ok()?)
}

/// A missing list (or an invalid file) is unknown: the static text applies and nothing is refused.
fn catalog_from(text: &str) -> Option<Catalog> {
    let value: Value = serde_json::from_str(text).ok()?;
    let ids = |key: &str| -> Vec<String> {
        value[key]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    };
    let mut gemini: Vec<String> = Vec::new();
    for id in ids("gemini") {
        // agy also offers orchestrators and Claude models: not a Gemini thread's.
        if id.starts_with("gemini-") && !id.contains("orchestrator") {
            let family = gemini_family(&id).to_owned();
            if !gemini.contains(&family) {
                gemini.push(family);
            }
        }
    }
    Some(Catalog {
        gemini,
        openai: ids("openai"),
    })
}

/// A Gemini id without the effort agy's ids carry (gemini-4-neon-xhigh is gemini-4-neon).
fn gemini_family(id: &str) -> &str {
    if id.starts_with("gemini-") {
        for level in LEVELS {
            if let Some(family) = id.strip_suffix(&format!("-{level}")) {
                return family;
            }
        }
    }
    id
}

/// " a, b or c".
fn one_of(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// Why `model` must not be opened on `provider` (with the models there are), or None. As ModelCatalog.Refusal.
fn refusal(catalog: Option<&Catalog>, provider: &str, model: Option<&str>) -> Option<String> {
    let (catalog, model) = (catalog?, model?);
    if model == "default" {
        return None;
    }
    match provider {
        "gemini" if !catalog.gemini.is_empty() => {
            (!catalog.gemini.iter().any(|f| f == gemini_family(model))).then(|| {
                format!(
                    "{model} is not available. Available Gemini models: {}.",
                    catalog.gemini.join(", ")
                )
            })
        }
        "openai" if !catalog.openai.is_empty() => {
            // -fast is the proxy's variant of a model it lists (gpt-6.2-sol-fast is gpt-6.2-sol).
            let bare = model.strip_suffix("-fast").unwrap_or(model);
            (!catalog.openai.iter().any(|id| id == model || id == bare)).then(|| {
                let gpt: Vec<&str> = catalog
                    .openai
                    .iter()
                    .map(String::as_str)
                    .filter(|id| id.starts_with("gpt-"))
                    .collect();
                format!("{model} is not available. Available OpenAI models: {}.", gpt.join(", "))
            })
        }
        _ => None,
    }
}

/// The part of open_thread's model description that names the models: the catalog's when known.
fn model_description(catalog: Option<&Catalog>) -> String {
    let gemini = match catalog.filter(|c| !c.gemini.is_empty()) {
        Some(c) => one_of(&c.gemini.iter().map(String::as_str).collect::<Vec<_>>()),
        None => "gemini-4-neon, gemini-4-carbon or gemini-4-hydrogen".to_owned(),
    };
    let gpt: Vec<&str> = catalog
        .map(|c| {
            c.openai
                .iter()
                .map(String::as_str)
                .filter(|id| id.starts_with("gpt-"))
                .collect()
        })
        .unwrap_or_default();
    let openai = if gpt.is_empty() {
        "gpt-6.2-sol, gpt-6.2-astra, gpt-6.1-sol or gpt-6.1-terra".to_owned()
    } else {
        one_of(&gpt)
    };
    format!(
        "A model. For gemini: {gemini}, with the effort set by reasoning_effort (Neon and Hydrogen go up to xhigh, \
         the others to high). Reframe builds Antigravity's model id (e.g. gemini-4-neon-xhigh) from the two, so there are \
         no variants to look up: the user's \"Gemini Neon\" or \"Hydrogen\" is the family. For openai name one \
         explicitly: {openai}, each also as -fast (e.g. gpt-6.2-sol-fast), with the effort set by reasoning_effort. openai \
         threads run through the local proxy, so Codex app settings do not reach them; never change ~/.codex/config.toml. \
         Daybreak mode (Codex's daybreak_blue access program) is the proxy's -daybreak variant of a model that offers it: \
         \"GPT 6 Daybreak\" is gpt-6-sol-daybreak (not gpt-daybreak-blue-latest, a different model); if no -daybreak id is \
         listed, say Daybreak is unavailable instead of picking another model. Other ids the proxy lists (its /v1/models) work \
         too. Left out, the user's saved default is used; it can be outdated, and an unknown model makes the thread fail at \
         its first request (Reframe then tells you). For claude: opus, sonnet or haiku."
    )
}

fn tool(catalog: Option<&Catalog>) -> Value {
    json!({
        "name": "open_thread",
        "description": "Open another Reframe thread: an agent of its own, in a tile the user sees and can take over, \
            running on the provider you choose: OpenAI (GPT, in Claude Code through the local proxy), Claude (Claude Code) \
            or Gemini (Google's, in the Antigravity CLI). Use it to hand work to another thread or model, or to get a \
            second opinion; the delegation standard, where installed, decides when, to whom and at what effort (e.g. \
            \"Gemini Neon\" is provider gemini, model gemini-4-neon). It \
            starts in this thread's folder, or in folder when its work belongs to another project and that thread's \
            client already trusts it (a thread of that client works or worked there; any other folder would stop at the \
            trust prompt, so Reframe opens it in yours then and tells you), with your prompt, told which thread opened it, and knows nothing else: say the task, the absolute paths it works on, what \
            not to touch, and to send its report to your thread with message_thread when done or blocked. Its report \
            comes to you as a message; do not poll or sleep for it. read_thread shows its work, message_thread talks to \
            it (whatever its provider; SendMessage and ListAgents reach only Claude sessions). Ask it to list the \
            temporary files it makes. Once its delivery is checked, its lessons kept and its temporary files, branches \
            and scratch cleaned up, delete it with close_thread (action delete); a persistent service thread is kept. Threads opening threads stop 3 levels \
            below the user's thread, and a thread runs at most 6 threads it opened at a time; Reframe tells you when \
            the new thread's prompt names a repository another busy thread is editing. The reframe-threads skill, where \
            installed, has the full procedure.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The new thread's name, which message_thread reaches it by." },
                "prompt": { "type": "string", "description": "Its first prompt: the task, with what it needs to know." },
                "provider": { "type": "string", "enum": ["openai", "claude", "gemini"], "description": "Which models the new thread runs on: openai, claude or gemini (Google's, through the Antigravity CLI). Always chosen, never assumed." },
                "model": { "type": "string", "description": model_description(catalog) },
                "reasoning_effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"], "description": "The reasoning effort; the user's default for the provider if left out." },
                "folder": { "type": "string", "description": "The absolute folder it works in, when its work belongs to another project: only a folder its client already trusts. This thread's folder if left out." },
                "goal": { "type": "string", "description": GOAL_DESCRIPTION },
            },
            "required": ["name", "prompt", "provider"],
        },
    })
}

fn call(arguments: &Value, catalog: Option<&Catalog>, post: &mut dyn FnMut(&[u8]) -> bool) -> Value {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let (Some(name), Some(prompt)) = (text("name"), text("prompt")) else {
        return text_result(true, "Give the thread a name and a prompt.");
    };
    if prompt.chars().count() > MAX_PROMPT {
        return text_result(
            true,
            "The prompt is too long; put the details in a file and point to it.",
        );
    }
    let provider = match text("provider") {
        Some("openai") => "openai",
        Some("claude") => "claude",
        Some("gemini") => "gemini",
        _ => return text_result(true, "Choose the provider: openai, claude or gemini."),
    };
    // Another folder is taken only when the new thread's client already trusts it (the shell checks): any other would
    // stop at Claude Code's or agy's workspace prompt, so the shell opens it in this thread's folder then and says so.
    let folder = text("folder");
    // Advertised as reasoning_effort: Claude Code does not show an MCP tool a parameter called effort.
    let effort = match text("reasoning_effort").or_else(|| text("effort")) {
        None => None,
        Some(e @ ("low" | "medium" | "high" | "xhigh" | "max")) => Some(e),
        Some(_) => return text_result(true, "effort is one of low, medium, high, xhigh or max."),
    };
    // Refused here, where the caller sees it at once: agy would run its default in place of a model it does not have.
    if let Some(why) = refusal(catalog, provider, text("model")) {
        return text_result(true, &format!("The thread \"{name}\" was not opened: {why}"));
    }
    let goal = text("goal");
    if goal.is_some_and(|g| g.chars().count() > MAX_GOAL) {
        return text_result(true, &format!("The goal is longer than {MAX_GOAL} characters; state the condition briefly and point to a file for the details."));
    }
    let request = json!({ "name": name, "prompt": prompt, "provider": provider, "folder": folder, "model": text("model"), "effort": effort, "goal": goal });
    if !post(request.to_string().as_bytes()) {
        return text_result(true, "Reframe did not take the request: no Reframe window is attached to this thread's host (or it is not running), so nothing was opened. Try again once Reframe is open.");
    }
    let family = match provider {
        "claude" => "Claude",
        "gemini" => "Gemini",
        _ => "OpenAI",
    };
    text_result(
        false,
        &format!(
            "Reframe was asked to open the thread \"{name}\" on {family} in {}. It opens in a tile beside this one if \
             Reframe's window is open, and starts with your prompt. Talk to it with message_thread to \"{name}\" and see \
             its work with read_thread (not SendMessage or ListAgents, which reach only Claude sessions). Its replies come \
             to you as messages; do not poll for them. Once its delivery is checked, its lessons kept and its temporary \
             files cleaned up, delete it with close_thread (action delete), unless it is a persistent service thread.",
            match folder {
                Some(f) => format!(
                    "{f} if its client trusts that folder already (otherwise in this thread's folder, and a message tells you)"
                ),
                None => "this thread's folder".to_owned(),
            }
        ),
    )
}

/// Part of the server's guide: messaging other threads. Without it threads told the user they could not reach a
/// running one (a Gemini thread has no SendMessage).
const MESSAGING: &str = "To give another Reframe thread a message (Claude, ChatGPT or Gemini, running or ended), use \
    message_thread with its name; an ended thread gets it when it next starts, or now with wake: true. A message \
    starting with \"[message from the Reframe thread ...]\" came that way: answer with message_thread to that name \
    when an answer is wanted. To see what another thread has been doing, use read_thread. To hand work to another \
    model (GPT, Gemini or another Claude), open a thread with open_thread: its tool description says how. In a Claude \
    or ChatGPT thread, the conversation before its last compaction is moved out of the transcript into \
    <projects folder>/<project>/<session id>/history/history.jsonl (the session id is $CLAUDE_CODE_SESSION_ID), the \
    lines as they were; index.md beside it lists each earlier turn with its time and line there. Grep or read it when \
    you need something from before the compaction.";

fn message_tool() -> Value {
    json!({
        "name": "message_thread",
        "description": "Send a message to another Reframe thread, by the name Reframe shows: a Claude, ChatGPT or \
            Gemini thread, running or ended (any provider; SendMessage reaches only Claude sessions). A running thread \
            gets it at once (a working Claude thread queues it, as when the user types while it works), unless the user \
            is in that thread's tile or writing in it, or it asks a permission or a question; a busy Gemini thread gets \
            it when idle. An ended thread is not started: it gets the message when it next runs (the user's Resume, a \
            task, a wake), unless wake is true, which resumes it now (its own conversation, as the user's Resume does). \
            The message is marked with your thread's name, so it can answer with message_thread too. When several \
            threads have that name, all of them get it (only the running ones if any runs), unless provider picks one. \
            If no thread has that name, Reframe tells you in a message.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The name of the thread, as Reframe shows it." },
                "message": { "type": "string", "description": "What it should do or know: stand-alone, as it does not know why you write." },
                "wake": { "type": "boolean", "description": "Resume the thread now if it has ended. False by default: it gets the message when it next starts." },
                "provider": { "type": "string", "enum": ["openai", "claude", "gemini"], "description": "Only the thread of that name running on these models, when several share the name." },
            },
            "required": ["name", "message"],
        },
    })
}

fn wake_tool() -> Value {
    json!({
        "name": "wake_thread",
        "description": "The same as message_thread with wake: true (its older name): an ended thread is resumed to get \
            the message.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The name of the thread to wake, as Reframe shows it." },
                "message": { "type": "string", "description": "What it should do or know: stand-alone, as it does not know why you write." },
            },
            "required": ["name", "message"],
        },
    })
}

fn read_tool() -> Value {
    json!({
        "name": "read_thread",
        "description": "See what another Reframe thread has been doing: its last turns (what it was asked, what it \
            answered, the tools it ran with a short result), whatever its provider, running or ended. Reframe types \
            them into this thread in a message (through a file when long), with the path of its full transcript. Use it \
            to check on a thread you opened or work with, instead of guessing from the files it changes.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The name of the thread, as Reframe shows it (the id in brackets after it picks one of several)." },
                "turns": { "type": "integer", "description": "How many of its last turns (a turn starts at a message it was given). 10 by default, at most 100." },
                "provider": { "type": "string", "enum": ["openai", "claude", "gemini"], "description": "Only the thread of that name running on these models, when several share the name." },
            },
            "required": ["name"],
        },
    })
}

fn read(arguments: &Value, post: &mut dyn FnMut(&[u8]) -> bool) -> Value {
    let Some(name) = arguments
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return text_result(true, "Give the name of the thread.");
    };
    let provider = match arguments.get("provider").and_then(Value::as_str) {
        None => None,
        Some(p @ ("openai" | "claude" | "gemini")) => Some(p),
        Some(_) => return text_result(true, "provider is one of openai, claude or gemini."),
    };
    let turns = arguments.get("turns").and_then(Value::as_u64).map(|n| n.clamp(1, 100));
    if !post(
        json!({ "read": name, "turns": turns, "provider": provider })
            .to_string()
            .as_bytes(),
    ) {
        return text_result(true, "Reframe's host did not take the request (is Reframe running?).");
    }
    text_result(
        false,
        &format!(
            "Reframe was asked for the recent turns of \"{name}\"; they come in a message in a moment (or a message \
             says no thread has that name). Wait for it: Reframe's messages folder holds other threads' messages, \
             not this answer."
        ),
    )
}

fn wake(arguments: &Value, resume: bool, post: &mut dyn FnMut(&[u8]) -> bool) -> Value {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let (Some(name), Some(message)) = (text("name"), text("message")) else {
        return text_result(true, "Give the name of the thread and a message.");
    };
    if message.chars().count() > MAX_PROMPT {
        return text_result(
            true,
            "The message is too long; put the details in a file and point to it.",
        );
    }
    let provider = match text("provider") {
        None => None,
        Some(p @ ("openai" | "claude" | "gemini")) => Some(p),
        Some(_) => return text_result(true, "provider is one of openai, claude or gemini."),
    };
    if !post(
        json!({ "wake": name, "message": message, "resume": resume, "provider": provider })
            .to_string()
            .as_bytes(),
    ) {
        return text_result(true, "Reframe's host did not take the request (is Reframe running?).");
    }
    text_result(
        false,
        &format!(
            "Reframe was asked to give the thread \"{name}\" your message. A running thread gets it now; {} If no \
             thread has that name, a message tells you; if several have it, all of them get it unless provider says \
             which.",
            if resume {
                "an ended one is resumed first, which takes a minute."
            } else {
                "an ended one is not started but gets it when it next runs (a message tells you)."
            }
        ),
    )
}

fn close_tool() -> Value {
    json!({
        "name": "close_thread",
        "description": "Shut down another Reframe thread (for example one you opened with open_thread) when its work is done. \
            action \"end\" (the default) stops its Claude session and closes its tile; the thread stays in Reframe's list, \
            ended, and message_thread with wake: true or the user's Resume brings it back. action \"archive\" ends it and then archives its \
            conversation to a verified ZIP, and action \"delete\" ends it and deletes it for good; both ask the user to confirm in \
            Reframe's window first, unless you opened the thread yourself with open_thread (then they just happen), and delete \
            is refused for any thread you did not open. Not for the thread you run in. Give several threads in names to close them all in one request: they are \
            closed one after the other and Reframe sends you one message with the outcome of all, so never send one request per thread. \
            Reframe shows the user no popup for threads you opened yourself.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The name of the thread to close, as Reframe shows it." },
                "names": { "type": "array", "items": { "type": "string" }, "description": "Several threads to close in one request (instead of name)." },
                "action": { "type": "string", "enum": ["end", "archive", "delete"], "description": "end (default), archive or delete (only a thread you opened)." },
            },
        },
    })
}

fn close(arguments: &Value, post: &mut dyn FnMut(&[u8]) -> bool) -> Value {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let mut names: Vec<String> = arguments
        .get("names")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if let Some(name) = text("name") {
        names.insert(0, name.to_string());
    }
    names.dedup();
    if names.is_empty() {
        return text_result(true, "Give the name (or names) of the thread to close.");
    }
    let action = match text("action") {
        None | Some("end") => "end",
        Some("archive") => "archive",
        Some("delete") => "delete",
        Some(_) => return text_result(true, "action is end, archive or delete."),
    };
    let named = names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(", ");
    if !post(json!({ "close": names, "action": action }).to_string().as_bytes()) {
        return text_result(true, "Reframe's host did not take the request (is Reframe running?).");
    }
    text_result(
        false,
        &format!("Reframe was asked to {action}: {named}. One message tells you the outcome of all of them."),
    )
}

fn move_tool() -> Value {
    json!({
        "name": "move_thread",
        "description": "Move another Reframe thread (Claude or ChatGPT) to the folder its work belongs to, for example one \
            you opened for another project, which started in your folder. Its conversation's files move to that folder's \
            Claude Code project, its folder becomes that one (its scheduled tasks stay with it), and a running thread \
            resumes its own conversation there; a busy one is refused, ask again once it is idle. Only to a folder Claude \
            Code already trusts (a thread works or worked there). A thread you did not open moves only after the user \
            agrees in Reframe's window. A message tells you the outcome, with its new transcript's path.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The thread to move, as Reframe shows it (or its id)." },
                "folder": { "type": "string", "description": "The absolute folder it is to work in." },
            },
            "required": ["name", "folder"],
        },
    })
}

fn move_thread(arguments: &Value, post: &mut dyn FnMut(&[u8]) -> bool) -> Value {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let (Some(name), Some(folder)) = (text("name"), text("folder")) else {
        return text_result(true, "Give the thread's name and the folder to move it to.");
    };
    if !post(json!({ "move": name, "folder": folder }).to_string().as_bytes()) {
        return text_result(true, "Reframe's host did not take the request (is Reframe running?).");
    }
    text_result(
        false,
        &format!("Reframe was asked to move \"{name}\" to {folder}. A message tells you the outcome."),
    )
}

fn rename_tool() -> Value {
    json!({
        "name": "rename_thread",
        "description": "Rename another Reframe thread (Claude, ChatGPT or Gemini), for example one you opened whose name             no longer fits its work. Reframe's list and tile show the new name, message_thread and close_thread reach it             by it, and a running Claude Code is told it with /rename once it is idle. A thread you did not open is             renamed only after the user agrees in Reframe's window. A message tells you the outcome.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The thread to rename, as Reframe shows it (or its id)." },
                "new_name": { "type": "string", "description": "Its new name (at most 100 characters)." },
            },
            "required": ["name", "new_name"],
        },
    })
}

const GOAL_DESCRIPTION: &str = "A goal: the condition that must hold before the thread may stop, e.g. \"every image \
    listed in D:/x/plan.md exists in D:/x/out and the report is sent\". The thread gets it as its client's own /goal, \
    which keeps it working until the goal holds: Claude Code's (Claude, GPT) checks the condition at each stop, and the \
    thread can pause it when truly blocked; agy's (Gemini) runs until its model marks the goal complete. A Gemini \
    thread gets it once its first turn with your prompt has ended. Use it for batches a thread must finish without \
    stopping after each item. At most 4000 characters.";

fn goal_tool() -> Value {
    json!({
        "name": "set_goal",
        "description": "Set, change or clear the goal of a Reframe thread you opened (or the manager thread for any): the \
            condition that must hold before it may stop (see open_thread's goal). A running thread gets it as /goal at \
            once (a Gemini thread when it is next idle); one not running, when it next starts. An empty goal clears it. \
            A thread does not set or clear its own goal: its client's goal check decides when it holds. A message tells \
            you the outcome.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The thread, as Reframe shows it (or its id)." },
                "goal": { "type": "string", "description": "The condition; empty to clear the goal." },
            },
            "required": ["name", "goal"],
        },
    })
}

fn set_goal(arguments: &Value, post: &mut dyn FnMut(&[u8]) -> bool) -> Value {
    let Some(name) = arguments
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return text_result(true, "Give the thread's name.");
    };
    let goal = arguments
        .get("goal")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if goal.chars().count() > MAX_GOAL {
        return text_result(true, &format!("The goal is longer than {MAX_GOAL} characters; state the condition briefly and point to a file for the details."));
    }
    if !post(json!({ "setGoal": name, "goal": goal }).to_string().as_bytes()) {
        return text_result(true, "Reframe's host did not take the request (is Reframe running?).");
    }
    text_result(
        false,
        &format!(
            "Reframe was asked to {} the goal of \"{name}\". A message tells you the outcome.",
            if goal.is_empty() { "clear" } else { "set" }
        ),
    )
}

fn model_tool() -> Value {
    json!({
        "name": "set_thread_model",
        "description": "Change the model or reasoning effort of a Reframe thread you opened (or the manager thread for             any), for example a reviewer opened at the wrong effort. Give model, reasoning_effort or both; the same             names as open_thread's. The thread keeps its conversation: a running Claude or ChatGPT thread is given             /model and /effort once it is idle; a running Gemini thread (its effort is part of agy's model id) is             restarted on the new model once it is idle and resumes its conversation; a thread not running starts with             it next time. list_threads shows each thread's model and effort. A message tells you the outcome.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The thread, as Reframe shows it (or its id)." },
                "model": { "type": "string", "description": "The new model, as open_thread names it (for gemini the family, e.g. gemini-4-neon). Leave out to keep it." },
                "reasoning_effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"], "description": "The new reasoning effort. Leave out to keep it." },
            },
            "required": ["name"],
        },
    })
}

fn set_model(arguments: &Value, post: &mut dyn FnMut(&[u8]) -> bool) -> Value {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let Some(name) = text("name") else {
        return text_result(true, "Give the thread's name.");
    };
    let model = text("model");
    let effort = match text("reasoning_effort").or_else(|| text("effort")) {
        None => None,
        Some(e @ ("low" | "medium" | "high" | "xhigh" | "max")) => Some(e),
        Some(other) => {
            return text_result(
                true,
                &format!("{other} is not an effort: low, medium, high, xhigh or max."),
            )
        }
    };
    if model.is_none() && effort.is_none() {
        return text_result(true, "Give a model, a reasoning_effort or both.");
    }
    if !post(
        json!({ "setModel": name, "model": model, "effort": effort })
            .to_string()
            .as_bytes(),
    ) {
        return text_result(true, "Reframe's host did not take the request (is Reframe running?).");
    }
    text_result(
        false,
        &format!("Reframe was asked to change the model or effort of \"{name}\". A message tells you the outcome."),
    )
}

fn rename_thread(arguments: &Value, post: &mut dyn FnMut(&[u8]) -> bool) -> Value {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let (Some(name), Some(to)) = (text("name"), text("new_name")) else {
        return text_result(true, "Give the thread's name and its new name.");
    };
    if !post(json!({ "rename": name, "to": to }).to_string().as_bytes()) {
        return text_result(true, "Reframe's host did not take the request (is Reframe running?).");
    }
    text_result(
        false,
        &format!("Reframe was asked to rename \"{name}\" to \"{to}\". A message tells you the outcome."),
    )
}

fn list_tool() -> Value {
    json!({
        "name": "list_threads",
        "description": "The threads Reframe has, as JSON: for each its name (as Reframe shows it), id (also its client's \
            REFRAME_SESSION environment variable), provider and model, conversationId (the Claude session or agy \
            conversation), effort (null: the provider's default), pid of its client while it runs, status (idle, busy, waiting, ended), folder, and for a Gemini \
            thread its hookFolder (where its agy runs). Read from the file Reframe keeps, threads.json in its profile, \
            which tools outside Reframe can read too. message_thread, read_thread and close_thread also take an id or \
            conversationId as the name.",
        "inputSchema": { "type": "object", "properties": {} },
    })
}

/// The thread map the shell writes beside the tasks folder (ShellController.ThreadMap.cs).
fn list(tasks_dir: &std::path::Path) -> Value {
    let file = tasks_dir.parent().unwrap_or(tasks_dir).join("threads.json");
    match std::fs::read_to_string(&file) {
        Ok(text) => text_result(false, &format!("{}\n{text}", file.display())),
        Err(e) => text_result(
            true,
            &format!(
                "Reframe's thread list {} could not be read ({e}); this Reframe may be older.",
                file.display()
            ),
        ),
    }
}

fn inbox_tool() -> Value {
    json!({
        "name": "read_message",
        "description": "Read a long message Reframe left for this thread: a line \"[Reframe: the message (N characters) \
            waits for you: call the read_message tool with id ...]\" names it. Gives its whole text and takes it out of \
            this thread's inbox (it is in this conversation from then on, and in its history after a compaction). \
            Act on it as if it had been typed here.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "The message's id, as the line gives it." },
            },
            "required": ["id"],
        },
    })
}

/// A message's file in this thread's inbox (`<profile>/messages/<thread id>/<id>.md`, written by the shell's
/// LongMessages): its text without the recipient line, and the file removed. Only this thread's inbox is reached.
fn read_message(tasks: &Tasks, arguments: &Value) -> Value {
    let Some(id) = arguments
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    else {
        return text_result(true, "Give the message's id, as the line naming it gives it.");
    };
    let profile = tasks.dir.parent().unwrap_or(&tasks.dir);
    let path = profile
        .join("messages")
        .join(&tasks.session_id)
        .join(format!("{id}.md"));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return text_result(
            true,
            &format!(
                "No message {id} waits for this thread. Read already, it is earlier in this conversation (or in its \
                 history after a compaction); one kept 14 days unread is gone."
            ),
        );
    };
    let _ = std::fs::remove_file(&path);
    let body = match text.split_once('\n') {
        Some((first, rest)) if first.starts_with("[Reframe: a message for the thread ") => {
            rest.trim_start_matches(['\r', '\n'])
        }
        _ => text.as_str(),
    };
    text_result(false, body)
}

fn text_result(error: bool, text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": error })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc(method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })
    }

    #[test]
    fn speaks_mcp() {
        let mut never = |_: &[u8]| panic!("nothing is posted");
        let init = answer(
            &rpc("initialize", json!({ "protocolVersion": "2025-03-26" })),
            None,
            &mut never,
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["id"], 7);
        let list = answer(&rpc("tools/list", json!({})), None, &mut never).unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "open_thread");
        assert_eq!(
            answer(&json!({ "method": "notifications/initialized" }), None, &mut never),
            None
        );
        assert_eq!(
            answer(&rpc("resources/list", json!({})), None, &mut never).unwrap()["error"]["code"],
            -32601
        );
    }

    #[test]
    fn posts_the_request_to_reframe() {
        let mut posted = Vec::new();
        let call = rpc(
            "tools/call",
            json!({ "name": "open_thread", "arguments": { "name": " Docs ", "prompt": "Review it", "provider": "openai", "folder": "D:\\P" } }),
        );
        let result = answer(&call, None, &mut |body| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        })
        .unwrap();
        assert_eq!(result["result"]["isError"], false);
        // The reply points to the tools that reach every provider, not SendMessage.
        let reply = result["result"]["content"][0]["text"].as_str().unwrap();
        assert!(reply.contains("message_thread to \"Docs\"") && !reply.contains("message it with SendMessage"));
        // The folder goes to the shell, which takes it only when the client trusts it.
        assert!(reply.contains("in D:\\P if its client trusts"));
        assert_eq!(
            posted,
            [
                json!({ "name": "Docs", "prompt": "Review it", "provider": "openai", "folder": "D:\\P", "model": null, "effort": null, "goal": null })
            ]
        );
        let refused = answer(&call, None, &mut |_| false).unwrap();
        assert_eq!(refused["result"]["isError"], true);
    }

    #[test]
    fn moves_a_thread_to_a_folder() {
        let mut posted = Vec::new();
        let call = rpc(
            "tools/call",
            json!({ "name": "move_thread", "arguments": { "name": " Docs ", "folder": "C:\\P" } }),
        );
        let result = answer(&call, None, &mut |body| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        })
        .unwrap();
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(posted, [json!({ "move": "Docs", "folder": "C:\\P" })]);
        let bad = rpc(
            "tools/call",
            json!({ "name": "move_thread", "arguments": { "name": "Docs" } }),
        );
        let refused = answer(&bad, None, &mut |_| panic!("nothing is posted")).unwrap();
        assert_eq!(refused["result"]["isError"], true);
    }

    #[test]
    fn renames_a_thread() {
        let mut posted = Vec::new();
        let call = rpc(
            "tools/call",
            json!({ "name": "rename_thread", "arguments": { "name": " Docs ", "new_name": " Review " } }),
        );
        let result = answer(&call, None, &mut |body| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        })
        .unwrap();
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(posted, [json!({ "rename": "Docs", "to": "Review" })]);
        let bad = rpc(
            "tools/call",
            json!({ "name": "rename_thread", "arguments": { "name": "Docs", "new_name": " " } }),
        );
        let refused = answer(&bad, None, &mut |_| panic!("nothing is posted")).unwrap();
        assert_eq!(refused["result"]["isError"], true);
    }

    #[test]
    fn changes_a_threads_model_or_effort() {
        let mut posted = Vec::new();
        let call = rpc(
            "tools/call",
            json!({ "name": "set_thread_model", "arguments": { "name": " Review ", "reasoning_effort": "medium" } }),
        );
        let result = answer(&call, None, &mut |body| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        })
        .unwrap();
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(
            posted,
            [json!({ "setModel": "Review", "model": null, "effort": "medium" })]
        );
        for arguments in [
            json!({ "name": "Review" }),
            json!({ "name": "Review", "reasoning_effort": "turbo" }),
            json!({ "model": "opus" }),
        ] {
            let bad = rpc(
                "tools/call",
                json!({ "name": "set_thread_model", "arguments": arguments }),
            );
            let refused = answer(&bad, None, &mut |_| panic!("nothing is posted")).unwrap();
            assert_eq!(refused["result"]["isError"], true);
        }
        let list = answer(&rpc("tools/list", json!({})), None, &mut |_| true).unwrap();
        assert!(list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "set_thread_model"));
    }

    #[test]
    fn sets_and_clears_a_goal() {
        let mut posted = Vec::new();
        let mut post = |body: &[u8]| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        };
        let set = rpc(
            "tools/call",
            json!({ "name": "set_goal", "arguments": { "name": " Render ", "goal": " all done " } }),
        );
        assert_eq!(answer(&set, None, &mut post).unwrap()["result"]["isError"], false);
        let clear = rpc(
            "tools/call",
            json!({ "name": "set_goal", "arguments": { "name": "Render", "goal": "" } }),
        );
        assert_eq!(answer(&clear, None, &mut post).unwrap()["result"]["isError"], false);
        assert_eq!(
            posted,
            [
                json!({ "setGoal": "Render", "goal": "all done" }),
                json!({ "setGoal": "Render", "goal": "" })
            ]
        );
        let long = "x".repeat(MAX_GOAL + 1);
        let too_long = rpc(
            "tools/call",
            json!({ "name": "set_goal", "arguments": { "name": "Render", "goal": long } }),
        );
        assert_eq!(
            answer(&too_long, None, &mut |_| panic!("nothing is posted")).unwrap()["result"]["isError"],
            true
        );
        let open = rpc(
            "tools/call",
            json!({ "name": "open_thread", "arguments": { "name": "W", "prompt": "p", "provider": "gemini", "goal": long } }),
        );
        assert_eq!(
            answer(&open, None, &mut |_| panic!("nothing is posted")).unwrap()["result"]["isError"],
            true
        );
        let list = answer(&rpc("tools/list", json!({})), None, &mut |_| true).unwrap();
        assert!(list["result"]["tools"][0]["inputSchema"]["properties"]["goal"].is_object());
    }

    #[test]
    fn closes_a_thread_by_name() {
        let mut posted = Vec::new();
        for arguments in [
            json!({ "name": " Docs " }),
            json!({ "name": "Docs", "action": "archive" }),
            json!({ "names": ["A", " B ", ""], "action": "delete" }),
        ] {
            let call = rpc("tools/call", json!({ "name": "close_thread", "arguments": arguments }));
            let result = answer(&call, None, &mut |body| {
                posted.push(serde_json::from_slice::<Value>(body).unwrap());
                true
            })
            .unwrap();
            assert_eq!(result["result"]["isError"], false);
        }
        assert_eq!(
            posted,
            [
                json!({ "close": ["Docs"], "action": "end" }),
                json!({ "close": ["Docs"], "action": "archive" }),
                json!({ "close": ["A", "B"], "action": "delete" })
            ]
        );
        let bad = rpc(
            "tools/call",
            json!({ "name": "close_thread", "arguments": { "name": "Docs", "action": "remove" } }),
        );
        let refused = answer(&bad, None, &mut |_| panic!("nothing is posted")).unwrap();
        assert_eq!(refused["result"]["isError"], true);
    }

    #[test]
    fn takes_the_reasoning_effort() {
        let list = answer(&rpc("tools/list", json!({})), None, &mut |_| true).unwrap();
        let properties = &list["result"]["tools"][0]["inputSchema"]["properties"];
        assert!(properties["reasoning_effort"].is_object());
        let call = |effort: &str| {
            rpc(
                "tools/call",
                json!({ "name": "open_thread", "arguments": { "name": "W", "prompt": "p", "provider": "openai", "reasoning_effort": effort } }),
            )
        };
        let mut posted = Vec::new();
        let ok = answer(&call("low"), None, &mut |body| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        })
        .unwrap();
        assert_eq!(ok["result"]["isError"], false);
        assert_eq!(posted[0]["effort"], "low");
        let bad = answer(&call("bogus"), None, &mut |_| panic!("posted a bad effort")).unwrap();
        assert_eq!(bad["result"]["isError"], true);
    }

    #[test]
    fn wakes_a_thread_by_name() {
        let mut posted = Vec::new();
        let call = rpc(
            "tools/call",
            json!({ "name": "wake_thread", "arguments": { "name": " Navic ", "message": " Carry on " } }),
        );
        let result = answer(&call, None, &mut |body| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        })
        .unwrap();
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(
            posted,
            [json!({ "wake": "Navic", "message": "Carry on", "resume": true, "provider": null })]
        );
        let bad = rpc(
            "tools/call",
            json!({ "name": "wake_thread", "arguments": { "name": "Navic" } }),
        );
        assert_eq!(answer(&bad, None, &mut |_| true).unwrap()["result"]["isError"], true);
        assert_eq!(answer(&call, None, &mut |_| false).unwrap()["result"]["isError"], true);
    }

    #[test]
    fn lists_the_threads_from_the_map_beside_the_tasks() {
        let root = std::env::temp_dir().join(format!("reframe-map-{}", std::process::id()));
        let tasks = Tasks {
            dir: root.join("tasks"),
            session_id: "s1".into(),
        };
        let mut never = |_: &[u8]| panic!("nothing is posted");
        let call = rpc("tools/call", json!({ "name": "list_threads", "arguments": {} }));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            answer(&call, Some(&tasks), &mut never).unwrap()["result"]["isError"],
            true
        );
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("threads.json"), r#"{"threads":[{"name":"Doodle Jump"}]}"#).unwrap();
        let result = answer(&call, Some(&tasks), &mut never).unwrap();
        assert_eq!(result["result"]["isError"], false);
        assert!(result["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Doodle Jump"));
        assert_eq!(answer(&call, None, &mut never).unwrap()["result"]["isError"], true);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn asks_for_the_turns_of_a_thread() {
        let mut posted = Vec::new();
        for arguments in [
            json!({ "name": " Worker " }),
            json!({ "name": "Worker", "turns": 500, "provider": "claude" }),
        ] {
            let call = rpc("tools/call", json!({ "name": "read_thread", "arguments": arguments }));
            let result = answer(&call, None, &mut |body| {
                posted.push(serde_json::from_slice::<Value>(body).unwrap());
                true
            })
            .unwrap();
            assert_eq!(result["result"]["isError"], false);
        }
        assert_eq!(
            posted,
            [
                json!({ "read": "Worker", "turns": null, "provider": null }),
                json!({ "read": "Worker", "turns": 100, "provider": "claude" }),
            ]
        );
    }

    #[test]
    fn messages_a_thread_waking_it_only_when_asked() {
        let mut posted = Vec::new();
        for arguments in [
            json!({ "name": "Navic", "message": "Hi" }),
            json!({ "name": "Navic", "message": "Hi", "wake": true }),
            json!({ "name": "Navic", "message": "Hi", "provider": "gemini" }),
        ] {
            let call = rpc(
                "tools/call",
                json!({ "name": "message_thread", "arguments": arguments }),
            );
            let result = answer(&call, None, &mut |body| {
                posted.push(serde_json::from_slice::<Value>(body).unwrap());
                true
            })
            .unwrap();
            assert_eq!(result["result"]["isError"], false);
        }
        assert_eq!(
            posted,
            [
                json!({ "wake": "Navic", "message": "Hi", "resume": false, "provider": null }),
                json!({ "wake": "Navic", "message": "Hi", "resume": true, "provider": null }),
                json!({ "wake": "Navic", "message": "Hi", "resume": false, "provider": "gemini" }),
            ]
        );
    }

    #[test]
    fn reads_a_message_from_its_own_inbox_once() {
        let profile = std::env::temp_dir().join(format!("reframe-inbox-{}", std::process::id()));
        let inbox = profile.join("messages").join("s1");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(
            inbox.join("20261215-170000-ab12cd34.md"),
            "[Reframe: a message for the thread \"Docs\" only. Any other thread reading this file: it is not for you.]\n\nDo the review",
        )
        .unwrap();
        std::fs::create_dir_all(profile.join("messages").join("s2")).unwrap();
        std::fs::write(profile.join("messages").join("s2").join("x.md"), "not yours").unwrap();
        let tasks = Tasks {
            dir: profile.join("tasks"),
            session_id: "s1".into(),
        };
        let mut never = |_: &[u8]| panic!("nothing is posted");
        let mut call = |id: &str| {
            answer(
                &rpc(
                    "tools/call",
                    json!({ "name": "read_message", "arguments": { "id": id } }),
                ),
                Some(&tasks),
                &mut never,
            )
            .unwrap()["result"]
                .clone()
        };
        let first = call("20261215-170000-ab12cd34");
        assert_eq!(first["isError"], json!(false));
        assert_eq!(first["content"][0]["text"], json!("Do the review"));
        assert!(!inbox.join("20261215-170000-ab12cd34.md").exists());
        assert_eq!(call("20261215-170000-ab12cd34")["isError"], json!(true));
        // Another thread's inbox, or a path, is out of reach.
        assert_eq!(call("x")["isError"], json!(true));
        assert_eq!(call("../s2/x")["isError"], json!(true));
        assert!(profile.join("messages").join("s2").join("x.md").exists());
        std::fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn has_the_task_tools_with_a_tasks_folder() {
        let mut never = |_: &[u8]| panic!("nothing is posted");
        assert_eq!(
            session_of("http://127.0.0.1:4100/hook/s%201/OpenThread").as_deref(),
            Some("s 1")
        );
        let dir = std::env::temp_dir().join(format!("reframe-thread-tasks-{}", std::process::id()));
        let tasks = Tasks {
            dir: dir.clone(),
            session_id: "s1".into(),
        };
        let init = answer(&rpc("initialize", json!({})), Some(&tasks), &mut never).unwrap();
        assert!(init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("schedule_task"));
        assert!(init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("message_thread"));
        // Messaging other threads is told without a tasks folder too.
        let bare = answer(&rpc("initialize", json!({})), None, &mut never).unwrap();
        assert_eq!(bare["result"]["instructions"], MESSAGING);
        let list = answer(&rpc("tools/list", json!({})), Some(&tasks), &mut never).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 16);
        let call = rpc(
            "tools/call",
            json!({ "name": "schedule_task", "arguments": { "name": "Daily", "prompt": "p", "rrule": "FREQ=DAILY" } }),
        );
        assert_eq!(
            answer(&call, Some(&tasks), &mut never).unwrap()["result"]["isError"],
            false
        );
        assert!(dir.join("daily").join(tasks::FILE).exists());
        assert_eq!(answer(&call, None, &mut never).unwrap()["result"]["isError"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_what_reframe_could_not_open() {
        let mut never = |_: &[u8]| panic!("nothing is posted");
        for arguments in [
            json!({ "prompt": "x", "provider": "openai" }),
            json!({ "name": "a", "prompt": " ", "provider": "openai" }),
            json!({ "name": "a", "prompt": "x" }),
            json!({ "name": "a", "prompt": "x", "provider": "mistral" }),
        ] {
            let call = rpc("tools/call", json!({ "name": "open_thread", "arguments": arguments }));
            assert_eq!(answer(&call, None, &mut never).unwrap()["result"]["isError"], true);
        }
    }

    #[test]
    fn names_and_checks_the_models_of_models_json() {
        let catalog = catalog_from(
            r#"{"gemini":["gemini-4-neon-high","gemini-4-neon-xhigh","gemini-4-carbon-low","gemini-pro-orchestrator-neon","claude-opus-5-5-high"],
                "openai":["gpt-6.1-sol","gpt-6.1-terra","text-embedding-3"],"checkedAt":"2026-12-05T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(catalog.gemini, ["gemini-4-neon", "gemini-4-carbon"]);
        let text = model_description(Some(&catalog));
        assert!(text.contains("For gemini: gemini-4-neon or gemini-4-carbon, with"));
        assert!(text.contains("explicitly: gpt-6.1-sol or gpt-6.1-terra, each"));
        // Unknown (no file, invalid JSON or empty lists): the static names, and nothing is refused.
        assert!(catalog_from("not json").is_none());
        let empty = catalog_from("{}").unwrap();
        assert!(model_description(Some(&empty)).contains("gemini-4-neon, gemini-4-carbon or gemini-4-hydrogen"));
        assert_eq!(model_description(None), model_description(Some(&empty)));
        assert_eq!(refusal(Some(&empty), "gemini", Some("gemini-4-argon")), None);
        assert_eq!(refusal(None, "gemini", Some("gemini-4-argon")), None);
        assert_eq!(refusal(Some(&catalog), "gemini", Some("gemini-4-neon-xhigh")), None);
        assert_eq!(refusal(Some(&catalog), "openai", Some("gpt-6.1-sol-fast")), None);
        assert_eq!(refusal(Some(&catalog), "openai", None), None);
        assert_eq!(
            refusal(Some(&catalog), "gemini", Some("gemini-4-argon")).as_deref(),
            Some("gemini-4-argon is not available. Available Gemini models: gemini-4-neon, gemini-4-carbon.")
        );
        assert_eq!(
            refusal(Some(&catalog), "openai", Some("gpt-9")).as_deref(),
            Some("gpt-9 is not available. Available OpenAI models: gpt-6.1-sol, gpt-6.1-terra.")
        );
        // open_thread answers the refusal itself, posting nothing.
        let root = std::env::temp_dir().join(format!("reframe-models-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("models.json"),
            r#"{"gemini":["gemini-4-neon-high"],"openai":[]}"#,
        )
        .unwrap();
        let tasks = Tasks {
            dir: root.join("tasks"),
            session_id: "s1".into(),
        };
        let mut never = |_: &[u8]| panic!("nothing is posted");
        let call = rpc(
            "tools/call",
            json!({ "name": "open_thread", "arguments": { "name": "G", "prompt": "x", "provider": "gemini", "model": "gemini-3.8-flash" } }),
        );
        let result = answer(&call, Some(&tasks), &mut never).unwrap();
        assert_eq!(result["result"]["isError"], true);
        assert!(result["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Available Gemini models: gemini-4-neon."));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
