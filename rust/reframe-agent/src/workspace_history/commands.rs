//! Compact shared command parser and executor for CLI and host/WPF clients
//! (`list`, `replay`, `report`) backed by the trusted session store.

use super::{
    build_worktree_report, list_sessions, render_worktree_report, replay_session, HistoryFilter, HistoryScope,
    ReportFormat, SessionSummary, WorkspaceRelation,
};
use serde_json::{json, Value};
use std::{fmt::Write as _, path::Path, sync::atomic::AtomicBool};
use uuid::Uuid;

const USAGE: &str = "Usage:
  list [--current|--siblings|--all] [--provider NAME] [--query TEXT] [--limit N] [--offset N]
  replay <UUID> [--current|--siblings|--all]
  report <UUID> [--format json|markdown] [--current|--siblings|--all]";

/// Parsed shared history subcommand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryCommand {
    List(HistoryFilter),
    Replay {
        id: Uuid,
        scope: HistoryScope,
    },
    Report {
        id: Uuid,
        scope: HistoryScope,
        format: ReportFormat,
    },
}

/// Unified output for console (`text`) and host/WPF (`json`) clients.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandOutput {
    pub text: String,
    pub json: Value,
}

fn parse_uuid(raw: &str) -> Result<Uuid, String> {
    let trimmed = raw.trim().strip_suffix(".jsonl").unwrap_or(raw.trim());
    Uuid::parse_str(trimmed).map_err(|_| format!("Invalid session UUID: {raw}"))
}

fn relation_str(rel: WorkspaceRelation) -> &'static str {
    match rel {
        WorkspaceRelation::CurrentWorkspace => "current",
        WorkspaceRelation::SiblingWorktree => "sibling",
        WorkspaceRelation::OtherProject => "other",
    }
}

fn summary_json(s: &SessionSummary) -> Value {
    json!({
        "id": s.id.to_string(),
        "provider": s.provider,
        "recordedCwd": s.recorded_cwd,
        "relation": relation_str(s.relation),
        "createdAt": s.created_at,
        "updatedAt": s.updated_at,
        "goal": s.goal,
        "preview": s.preview,
        "messageCount": s.message_count,
        "worktree": s.worktree,
    })
}

/// Parse shared history command arguments for both console and host/WPF.
pub fn parse_history_command(args: &str) -> Result<HistoryCommand, String> {
    let tokens = crate::export::tokenize(args)?;
    let mut iter = tokens.into_iter().map(|(t, _)| t);
    let Some(sub) = iter.next() else {
        return Ok(HistoryCommand::List(HistoryFilter::default()));
    };
    match sub.as_str() {
        "list" => {
            let mut filter = HistoryFilter::default();
            while let Some(tok) = iter.next() {
                match tok.as_str() {
                    "--current" => filter.scope = HistoryScope::CurrentWorkspace,
                    "--siblings" => filter.scope = HistoryScope::VerifiedSiblings,
                    "--all" => filter.scope = HistoryScope::AllProjects,
                    "--provider" => {
                        filter.provider = Some(iter.next().ok_or("Missing value for --provider")?);
                    }
                    "--query" => {
                        filter.query = Some(iter.next().ok_or("Missing value for --query")?);
                    }
                    "--limit" => {
                        let raw = iter.next().ok_or("Missing value for --limit")?;
                        filter.limit = Some(raw.parse().map_err(|_| "Invalid --limit")?);
                    }
                    "--offset" => {
                        let raw = iter.next().ok_or("Missing value for --offset")?;
                        filter.offset = raw.parse().map_err(|_| "Invalid --offset")?;
                    }
                    other => return Err(format!("Unknown list option: {other}\n{USAGE}")),
                }
            }
            Ok(HistoryCommand::List(filter))
        }
        "replay" => {
            let mut id = None;
            let mut scope = HistoryScope::VerifiedSiblings;
            for tok in iter {
                match tok.as_str() {
                    "--all" => scope = HistoryScope::AllProjects,
                    "--current" => scope = HistoryScope::CurrentWorkspace,
                    "--siblings" => scope = HistoryScope::VerifiedSiblings,
                    other if other.starts_with('-') => {
                        return Err(format!("Unknown replay option: {other}\n{USAGE}"));
                    }
                    other if id.is_none() => id = Some(parse_uuid(other)?),
                    other => return Err(format!("Unexpected replay argument: {other}\n{USAGE}")),
                }
            }
            Ok(HistoryCommand::Replay {
                id: id.ok_or_else(|| format!("Missing session UUID.\n{USAGE}"))?,
                scope,
            })
        }
        "report" => {
            let mut id = None;
            let mut scope = HistoryScope::VerifiedSiblings;
            let mut format = ReportFormat::Markdown;
            while let Some(tok) = iter.next() {
                match tok.as_str() {
                    "--all" => scope = HistoryScope::AllProjects,
                    "--current" => scope = HistoryScope::CurrentWorkspace,
                    "--siblings" => scope = HistoryScope::VerifiedSiblings,
                    "--format" | "-f" => {
                        let raw = iter.next().ok_or("Missing value for --format")?;
                        format = match raw.to_ascii_lowercase().as_str() {
                            "json" => ReportFormat::Json,
                            "markdown" | "md" => ReportFormat::Markdown,
                            _ => return Err(format!("Unsupported report format: {raw}")),
                        };
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("Unknown report option: {other}\n{USAGE}"));
                    }
                    other if id.is_none() => id = Some(parse_uuid(other)?),
                    other => return Err(format!("Unexpected report argument: {other}\n{USAGE}")),
                }
            }
            Ok(HistoryCommand::Report {
                id: id.ok_or_else(|| format!("Missing session UUID.\n{USAGE}"))?,
                scope,
                format,
            })
        }
        other => Err(format!("Unknown history subcommand: {other}\n{USAGE}")),
    }
}

