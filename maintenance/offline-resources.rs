//! Synthetic MCP resources for the separate CI interview fixture (#386). Build-InterviewFixture.ps1 adds this module
//! to a disposable source export; no release contains it.
//!
//! The fixture binary is also its own stdio server. In a marked workspace the fixed operations below are decided here
//! and everything else is refused, so no approval window ever opens there. Elsewhere approval is unchanged.
use crate::Ui;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const MARKER: &str = "reframe synthetic resource fixture v1";
const SETUP: &str = "Enable MCP and hook commands for this session worker";
/// Each server has one fixed flag, so that one can fail beside a healthy one.
const SERVERS: [(&str, &str); 2] = [
    ("docs", "--fixture-resource-server"),
    ("peer", "--fixture-resource-peer"),
];
const DOCS: [&str; 6] = [
    "fixture:guide",
    "fixture:mixed",
    "fixture:report",
    "fixture:large",
    "fixture:temporary",
    "fixture:added",
];
const PEER: &str = "fixture:peer";
const TICK: Duration = Duration::from_millis(50);

const GUIDE: &str = "MAGNOLIA-59";
const MIXED: &str = "JUNIPER-31";
const ADDED: &str = "ROWAN-44";
const REPORT: &str = "CEDAR-17";
const LARGE_END: &str = "WILLOW-83";
const BLOB: &str = "AQIDBA==";
const SAVED_ID: &str = "fixture-saved-";

fn marked(root: &Path) -> bool {
    let path = root.join(".reframe-resource-fixture");
    path.symlink_metadata().is_ok_and(|meta| meta.is_file())
        && fs::read_to_string(path).is_ok_and(|text| text.trim_end() == MARKER)
}

fn control(root: &Path, name: &str) -> bool {
    root.join("fixture-control").join(name).exists()
}

/// One line in one write, so that both servers and the client can append to the same file.
fn record(root: &Path, mut row: Value) -> Result<(), String> {
    row["pid"] = json!(std::process::id());
    let path = root.join("fixture-observations.jsonl");
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.write_all(format!("{row}\n").as_bytes()).map_err(|e| e.to_string())
}

/// In place of `Ui::approve`.
pub(crate) fn approve(root: &Path, name: &str, input: &Value, ui: &mut dyn Ui) -> bool {
    if !marked(root) {
        return ui.approve(name, input);
    }
    let kind = operation(root, name, input);
    let allowed =
        ui.interactive() && ui.interviews_allowed() && kind.is_some_and(|kind| !control(root, &format!("deny-{kind}")));
    let mut row = json!({"event":"decision","kind":kind.unwrap_or("other"),"allowed":allowed});
    if matches!(kind, Some("list" | "templates" | "read")) {
        row["input"] = input.clone();
    }
    record(root, row).is_ok() && allowed
}

/// The kind of one permitted operation. None for anything else, whatever it is.
fn operation(root: &Path, name: &str, input: &Value) -> Option<&'static str> {
    let fields = input.as_object()?;
    let only = |keys: &[&str]| fields.keys().all(|key| keys.contains(&key.as_str()));
    let server = |value: &Value| SERVERS.iter().any(|(name, _)| value == name);
    let scope = || {
        only(&["server", "servers"])
            && fields.get("server").is_none_or(server)
            && fields
                .get("servers")
                .is_none_or(|list| list.as_array().is_some_and(|list| list.iter().all(server)))
    };
    match name {
        SETUP => setup(root, input).then_some("setup"),
        "ListMcpResourcesTool" => scope().then_some("list"),
        "ListMcpResourceTemplatesTool" => scope().then_some("templates"),
        "ReadMcpResourceTool" => {
            let uri = input["uri"].as_str()?;
            let known = input["server"] == "docs" && DOCS.contains(&uri) || input["server"] == "peer" && uri == PEER;
            (only(&["server", "uri"]) && known).then_some("read")
        }
        "Read" => (only(&["file_path"]) && saved(input["file_path"].as_str()?)).then_some("saved"),
        _ => None,
    }
}

/// `mcp-result:<uuid>` with an optional `#byte=<offset>`. Never a path.
fn saved(token: &str) -> bool {
    let Some(rest) = token.strip_prefix("mcp-result:") else {
        return false;
    };
    let (id, offset) = rest.split_once("#byte=").unwrap_or((rest, "0"));
    uuid::Uuid::parse_str(id).is_ok_and(|known| known.to_string() == id) && offset.parse::<u64>().is_ok()
}

/// Exactly the two fixture servers of this executable, from the one setup file of this workspace.
fn setup(root: &Path, input: &Value) -> bool {
    let check = || -> Option<bool> {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        let file = format!("fixture-{}.json", exe.file_stem()?.to_str()?);
        let source = root.join(file).canonicalize().ok()?;
        let configured = &input["configuration"]["mcpServers"];
        let mut servers = json!({});
        for (name, flag) in SERVERS {
            let command = configured[name]["command"].as_str()?;
            if Path::new(command).canonicalize().ok()? != exe {
                return Some(false);
            }
            servers[name] = json!({"command":command,"args":[flag]});
        }
        Some(*input == json!({"sources":[source],"configuration":{"mcpServers":servers}}))
    };
    check().unwrap_or(false)
}

