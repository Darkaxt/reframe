//! Local worktree report projection and rendering in JSON and Markdown (T18).
//! Adapted from OpenClaude `src/utils/taskReport.ts` @ 2fb88b8.

use super::{
    store::{read_transcript_readonly, scope_matches, RepoClassifier},
    trusted_transcript_path, HistoryScope,
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    fmt::Write as _,
    path::Path,
    sync::{atomic::AtomicBool, LazyLock},
};
use uuid::Uuid;

/// Output format for local worktree reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportFormat {
    Json,
    Markdown,
}

/// Redacted local report of a session's historical `agentWorktree` snapshots.
#[derive(Clone, Debug, PartialEq)]
pub struct WorktreeReport {
    pub session_id: Uuid,
    pub provider: String,
    pub recorded_cwd: String,
    pub current: Option<Value>,
    pub history: Vec<Value>,
}

/// Redact credentials, tokens, and private keys from report strings without
/// mangling commit hashes or ordinary paths.
pub(super) fn redact_text(text: &str) -> String {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)-----BEGIN [A-Z0-9_ -]{0,100}PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9_ -]{0,100}PRIVATE KEY(?: BLOCK)?-----|\z)").unwrap()
    });
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?ix)
        \b(?:[a-z0-9]+_)*(?:secret|token|password|passwd|passphrase|api_?key|private_key|access_key|credentials?|_authToken)["']?[\t\x20]*[:=][\t\x20]*(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;]+)
        |\b(?:[a-z][a-z0-9+.\-]*://)[^\s/@:]*:[^\s/]+@
        |\b(?:bearer[\t\x20]+|gh[pousr]_|github_pat_|sk-|xox[baprs]-|AIza)[a-z0-9_./+\-=]{8,}
    "#).unwrap()
    });
    let clean = KEY.replace_all(text, "[REDACTED]");
    SECRET.replace_all(&clean, "[REDACTED]").into_owned()
}

fn redact_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_text(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), redact_value(v))).collect()),
        other => other.clone(),
    }
}

/// Read historical `agentWorktree` rows from a transcript in `store_dir`
/// (read-only, no lock or lease), enforcing `scope` against `current_root`,
/// and project them with redaction.
pub fn build_worktree_report(
    store_dir: &Path,
    current_root: &Path,
    id: Uuid,
    scope: HistoryScope,
    cancel: &AtomicBool,
) -> Result<WorktreeReport, String> {
    let path = trusted_transcript_path(store_dir, id)?;
    let mut classifier = RepoClassifier::new(current_root, cancel)?;
    let parsed = read_transcript_readonly(&path, id, false)?;
    let relation = classifier.classify(&parsed.recorded_cwd);
    if !scope_matches(relation, scope) {
        return Err("Session is outside the selected workspace scope".into());
    }
    let history: Vec<Value> = parsed.worktree_history.iter().map(redact_value).collect();
    let current = history.last().cloned();
    Ok(WorktreeReport {
        session_id: parsed.id,
        provider: redact_text(&parsed.provider),
        recorded_cwd: redact_text(&parsed.recorded_cwd.display().to_string()),
        current,
        history,
    })
}

fn code_span(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for b in text.bytes() {
        if b == b'`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(longest + 1);
    if text.starts_with('`') || text.ends_with('`') {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

fn write_worktree_fields(out: &mut String, entry: &Value) {
    let fields = [
        ("State", "state"),
        ("Worktree", "name"),
        ("Worktree path", "path"),
        ("Worktree branch", "branch"),
        ("Backend", "backend"),
        ("Role", "role"),
        ("Original branch", "originalBranch"),
        ("Original head", "originalHead"),
        ("Baseline commit", "baselineCommit"),
        ("Original CWD", "originalCwd"),
        ("Outcome", "outcome"),
    ];
    for (label, key) in fields {
        if let Some(val) = entry[key].as_str().filter(|s| !s.is_empty()) {
            writeln!(out, "- {label}: {}", code_span(val)).unwrap();
        }
    }
}

/// Render a [`WorktreeReport`] as deterministic JSON or Markdown.
pub fn render_worktree_report(report: &WorktreeReport, format: ReportFormat) -> Result<String, String> {
    match format {
        ReportFormat::Json => {
            let payload = json!({
                "version": 1,
                "sessionId": report.session_id.to_string(),
                "provider": report.provider,
                "recordedCwd": report.recorded_cwd,
                "worktree": report.current,
                "history": report.history,
            });
            serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())
        }
        ReportFormat::Markdown => {
            let mut out = String::new();
            writeln!(out, "# Worktree Report\n").unwrap();
            writeln!(out, "- Session: {}", code_span(&report.session_id.to_string())).unwrap();
            writeln!(out, "- Provider: {}", code_span(&report.provider)).unwrap();
            writeln!(out, "- Original CWD: {}", code_span(&report.recorded_cwd)).unwrap();
            if let Some(ref current) = report.current {
                writeln!(out, "\n## Current Worktree State\n").unwrap();
                write_worktree_fields(&mut out, current);
            } else {
                writeln!(out, "\nNo worktree state recorded for this session.").unwrap();
            }
            if !report.history.is_empty() {
                writeln!(out, "\n## Worktree History ({})\n", report.history.len()).unwrap();
                for (index, item) in report.history.iter().enumerate() {
                    writeln!(out, "### Transition {}\n", index + 1).unwrap();
                    write_worktree_fields(&mut out, item);
                    out.push('\n');
                }
            }
            Ok(out)
        }
    }
}