/// Execute a shared history command against the actual trusted `store_dir`.
pub fn run_history_command(
    store_dir: &Path,
    current_root: &Path,
    args: &str,
    cancel: &AtomicBool,
) -> Result<CommandOutput, String> {
    match parse_history_command(args)? {
        HistoryCommand::List(filter) => {
            let sessions = list_sessions(store_dir, current_root, &filter, cancel)?;
            let mut text = String::new();
            if sessions.is_empty() {
                text.push_str("No matching sessions found.");
            } else {
                for s in &sessions {
                    let wt = s
                        .worktree
                        .as_ref()
                        .and_then(|w| w["name"].as_str())
                        .map(|n| format!(" · worktree:{n}"))
                        .unwrap_or_default();
                    let preview = s.preview.as_deref().unwrap_or("(no prompt)");
                    writeln!(
                        text,
                        "{} [{}] ({}, {} msgs{}) — {}",
                        s.id,
                        relation_str(s.relation),
                        s.provider,
                        s.message_count,
                        wt,
                        preview
                    )
                    .unwrap();
                }
            }
            let items: Vec<Value> = sessions.iter().map(summary_json).collect();
            Ok(CommandOutput {
                text: text.trim_end().to_owned(),
                json: json!({"kind": "list", "count": items.len(), "sessions": items}),
            })
        }
        HistoryCommand::Replay { id, scope } => {
            let replay = replay_session(store_dir, current_root, id, scope, cancel)?;
            let mut text = format!(
                "Replay {} ({}, {} messages)\n",
                replay.summary.id,
                replay.summary.provider,
                replay.messages.len()
            );
            for msg in &replay.messages {
                let role = msg["role"].as_str().unwrap_or("unknown");
                let body = msg["content"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| msg["content"].to_string());
                writeln!(text, "[{role}] {body}").unwrap();
            }
            Ok(CommandOutput {
                text: text.trim_end().to_owned(),
                json: json!({
                    "kind": "replay",
                    "session": summary_json(&replay.summary),
                    "messages": replay.messages,
                    "worktreeHistory": replay.worktree_history,
                }),
            })
        }
        HistoryCommand::Report { id, scope, format } => {
            let report = build_worktree_report(store_dir, current_root, id, scope, cancel)?;
            let rendered = render_worktree_report(&report, format)?;
            let json_val: Value = serde_json::from_str(&render_worktree_report(&report, ReportFormat::Json)?)
                .map_err(|e| e.to_string())?;
            Ok(CommandOutput {
                text: rendered,
                json: json!({"kind": "report", "report": json_val}),
            })
        }
    }
}