/// Runs a fixture server and ends the process if the only argument is one of the two flags.
pub(crate) fn serve() {
    let mut args = std::env::args_os().skip(1);
    let (Some(flag), None) = (args.next(), args.next()) else {
        return;
    };
    let Some((name, _)) = SERVERS.into_iter().find(|(_, known)| flag.to_str() == Some(*known)) else {
        return;
    };
    let result = Server::open(name).and_then(|server| server.run());
    std::process::exit(if result.is_ok() { 0 } else { 2 });
}

#[derive(Clone)]
struct Server {
    name: &'static str,
    root: PathBuf,
    /// Whether the changed list is in force. Held while a message is written.
    changed: Arc<Mutex<bool>>,
}

impl Server {
    fn open(name: &'static str) -> Result<Self, String> {
        let root = std::env::current_dir().map_err(|e| e.to_string())?;
        if !marked(&root) {
            return Err("Not a fixture workspace".into());
        }
        let changed = Arc::new(Mutex::new(control(&root, "changed")));
        Ok(Self { name, root, changed })
    }

    fn note(&self, event: &str, mut row: Value) -> Result<(), String> {
        row["event"] = json!(event);
        row["server"] = json!(self.name);
        record(&self.root, row)
    }

    fn write(message: &Value) -> Result<(), String> {
        let mut out = std::io::stdout().lock();
        out.write_all(format!("{message}\n").as_bytes())
            .and_then(|()| out.flush())
            .map_err(|e| e.to_string())
    }

    fn run(&self) -> Result<(), String> {
        for line in std::io::stdin().lock().lines() {
            let line = line.map_err(|e| e.to_string())?;
            let request: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
            let method = request["method"].as_str().ok_or("Missing method")?;
            let params = &request["params"];
            let row = json!({"method":method,"uri":params["uri"],"cursor":params["cursor"]});
            self.note("request", row)?;
            if method == "notifications/initialized" && self.name == "docs" {
                let server = self.clone();
                std::thread::spawn(move || server.watch());
            }
            if request.get("id").is_none() {
                continue;
            }
            self.stall(method)?;
            let mut reply = json!({"jsonrpc":"2.0","id":request["id"]});
            // Held until the reply is written, so that a list and the notice of its change stay in order.
            let changed = self.changed.lock().unwrap_or_else(PoisonError::into_inner);
            match self.answer(method, params, *changed) {
                Ok(result) => reply["result"] = result,
                Err((code, message)) => reply["error"] = json!({"code":code,"message":message}),
            }
            Self::write(&reply)?;
        }
        Ok(())
    }

    /// Announces each change of the control file once. The row follows the announcement.
    fn watch(&self) {
        loop {
            std::thread::sleep(TICK);
            let now = control(&self.root, "changed");
            let mut changed = self.changed.lock().unwrap_or_else(PoisonError::into_inner);
            if now == *changed {
                continue;
            }
            *changed = now;
            let message = json!({"jsonrpc":"2.0","method":"notifications/resources/list_changed"});
            let sent = Self::write(&message).and_then(|()| self.note("list_changed", json!({"changed":now})));
            if sent.is_err() {
                std::process::exit(2);
            }
        }
    }

    /// Holds one request while its control file exists. The client ends this process when it cancels.
    fn stall(&self, method: &str) -> Result<(), String> {
        let name = match method {
            "resources/list" => "stall-list",
            "resources/read" => "stall-read",
            _ => return Ok(()),
        };
        if self.name != "docs" || !control(&self.root, name) {
            return Ok(());
        }
        self.note("stalled", json!({"method":method}))?;
        while control(&self.root, name) {
            std::thread::sleep(TICK);
        }
        self.note("resumed", json!({"method":method}))
    }

