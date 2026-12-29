//! `/mcp` for both clients. `Lifecycle` handles `prepare` and `discard`, which exist only outside a turn; the rest
//! runs in a session through the same approval as the model's calls.
use super::{manual, suggest::line};
use crate::{Session, Ui};
use serde_json::{json, Value};

pub(crate) const FOREGROUND_ONLY: &str = "MCP preparation requires your own input in an idle, interactive client";
/// The host refuses a larger local result.
const DISPLAY: usize = 60 * 1024;
const HELP: &str = "MCP resources:
  /mcp prepare             Start the configured servers and list their resources, each after your approval. Then type @ to choose a resource for your next message.
  /mcp prepare reconnect   The same, and always with a new start of the servers
  /mcp discard             Release a preparation without using it
  /mcp status              Servers, what they offer and whether it is loaded
  /mcp list [server]       List resources
  /mcp templates [server]  List URI templates
  /mcp read <server> <uri> Read one resource by its complete URI
A preparation serves your next message or command, except /mcp status, /mcp help and /jobs, then it is released and its servers stop. Using a server again needs your approval of the setup. Messages from tasks and other threads wait meanwhile and cannot use it.
@server:uri in a message attaches the text of that resource after your approval. It must be in the current list. Use /mcp read for binary content.";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command<'a> {
    Prepare { reconnect: bool },
    Discard,
    Status,
    Help,
    List(Option<&'a str>),
    Templates(Option<&'a str>),
    Read(&'a str, &'a str),
    Unknown,
}

impl<'a> Command<'a> {
    /// None if the prompt is not an `/mcp` command.
    pub(crate) fn of(prompt: &'a str) -> Option<Self> {
        let rest = prompt.trim().strip_prefix("/mcp")?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let split = |text: &'a str| match text.trim().split_once(char::is_whitespace) {
            Some((first, rest)) => (first, rest.trim()),
            None => (text.trim(), ""),
        };
        let (verb, args) = split(rest);
        let (first, second) = split(args);
        let server = (!first.is_empty()).then_some(first);
        Some(match (verb, first, second) {
            ("" | "status", "", _) => Self::Status,
            ("help", "", _) => Self::Help,
            ("prepare", "", _) => Self::Prepare { reconnect: false },
            ("prepare", "reconnect", "") => Self::Prepare { reconnect: true },
            ("discard" | "cancel", "", _) => Self::Discard,
            ("list", _, "") => Self::List(server),
            ("templates", _, "") => Self::Templates(server),
            ("read", server, uri) if !uri.is_empty() => Self::Read(server, uri),
            _ => Self::Unknown,
        })
    }

    /// Only shows what is known, so it leaves a preparation for the next message.
    pub(crate) fn is_passive(&self) -> bool {
        matches!(self, Self::Status | Self::Help | Self::Unknown)
    }
}

/// One line for each server of `Session::resource_status`.
fn servers(status: &Value) -> String {
    let word = |value: &Value| value.as_str().unwrap_or("unknown").replace('_', " ");
    let list = |list: &Value| {
        let mut text = match list["state"].as_str() {
            Some("not_advertised") => "none offered".to_owned(),
            _ => word(&list["state"]),
        };
        if let Some(count) = list["count"].as_u64() {
            text.push_str(&format!(" ({count})"));
        }
        if let Some(error) = list["lastError"].as_str() {
            text.push_str(&format!(", last error: {error}"));
        }
        text
    };
    let mut out = format!("MCP startup: {}", word(&status["startup"]));
    let rows = status["servers"].as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.is_empty() {
        out.push_str("\nNo MCP servers");
    }
    for row in rows {
        let choose = |flag: &Value, yes, no| if *flag == true { yes } else { no };
        out.push_str(&format!(
            "\n{}: {}; tools {}; resources {}; templates {}; prompts {}",
            row["server"].as_str().unwrap_or("unknown"),
            choose(&row["connected"], "connected", "disconnected"),
            list(&row["tools"]),
            list(&row["resources"]),
            list(&row["templates"]),
            choose(&row["capabilities"]["prompts"], "offered", "none offered"),
        ));
    }
    out
}

