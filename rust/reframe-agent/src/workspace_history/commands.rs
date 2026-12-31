//! Compact shared command parser and executor for CLI and host/WPF clients
//! (`list`, `replay`, `report`) backed by the trusted session store.

use super::{
    build_worktree_report, list_sessions, render_worktree_report, replay_page, select_sessions, HistoryFilter,
    HistoryScope, ReplayQuery, ReplayView, ReportFormat, SessionSummary, WorkspaceRelation,
};
use serde_json::{json, Value};
use std::{fmt::Write as _, path::Path, sync::atomic::AtomicBool};
use uuid::Uuid;

const USAGE: &str = "Usage:
  list [--current|--siblings|--all] [--provider NAME] [--query TEXT] [--limit N] [--offset N]
  replay [UUID|TITLE] [--current|--siblings|--all] [--steps recent|all] [--revision ID] [--step N] [--cursor TOKEN]
  report <UUID> [--format json|markdown] [--current|--siblings|--all]";

/// Parsed shared history subcommand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryCommand {
    List(HistoryFilter),
    Replay {
        selector: Option<String>,
        scope: HistoryScope,
        query: ReplayQuery,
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
        "title": s.title,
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
            let mut selector = None;
            let mut scope = HistoryScope::VerifiedSiblings;
            let mut query = ReplayQuery::default();
            while let Some(tok) = iter.next() {
                match tok.as_str() {
                    "--all" => scope = HistoryScope::AllProjects,
                    "--current" => scope = HistoryScope::CurrentWorkspace,
                    "--siblings" => scope = HistoryScope::VerifiedSiblings,
                    "--steps" => query.view = ReplayView::parse(&iter.next().ok_or("Missing --steps value")?)?,
                    "--step" => {
                        query.step = Some(
                            iter.next()
                                .ok_or("Missing --step value")?
                                .parse()
                                .map_err(|_| "Invalid --step")?,
                        )
                    }
                    "--revision" => query.revision = Some(iter.next().ok_or("Missing --revision value")?),
                    "--cursor" => query.cursor = Some(iter.next().ok_or("Missing --cursor value")?),
                    other if other.starts_with('-') => return Err(format!("Unknown replay option: {other}\n{USAGE}")),
                    _ if selector.is_none() => selector = Some(tok),
                    other => return Err(format!("Unexpected replay argument: {other}\n{USAGE}")),
                }
            }
            Ok(HistoryCommand::Replay { selector, scope, query })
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
    run_history_command_inner(store_dir, current_root, args, cancel, true)
}

/// Shared host invocation: do not render a second copy of replay detail as terminal text.
pub fn run_history_command_host(
    store_dir: &Path,
    current_root: &Path,
    args: &str,
    cancel: &AtomicBool,
) -> Result<CommandOutput, String> {
    run_history_command_inner(store_dir, current_root, args, cancel, false)
}

