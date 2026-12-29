//! `/mcp status` in words, for running servers and for those that were released (#386 R14).
use super::{reason, suggest::line};
use crate::{permissions::Policy, settings, Session};
use serde_json::Value;
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

const RELEASED: &str = "No MCP resources prepared. /mcp prepare\nMCP servers are not running. The next command or message that needs one asks for the setup first.";

/// States and counts of the servers of one session, kept after their release. Never rows, commands, settings or text
/// of a server.
pub(crate) struct Outcome {
    transcript: PathBuf,
    /// Of the settings the servers were started with. Another configuration makes the rest meaningless.
    settings: u64,
    servers: Vec<Value>,
}

fn fingerprint(config: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    config.to_string().hash(&mut hasher);
    hasher.finish()
}

impl Outcome {
    /// Taken before the release, because a server without its connection no longer has counts.
    pub(super) fn of(session: &Session) -> Option<Self> {
        let (_, _, config) = session.plugins.settings_origin.as_ref()?;
        let mut servers = session.resource_status()["servers"].as_array()?.clone();
        for fields in servers.iter_mut().filter_map(Value::as_object_mut) {
            // May name a path. The fixed label beside it stays.
            fields.remove("startupError");
            fields.insert("lastKnown".into(), true.into());
        }
        (!servers.is_empty()).then(|| Self {
            transcript: session.transcript.clone(),
            settings: fingerprint(config),
            servers,
        })
    }

    pub(crate) fn belongs_to(&self, transcript: &Path) -> bool {
        std::path::absolute(transcript).is_ok_and(|path| path == self.transcript)
    }
}

/// The status while no server runs. Reads the settings, but asks and starts nothing.
pub(crate) fn released_status(root: &Path, config: Option<&Path>, last: Option<&Outcome>) -> String {
    let mut out = RELEASED.to_owned();
    let loaded = settings::home().and_then(|home| settings::Snapshot::load(root, &home, config));
    let checked = loaded.and_then(|now| Ok((Policy::parse(&now.config)?, now.config)));
    let (policy, config) = match checked {
        Ok(checked) => checked,
        Err(error) => return format!("{out}\nThe settings cannot be used: {}", reason(&error)),
    };
    let known = last.filter(|last| last.settings == fingerprint(&config));
    if last.is_some() && known.is_none() {
        out.push_str("\nThe settings changed since the servers ran, so their last results are not shown.");
    }
    let configured = config["mcpServers"].as_object();
    let Some(configured) = configured.filter(|servers| !servers.is_empty()) else {
        out.push_str("\nNo MCP servers");
        return out;
    };
    for name in configured.keys() {
        let row = known.and_then(|known| known.servers.iter().find(|row| row["server"] == **name));
        out.push('\n');
        out.push_str(&match row {
            _ if policy.server_denied(name) => format!("{}: denied by policy", line(name)),
            Some(row) => server(row),
            None => format!("{}: not started", line(name)),
        });
    }
    out
}

fn word(value: &Value) -> String {
    line(&value.as_str().unwrap_or("unknown").replace('_', " "))
}

fn list(list: &Value) -> String {
    let mut text = match list["state"].as_str() {
        Some("not_advertised") => "none offered".to_owned(),
        _ => word(&list["state"]),
    };
    if let Some(count) = list["count"].as_u64() {
        text.push_str(&format!(" ({count})"));
    }
    if list["lastError"].is_string() {
        text.push_str(&format!(", last error: {}", word(&list["lastError"])));
    }
    text
}

fn server(row: &Value) -> String {
    let name = line(row["server"].as_str().unwrap_or("unknown"));
    let last = if row["lastKnown"] == true {
        "disconnected; last known: "
    } else {
        ""
    };
    // It never said what it offers, so nothing may look like "none offered".
    if row["capabilities"]["tools"].is_null() {
        let mut why = word(&row["tools"]["lastError"]);
        if let Some(error) = row["startupError"].as_str() {
            why.push_str(&format!(": {}", reason(error)));
        }
        return format!(
            "{name}: {last}did not start ({why}); tools unknown; resources unknown; templates unknown; prompts unknown"
        );
    }
    let state = match (last, &row["connected"]) {
        ("", Value::Bool(true)) => "connected; ",
        ("", _) => "disconnected; ",
        (last, _) => last,
    };
    let prompts = match row["capabilities"]["prompts"].as_bool() {
        Some(true) => "offered",
        Some(false) => "none offered",
        None => "unknown",
    };
    format!(
        "{name}: {state}tools {}; resources {}; templates {}; prompts {prompts}",
        list(&row["tools"]),
        list(&row["resources"]),
        list(&row["templates"]),
    )
}

/// One line for the startup and one for each server of `Session::resource_status`.
pub(super) fn servers(status: &Value) -> String {
    let rows = status["servers"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut out = format!("MCP startup: {}", word(&status["startup"]));
    let failed = rows.iter().filter(|row| row["startupError"].is_string()).count();
    if failed > 0 {
        out.push_str(&format!(
            "; {failed} of {} servers did not start. /mcp prepare reconnect starts all of them again",
            rows.len()
        ));
    }
    if rows.is_empty() {
        out.push_str("\nNo MCP servers");
    }
    for row in rows {
        out.push('\n');
        out.push_str(&server(row));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_names_lost_and_unloaded_servers_in_words() {
        let status = json!({"startup":"ready","servers":[
            {"server":"docs","connected":true,"capabilities":{"tools":false,"prompts":true},
             "tools":{"state":"not_advertised"},
             "resources":{"state":"loaded","count":2},"templates":{"state":"not_loaded"}},
            {"server":"gone","connected":false,"capabilities":{"tools":true,"prompts":false},
             "tools":{"state":"disconnected"},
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

    #[test]
    fn a_server_that_never_started_offers_nothing_known_and_its_error_cannot_move_the_cursor() {
        let unknown = json!({"state":"error","lastError":"not_started"});
        let status = json!({"startup":"incomplete","servers":[
            {"server":"bad","connected":false,"startupError":"missing\u{1b}[2J\nfile",
             "capabilities":{"tools":null,"resources":null,"prompts":null},
             "tools":unknown,"resources":unknown,"templates":unknown},
            {"server":"odd","connected":true,"capabilities":{"tools":true,"prompts":null},
             "tools":{"state":"loaded","count":1},"resources":{"state":"empty","count":0},
             "templates":{"state":"empty","count":0}}]});
        assert_eq!(
            servers(&status),
            "MCP startup: incomplete; 1 of 2 servers did not start. /mcp prepare reconnect starts all of them again\nbad: did not start (not started: missing[2J file); tools unknown; resources unknown; templates unknown; prompts unknown\nodd: connected; tools loaded (1); resources empty (0); templates empty (0); prompts unknown"
        );
    }
}