/// Printable text within the limit of the host. Says so if it is not everything.
fn display(text: &str) -> String {
    let mut out = String::new();
    for row in text.split('\n') {
        let row = line(&row.replace('\t', "    "));
        if out.len() + row.len() > DISPLAY {
            let mut end = DISPLAY - out.len();
            while !row.is_char_boundary(end) {
                end -= 1;
            }
            out.push_str(&row[..end]);
            out.push_str("\n[Display shortened. The result itself is complete.]");
            return out;
        }
        out.push_str(&row);
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out
}

impl Session {
    /// None if the prompt is not an `/mcp` command. Never reaches the model.
    pub(crate) fn resource_control(&mut self, prompt: &str, ui: &mut dyn Ui) -> Option<Result<(), String>> {
        let command = Command::of(prompt)?;
        Some(self.run_resource_command(command, ui))
    }

    fn run_resource_command(&mut self, command: Command, ui: &mut dyn Ui) -> Result<(), String> {
        let server = |server: Option<&str>| server.map_or(json!({}), |server| json!({ "server": server }));
        let (name, input) = match command {
            Command::Status => {
                // Takes in what the servers already announced, without asking them anything.
                let problem = self.resource_generation().err().unwrap_or_default();
                let prepared = self.preparation();
                let prepared = prepared["text"].as_str().unwrap_or_default();
                let servers = servers(&self.resource_status());
                return ui.local(&display(&format!("{prepared}\n{servers}\n{problem}")));
            }
            Command::Help => return ui.local(HELP),
            Command::Unknown => return ui.local(&format!("Unknown or incomplete /mcp command.\n{HELP}")),
            Command::Prepare { .. } | Command::Discard => return Err(FOREGROUND_ONLY.into()),
            Command::List(name) => ("ListMcpResourcesTool", server(name)),
            Command::Templates(name) => ("ListMcpResourceTemplatesTool", server(name)),
            Command::Read(server, uri) => ("ReadMcpResourceTool", json!({ "server": server, "uri": uri })),
        };
        if !manual(ui) {
            return Err("This /mcp command requires your approval in an interactive client".into());
        }
        let result = self.invoke_resource(name, &input, ui)?;
        ui.local(&display(result["display"].as_str().unwrap_or("No result text")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_exact_and_only_status_and_help_keep_a_preparation() {
        for (prompt, expected) in [
            ("/mcp", Some(Command::Status)),
            (" /mcp  prepare ", Some(Command::Prepare { reconnect: false })),
            ("/mcp prepare reconnect", Some(Command::Prepare { reconnect: true })),
            ("/mcp prepare docs", Some(Command::Unknown)),
            ("/mcp cancel", Some(Command::Discard)),
            ("/mcp list", Some(Command::List(None))),
            ("/mcp templates docs", Some(Command::Templates(Some("docs")))),
            ("/mcp read docs x:a b", Some(Command::Read("docs", "x:a b"))),
            ("/mcp read docs", Some(Command::Unknown)),
            ("/mcpx prepare", None),
            ("say /mcp prepare", None),
        ] {
            assert_eq!(Command::of(prompt), expected, "{prompt}");
        }
        assert!(!Command::List(None).is_passive());
        assert!(!Command::Read("a", "b").is_passive());
    }

    #[test]
    fn a_long_result_is_shown_as_shortened_and_cannot_move_the_cursor() {
        assert_eq!(display("a\u{1b}[2J\n\tb\n"), "a[2J\n    b");
        let long = display(&"é".repeat(DISPLAY));
        assert!(long.len() < 64 * 1024 && long.contains("Display shortened"));
    }

    #[test]
    fn status_names_lost_and_unloaded_servers_in_words() {
        let status = json!({"startup":"ready","servers":[
            {"server":"docs","connected":true,"capabilities":{"prompts":true},"tools":{"state":"not_advertised"},
             "resources":{"state":"loaded","count":2},"templates":{"state":"not_loaded"}},
            {"server":"gone","connected":false,"capabilities":{"prompts":false},"tools":{"state":"disconnected"},
             "resources":{"state":"disconnected","lastError":"timeout"},"templates":{"state":"disconnected"}}]});
        assert_eq!(
            servers(&status),
            "MCP startup: ready\ndocs: connected; tools none offered; resources loaded (2); templates not loaded; prompts offered\ngone: disconnected; tools disconnected; resources disconnected, last error: timeout; templates disconnected; prompts none offered"
        );
        assert_eq!(
            servers(&json!({"startup":"ready","servers":[]})),
            "MCP startup: ready\nNo MCP servers"
        );
    }
}
