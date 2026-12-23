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
                // A cancelled request is not answered (MCP) and its verdict stays new. The cancel is checked under the
                // output's lock, and the receipt is written only once the answer is out, still under the lock (a next
                // call waits for it): an answer that did not go out leaves the verdict new (given again, not lost).
                let (result, receipt) = match result {
                    Ok((text, receipt)) => (text_result(false, &text), receipt),
                    Err(text) => (text_result(true, &text), None),
                };
                {
                    let mut out = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let written = !flag.load(Ordering::Relaxed)
                        && writeln!(out, "{}", json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                            .and_then(|_| out.flush())
                            .is_ok();
                    if let (true, Some(receipt)) = (written, receipt) {
                        if let Err(e) = crate::audit::mark_read(&tasks, &receipt) {
                            eprintln!("reframe thread tools: a verdict given could not be marked read ({e}); a next wait gives it again");
                        }
                    }
                }
                waiting
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id.to_string());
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
            threads have that name, those you work with get it (listed under you, or the one you are listed under), else all of them (only the running ones if any runs), unless provider picks one. \
            If no thread has that name, Reframe tells you in a message.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "The name of the thread, as Reframe shows it." },
                "message": { "type": "string", "description": "What it should do or know: stand-alone, as it does not know why you write." },
                "wake": { "type": "boolean", "description": "Resume the thread now if it has ended. False by default: it gets the message when it next starts." },
                "provider": { "type": "string", "enum": ["openai", "claude", "gemini"], "description": "Only the thread of that name running on these models, when several share the name." },
                "expect_report": { "type": "boolean", "description": "Whether you expect it to answer you with message_thread. true for a thread not listed under you: if it stops without answering, Reframe tells you. Threads listed under you in the sidebar (those you opened, unless the user dragged them elsewhere, and those the user dragged under you) are followed by default (their last turn comes to you); false for a message that needs no answer." },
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
    let mut request = json!({ "wake": name, "message": message, "resume": resume, "provider": provider });
    // Only when given: without it an opener awaits its subthread's report, others nothing.
    if let Some(expect) = arguments.get("expect_report").and_then(Value::as_bool) {
        request["expect_report"] = json!(expect);
    }
    if !post(request.to_string().as_bytes()) {
        return text_result(true, "Reframe's host did not take the request (is Reframe running?).");
    }
    text_result(
        false,
        &format!(
            "Reframe was asked to give the thread \"{name}\" your message. A running thread gets it now; {} If no \
             thread has that name, a message tells you; if several have it, those you work with get it, else all of them, unless provider says \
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
            Code already trusts (a thread works or worked there). A thread not listed under you (those you opened, unless the \
            user dragged them elsewhere) moves only after the user agrees in Reframe's window. A message tells you the outcome, with its new transcript's path.",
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
        "description": "Rename another Reframe thread (Claude, ChatGPT or Gemini), for example one you opened whose name             no longer fits its work. Reframe's list and tile show the new name, message_thread and close_thread reach it             by it, and a running Claude Code is told it with /rename once it is idle. A thread not listed under you is             renamed only after the user agrees in Reframe's window. A message tells you the outcome.",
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
        "description": "Set, change or clear the goal of a Reframe thread listed under you (one you opened, unless the user dragged it elsewhere, or one the user dragged under you; the manager thread: any): the \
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
        "description": "Change the model or reasoning effort of a Reframe thread listed under you (or the manager thread for             any), for example a reviewer opened at the wrong effort. Give model, reasoning_effort or both; the same             names as open_thread's. The thread keeps its conversation: a running Claude or ChatGPT thread is given             /model and /effort once it is idle; a running Gemini thread (its effort is part of agy's model id) is             restarted on the new model once it is idle and resumes its conversation; a thread not running starts with             it next time. list_threads shows each thread's model and effort. A message tells you the outcome.",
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
mod tests;
