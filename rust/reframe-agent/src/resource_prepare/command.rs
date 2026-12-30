//! `/mcp` for both clients. `Lifecycle` handles `prepare` and `discard`, which exist only outside a turn, and answers
//! passive commands while no server runs; the rest runs in a session through the same approval as the model's calls.
use super::{manual, status, suggest::line, LIST, READ};
use crate::{Session, Ui};
use serde_json::json;

pub(crate) const FOREGROUND_ONLY: &str = "MCP preparation requires your own input in an idle, interactive client";
pub(crate) const APPROVAL_NEEDED: &str = "This /mcp command requires your approval in an interactive client";
/// The host refuses a larger local result.
pub(super) const DISPLAY: usize = 60 * 1024;
const HELP: &str = "MCP resources:
  /mcp prepare             Start the configured servers and list their resources, each after your approval. Then type @ to choose a resource for your next message.
  /mcp prepare reconnect   The same, and always with a new start of the servers
  /mcp discard             Release a preparation without using it
  /mcp status              Servers, what they offer and whether it is loaded. After their release, what was last known
  /mcp list [server]       List resources
  /mcp templates [server]  List URI templates
  /mcp read <server> <uri> Read one resource by its complete URI
If a connected server fails during list or templates, you are asked whether to retry only that one, on the same connection and before the servers are released. Each retry needs the usual approval. Nothing is retried or restarted without asking.
A preparation serves your next message or command, except /mcp status, /mcp help and /jobs, then it is released and its servers stop. It also ends when you change the model or effort, the settings or the instruction files. Without a preparation, list, templates and read start the servers and release them when they end. Using a server again needs your approval of the setup. Messages from tasks and other threads wait meanwhile and cannot use it.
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

    /// Only shows what is known, so it needs no session and leaves a preparation for the next message.
    pub(crate) fn is_passive(&self) -> bool {
        matches!(self, Self::Status | Self::Help | Self::Unknown)
    }

    /// For `Help`, and for `Unknown` with a first line that says so.
    pub(crate) fn usage(&self) -> String {
        match self {
            Self::Help => HELP.to_owned(),
            _ => format!("Unknown or incomplete /mcp command.\n{HELP}"),
        }
    }
}

/// Printable text of at most `limit` bytes and a note, if it is not everything.
pub(super) fn display(text: &str, limit: usize) -> String {
    let mut out = String::new();
    for row in text.split('\n') {
        let row = line(&row.replace('\t', "    "));
        let room = limit.saturating_sub(out.len());
        if row.len() > room {
            out.push_str(&row[..row.floor_char_boundary(room)]);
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
        let (helper, server) = match command {
            Command::Status => {
                // Takes in what the servers already announced, without asking them anything.
                let problem = self.resource_generation().err().unwrap_or_default();
                let prepared = self.preparation();
                let prepared = prepared["text"].as_str().unwrap_or_default();
                let servers = status::servers(&self.resource_status());
                return ui.local(&display(&format!("{prepared}\n{servers}\n{problem}"), DISPLAY));
            }
            Command::Help | Command::Unknown => return ui.local(&command.usage()),
            Command::Prepare { .. } | Command::Discard => return Err(FOREGROUND_ONLY.into()),
            Command::List(server) => (LIST, server),
            Command::Templates(server) => ("ListMcpResourceTemplatesTool", server),
            Command::Read(server, _) => (READ, Some(server)),
        };
        if !manual(ui) {
            return Err(APPROVAL_NEEDED.into());
        }
        let text = if let Command::Read(server, uri) = command {
            let result = self.invoke_resource(helper, &json!({ "server": server, "uri": uri }), ui)?;
            display(result["display"].as_str().unwrap_or("No result text"), DISPLAY)
        } else {
            self.list_and_retry(helper, server, ui)?
        };
        ui.local(&text)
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
        assert_eq!(display("a\u{1b}[2J\n\tb\n", DISPLAY), "a[2J\n    b");
        let long = display(&"é".repeat(DISPLAY), DISPLAY);
        assert!(long.len() < 64 * 1024 && long.contains("Display shortened"));
        // The first row fills the room exactly, so its line end is already beyond it.
        let full = display("abcd\nef", 4);
        assert!(full.starts_with("abcd\n") && !full.contains("ef"), "{full}");
    }
}
