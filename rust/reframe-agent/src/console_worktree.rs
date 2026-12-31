//! Recovery console worktree, history, IDE, and interactive exit integration (#402).
//! Covers T1, T7-T11, T13-T19 and transition matrix for the standalone console.

pub mod exit;
pub mod history;
pub mod ide;
pub mod input;
#[cfg(test)]
mod tests;

use serde_json::Value;

/// Returns true for `/exit` and `/quit` interactive exit aliases (T19).
pub fn is_exit_command(line: &str) -> bool {
    matches!(line.trim(), "/exit" | "/quit")
}

fn branch_label(worktree: &Value) -> &str {
    match worktree["branchState"].as_str() {
        Some("attached") => worktree["branch"].as_str().unwrap_or("unknown"),
        Some("detached") => "detached HEAD",
        _ => "unknown",
    }
}

/// Concise status hint for console prompt / status updates (T10, T18).
pub fn status_hint(status: &Value) -> Option<String> {
    let wt = &status["worktree"];
    if wt["state"] == "active" {
        let name = wt["name"].as_str().unwrap_or("worktree");
        let branch = branch_label(wt);
        let path = wt["path"].as_str().unwrap_or("");
        return Some(format!("[worktree: {name} · {branch} · {path}]"));
    }
    if let Some(recovery) = wt["recovery"].as_str().filter(|s| !s.is_empty()) {
        return Some(format!("[worktree recovery: {recovery}]"));
    }
    None
}
