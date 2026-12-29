//! `/mcp list` and `/mcp templates`, with a retry of only the failed servers while their connections still exist
//! (#386 R5). OpenClaude 2fb88b8 src/services/mcp/resourceTemplates.test.ts expects such a retry to reach no other
//! server and to restart none.
use super::{command::display, command::DISPLAY, reason, LIST};
use crate::{Session, Ui};
use serde_json::json;
use std::sync::atomic::Ordering;

pub(super) const RETRY: &str = "Retry the failed MCP servers on their current connections";
/// Every round is asked for. This only ends an embedding that accepts everything.
const ROUNDS: usize = 5;

/// A connected server and the label of its last error.
type Failed = (String, String);

/// Sections share the room, and what a short one leaves goes to those after it. Each starts with its own notes on
/// coverage and saved results, so shortening never hides those.
fn layout(sections: &[(String, String)]) -> String {
    let mut out = String::new();
    for (index, (title, text)) in sections.iter().enumerate() {
        let room = DISPLAY.saturating_sub(out.len()) / (sections.len() - index);
        let text = display(text, room.saturating_sub(title.len() + 2));
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{title}\n{text}"));
    }
    out
}

impl Session {
    /// Servers whose last listing of this kind failed although they are still connected.
    fn failed_live(&self, helper: &str) -> Vec<Failed> {
        let kind = if helper == LIST { "resources" } else { "templates" };
        let status = self.resource_status();
        let rows = status["servers"].as_array().into_iter().flatten();
        rows.filter(|row| row["connected"] == true)
            .filter_map(|row| Some((row["server"].as_str()?, row[kind]["lastError"].as_str()?)))
            .filter(|(server, _)| self.resource_server_allowed(server, helper))
            .map(|(server, label)| (server.to_owned(), label.to_owned()))
            .collect()
    }

    /// The failure of a listing of one server, if the server itself failed and is still connected. A refusal, a
    /// changed connection or a failed hook is no reason to offer a retry, but may stand beside an older failure.
    fn server_failure(&self, helper: &str, server: &str, error: &str) -> Option<Failed> {
        let mut failed = self.failed_live(helper).into_iter();
        failed.find(|(name, label)| name == server && error.starts_with(&format!("MCP server \"{name}\" ({label})")))
    }

    /// One listing with its own hooks and approval.
    fn list_once(&mut self, helper: &str, server: Option<&str>, ui: &mut dyn Ui) -> Result<String, String> {
        let input = server.map_or(json!({}), |server| json!({ "server": server }));
        let result = self.invoke_resource(helper, &input, ui)?;
        Ok(result["display"].as_str().unwrap_or("No result text").to_owned())
    }

    /// The text to show. The user decides about each retry, which then lists from the first page like any other
    /// call. Nothing is started again: a server that lost its connection is not offered.
    pub(super) fn list_and_retry(
        &mut self,
        helper: &str,
        server: Option<&str>,
        ui: &mut dyn Ui,
    ) -> Result<String, String> {
        let first = self.list_once(helper, server, ui);
        let mut failed: Vec<Failed> = match (&first, server) {
            (Ok(_), None) => self.failed_live(helper),
            (Err(error), Some(server)) => self.server_failure(helper, server, error).into_iter().collect(),
            _ => Vec::new(),
        };
        let mut retried: Vec<(String, Result<String, String>)> = Vec::new();
        'rounds: for _ in 0..ROUNDS {
            if failed.is_empty() {
                break;
            }
            let rows: Vec<_> = failed
                .iter()
                .map(|(server, label)| json!({"server":server,"lastError":label}))
                .collect();
            let accepted = ui.approve(RETRY, &json!({"operation":helper,"servers":rows}));
            self.not_cancelled()?;
            if !accepted {
                break;
            }
            let mut again = Vec::new();
            for (server, _) in failed {
                let result = self.list_once(helper, Some(&server), ui);
                self.not_cancelled()?;
                if let Err(error) = &result {
                    again.extend(self.server_failure(helper, &server, error));
                }
                retried.retain(|(name, _)| *name != server);
                retried.push((server, result));
                // A hook ended the command. What is already listed is still shown.
                if self.active().is_err() {
                    break 'rounds;
                }
            }
            failed = again;
        }
        if retried.is_empty() || server.is_some() {
            let last = retried.pop().map_or(first, |(_, result)| result);
            return last.map(|text| display(&text, DISPLAY));
        }
        let outcomes = retried.iter().map(|(server, result)| match result {
            Ok(_) => format!("{server}: complete, see below"),
            Err(error) => format!("{server}: {}", reason(error)),
        });
        let summary = format!(
            "Retried on the same connections\n{}",
            outcomes.collect::<Vec<_>>().join("\n")
        );
        let mut sections = vec![(summary, String::new()), ("First listing".to_owned(), first?)];
        let complete = retried
            .into_iter()
            .filter_map(|(server, result)| Some((server, result.ok()?)));
        sections.extend(complete.map(|(server, text)| (format!("Retry of {server}"), text)));
        Ok(layout(&sections))
    }

    fn not_cancelled(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_sections_share_the_display_and_keep_their_first_lines() {
        let long = |note: &str| format!("[{note}]\n{}", "x".repeat(2 * DISPLAY));
        let mut sections = vec![("Summary".to_owned(), String::new())];
        sections.extend((0..9).map(|n| (format!("Part {n}"), long(&format!("saved {n}")))));
        let text = layout(&sections);
        // The limit of the host.
        assert!(text.len() < 64 * 1024, "{}", text.len());
        for n in 0..9 {
            assert!(text.contains(&format!("Part {n}\n[saved {n}]")), "{n}");
        }
        let short = [("A".to_owned(), "one".to_owned()), ("B".to_owned(), "two".to_owned())];
        assert_eq!(layout(&short), "A\none\nB\ntwo");
    }
}