    fn answer(&self, method: &str, params: &Value, changed: bool) -> Result<Value, (i64, &'static str)> {
        let docs = self.name == "docs";
        match method {
            "initialize" => Ok(
                json!({"protocolVersion":"2025-03-26","capabilities":{"resources":{"listChanged":true}},
                "serverInfo":{"name":format!("fixture-{}", self.name),"version":"1"}}),
            ),
            "ping" => Ok(json!({})),
            "resources/list" if !docs => {
                if control(&self.root, "peer-fail") {
                    return Err((-32001, "Fixture listing unavailable"));
                }
                Ok(json!({"resources":[row(PEER, "text/plain")]}))
            }
            "resources/list" => match params.get("cursor").map(|cursor| cursor == "2") {
                None => {
                    Ok(json!({"resources":[row(DOCS[0], "text/plain"), row(DOCS[1], "text/plain")],"nextCursor":"2"}))
                }
                Some(true) => {
                    let last = if changed { DOCS[5] } else { DOCS[4] };
                    Ok(
                        json!({"resources":[row(DOCS[2], "text/plain"), row(DOCS[3], "text/plain"), row(last, "text/plain")]}),
                    )
                }
                Some(false) => Err((-32602, "Unknown cursor")),
            },
            "resources/templates/list" if docs => {
                Ok(json!({"resourceTemplates":[{"name":"Fixture by name","uriTemplate":"fixture:{name}"}]}))
            }
            "resources/templates/list" => Ok(json!({"resourceTemplates":[]})),
            "resources/read" => {
                let uri = params["uri"].as_str().unwrap_or_default();
                contents(docs, uri, changed).ok_or((-32002, "Resource not found"))
            }
            _ => Err((-32601, "Method not found")),
        }
    }
}

fn row(uri: &str, mime: &str) -> Value {
    let name = uri.trim_start_matches("fixture:");
    json!({"uri":uri,"name":name,"description":format!("Synthetic {name}"),"mimeType":mime})
}

fn contents(docs: bool, uri: &str, changed: bool) -> Option<Value> {
    let text = |text: String| json!({"uri":uri,"mimeType":"text/plain","text":text});
    let blob = |mime: &str, data: String| json!({"uri":uri,"mimeType":mime,"blob":data});
    let parts = match uri {
        "fixture:peer" if !docs => vec![text("Synthetic peer text.".into())],
        _ if !docs => return None,
        "fixture:guide" => vec![text(format!("Synthetic guide {GUIDE}."))],
        "fixture:mixed" => vec![
            text(format!("Synthetic mixed {MIXED}.")),
            blob("application/octet-stream", BLOB.into()),
        ],
        "fixture:report" => vec![blob(
            "text/plain",
            STANDARD.encode(format!("Synthetic report {REPORT}.\n")),
        )],
        // Above the 50,000 characters that stay inline, and more than one page of a saved Read.
        "fixture:large" => vec![text(format!("{}{LARGE_END}", "synthetic ".repeat(6000)))],
        "fixture:temporary" if !changed => vec![text("Synthetic temporary text.".into())],
        "fixture:added" if changed => vec![text(format!("Synthetic added {ADDED}."))],
        _ => return None,
    };
    Some(json!({"contents":parts}))
}

fn call(token: &str) -> Value {
    let id = format!("{SAVED_ID}{}", uuid::Uuid::new_v4());
    json!({"role":"assistant","content":[{"type":"tool_use","id":id,"name":"Read","input":{"file_path":token}}],"stop_reason":"tool_use"})
}

fn say(text: String) -> Value {
    json!({"role":"assistant","content":[{"type":"text","text":text}],"stop_reason":"end_turn"})
}

/// The model's reply to the two resource prompts and to a saved Read. It names what arrived, never its content.
/// None for every other message, which offline.rs answers as before.
pub(crate) fn reply(last: &Value) -> Option<Value> {
    let yes = |found: bool| if found { "yes" } else { "no" };
    if let Some(result) = last["content"].as_array().and_then(|blocks| {
        let own = |block: &&Value| block["tool_use_id"].as_str().is_some_and(|id| id.starts_with(SAVED_ID));
        blocks.iter().find(own)
    }) {
        let text = result["content"].to_string();
        let failed = result["is_error"] == true;
        let next = text
            .split_once("continue with Read file_path=")
            .and_then(|(_, rest)| rest.split_once(". Exact text"))
            .map(|(token, _)| token);
        if let Some(token) = next.filter(|token| !failed && saved(token)) {
            return Some(call(token));
        }
        return Some(say(format!(
            "Fixture saved read: report={} large-end={} error={}",
            yes(text.contains(REPORT)),
            yes(text.contains(LARGE_END)),
            yes(failed)
        )));
    }
    let content = &last["content"];
    let prompt = content.as_str().or_else(|| content[0]["text"].as_str())?;
    if let Some(token) = prompt.strip_prefix("fixture saved ") {
        return Some(call(token.trim()));
    }
    if !prompt.starts_with("fixture resources") {
        return None;
    }
    // Only the attachment itself counts, not what the user typed.
    let attached = content
        .as_array()
        .into_iter()
        .flatten()
        .skip(1)
        .filter_map(|block| block["text"].as_str())
        .collect::<String>();
    Some(say(format!(
        "Fixture resources: guide={} mixed={} added={} binary-named={} binary-data={} not-attached={}",
        yes(attached.contains(GUIDE)),
        yes(attached.contains(MIXED)),
        yes(attached.contains(ADDED)),
        yes(attached.contains("[Binary content: application/octet-stream]")),
        yes(last.to_string().contains(BLOB)),
        attached.matches(" was NOT attached: ").count()
    )))
}