fn run_history_command_inner(
    store_dir: &Path,
    current_root: &Path,
    args: &str,
    cancel: &AtomicBool,
    render_terminal: bool,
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
        HistoryCommand::Replay { selector, scope, query } => {
            let filter = HistoryFilter {
                scope,
                limit: selector.is_none().then_some(20),
                ..Default::default()
            };
            let normalized_uuid = selector
                .as_deref()
                .and_then(|s| parse_uuid(s).ok())
                .map(|id| id.to_string());
            let selection = normalized_uuid.as_deref().or(selector.as_deref());
            let sessions = select_sessions(store_dir, current_root, &filter, selection, cancel)?;
            if selector.is_none() || sessions.len() > 1 {
                if query.step.is_some() || query.cursor.is_some() || query.revision.is_some() {
                    return Err("Select a unique session UUID before continuing replay".into());
                }
                return Ok(replay_choices(&sessions));
            }
            let id = sessions
                .first()
                .ok_or("Session was not found in the selected workspace scope")?
                .id;
            let page = replay_page(store_dir, current_root, id, scope, &query, cancel)?;
            let text = if render_terminal {
                render_replay(&page, scope, &query)
            } else {
                String::new()
            };
            Ok(CommandOutput { text, json: page })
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

fn replay_choices(sessions: &[SessionSummary]) -> CommandOutput {
    let mut text = String::from("Choose a session UUID to replay:\n");
    let choices: Vec<_> = sessions
        .iter()
        .take(20)
        .map(|s| {
            let title = super::timeline::preview(s.title.as_deref());
            writeln!(text, "{} {}", s.id, json!(title)).unwrap();
            json!({"id": s.id.to_string(), "title": title, "relation": relation_str(s.relation),
            "recordedCwd": super::timeline::preview(s.recorded_cwd.to_str())})
        })
        .collect();
    CommandOutput {
        text,
        json: json!({"kind": "replaySelection", "count": sessions.len(), "sessions": choices}),
    }
}

fn render_replay(page: &Value, scope: HistoryScope, query: &ReplayQuery) -> String {
    let session = &page["session"];
    let id = session["id"].as_str().unwrap_or_default();
    let scope = match scope {
        HistoryScope::CurrentWorkspace => "--current",
        HistoryScope::VerifiedSiblings => "--siblings",
        HistoryScope::AllProjects => "--all",
    };
    let revision = page["revision"].as_str().unwrap_or_default();
    let view = query.view.as_str();
    let base = format!("/replay {id} {scope}");
    let mut text = format!("Replay {id} {:?}\n", session["title"].as_str().unwrap_or("unknown"));
    text.push_str(&render_replay_summary(&page["summary"]));
    if let Some(rows) = page["steps"].as_array() {
        for row in rows {
            text.push_str(&render_replay_row(row, true));
        }
        if !rows.is_empty() {
            writeln!(
                text,
                "Inspect a step: {base} --steps {view} --revision {revision} --step N"
            )
            .unwrap();
        }
    }
    let detail = &page["detail"];
    if !detail.is_null() {
        // Debug-quote to keep recorded control characters inert in the terminal.
        writeln!(
            text,
            "Step {}, {} at byte {}: {:?}",
            detail["step"],
            detail["field"],
            detail["offset"],
            detail["text"].as_str().unwrap_or_default()
        )
        .unwrap();
    }
    if let Some(cursor) = page["nextCursor"].as_str() {
        let step = query.step.map(|n| format!(" --step {n}")).unwrap_or_default();
        writeln!(
            text,
            "Continue: {base} --steps {view} --revision {revision}{step} --cursor {cursor}"
        )
        .unwrap();
    }
    if query.view == ReplayView::Recent {
        writeln!(text, "All steps: {base} --steps all --revision {revision}").unwrap();
    }
    text
}

/// Render the bounded replay summary for terminal clients.
pub fn render_replay_summary(summary: &Value) -> String {
    let mut text = format!(
        "{} steps · {} prompts · {} tools · {} recorded retries · {} repeats · duration {}\n",
        summary["totalSteps"],
        summary["userRequests"],
        summary["toolCalls"],
        summary["retryAttempts"],
        summary["repeatedAttempts"],
        duration_label(&summary["durationMs"]),
    );
    let breakdown: Vec<_> = summary["toolBreakdown"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| Some(format!("{:?}: {}", tool["name"].as_str()?, tool["count"].as_u64()?)))
        .collect();
    let tools = if breakdown.is_empty() {
        if summary["toolCalls"].as_u64() == Some(0) {
            "none"
        } else {
            "unknown"
        }
        .to_owned()
    } else {
        breakdown.join(", ")
    };
    let mut suffix = "";
    if summary["toolBreakdownTruncated"] == true {
        suffix = " (preview truncated)";
    } else if let Some(total) = summary["toolCalls"].as_u64() {
        let named = summary["toolBreakdown"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| tool["count"].as_u64())
            .sum::<u64>();
        if !breakdown.is_empty() && named < total {
            suffix = " (some names unrecorded)";
        }
    }
    writeln!(text, "Tools: {tools}{suffix}").unwrap();
    if let Some(count) = summary["filesModifiedCount"].as_u64() {
        write!(text, "Recorded modified files: {count}").unwrap();
        let files: Vec<_> = summary["filesModified"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|name| format!("{name:?}"))
            .collect();
        if !files.is_empty() {
            write!(text, " — {}", files.join(", ")).unwrap();
        }
        if summary["filesModifiedTruncated"] == true {
            write!(text, " (preview truncated)").unwrap();
        }
        text.push('\n');
    } else {
        text.push_str("Recorded modified files: unknown\n");
    }
    text
}

fn duration_label(value: &Value) -> String {
    value
        .as_u64()
        .map(|ms| format!("{ms} ms"))
        .unwrap_or_else(|| "unknown".into())
}

/// Render a bounded terminal replay row; include recorded tool and retry details on demand.
pub fn render_replay_row(row: &Value, show_details: bool) -> String {
    let kind = row["kind"].as_str().unwrap_or("message");
    let mut text = format!("Step {} · {}", row["step"], kind.escape_debug());
    match kind {
        "tool" | "toolResult" => {
            let name = row["toolName"].as_str().unwrap_or("unknown tool");
            let status = row["resultStatus"].as_str().unwrap_or("unknown result");
            let input = row["inputSummary"].as_str().unwrap_or_default();
            write!(
                text,
                " {name:?} {input:?} · {} · {}",
                status.escape_debug(),
                duration_label(&row["durationMs"])
            )
            .unwrap();
            if let Some(repeat) = row["repeatedAttemptNumber"].as_u64().filter(|n| *n > 1) {
                write!(text, " · repeat {repeat}").unwrap();
            }
            if show_details {
                if let Some(result) = row["resultPreview"].as_str() {
                    write!(text, " · result {result:?}").unwrap();
                }
                if let Some(files) = row["filesModified"].as_array() {
                    let files: Vec<_> = files.iter().filter_map(Value::as_str).collect();
                    write!(text, " · files {files:?}").unwrap();
                    if row["filesModifiedTruncated"] == true {
                        write!(text, " (see detail for full list)").unwrap();
                    }
                } else {
                    write!(text, " · modified files unknown").unwrap();
                }
            }
        }
        "retry" => {
            let attempt = row["attempt"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "?".into());
            let max = row["maxRetries"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "?".into());
            if let Some(retry_type) = row["retryType"].as_str() {
                write!(text, " {retry_type:?}").unwrap();
            }
            let reason = row["preview"].as_str().unwrap_or("unknown reason");
            write!(
                text,
                " {attempt}/{max} · {reason:?} · delay {}",
                duration_label(&row["retryDelayMs"])
            )
            .unwrap();
            if show_details {
                if let Some(commands) = row["retryCommands"].as_array() {
                    let commands: Vec<_> = commands.iter().filter_map(Value::as_str).collect();
                    write!(text, " · commands {commands:?}").unwrap();
                    if row["retryCommandsTruncated"] == true {
                        write!(text, " (preview truncated; see detail for full commands)").unwrap();
                    }
                }
            }
        }
        _ => {
            if let Some(preview) = row["preview"].as_str() {
                write!(text, " · {preview:?}").unwrap();
            }
        }
    }
    text.push('\n');
    text
}
