//! agy's transcript lines that say what runs in the background. A call that goes on is a step with the status RUNNING that
//! names its task, its text and its log; a message whose sender is the task tells the end. A timer is such a task too, and
//! its message is its prompt. agy gives no descriptions, and its subagents are not among these tasks.

use std::path::PathBuf;

use memchr::memmem;
use reframe_transcripts::overview::parse_timestamp;
use serde_json::Value;

use super::tasks::{Kind, Tasks, Work};

pub(super) fn line(tasks: &mut Tasks, line: &[u8]) {
    let has = |sign: &str| memmem::find(line, sign.as_bytes()).is_some();
    if !has("\"RUNNING\"") && !has("\"SYSTEM_MESSAGE\"") {
        return;
    }
    let Ok(row) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    let (Some(at_ms), Some(content)) = (
        row["created_at"].as_str().and_then(parse_timestamp),
        row["content"].as_str(),
    ) else {
        return;
    };
    if row["type"] == "SYSTEM_MESSAGE" {
        for message in content.split("[Message] ").skip(1) {
            told(tasks, message, at_ms);
        }
    } else if row["status"] == "RUNNING" {
        if let Some(work) = started(content, at_ms) {
            tasks.started(work);
        }
    }
}

fn told(tasks: &mut Tasks, message: &str, at_ms: i64) {
    let Some((head, text)) = message.split_once("content=") else {
        return;
    };
    if text.contains("All your subagents and background tasks have been stopped") {
        return tasks.all_ended(at_ms);
    }
    let sender = head.split("sender=").nth(1).and_then(|s| s.split_whitespace().next());
    if let Some(id) = sender.filter(|_| !text.starts_with("Background command is still running")) {
        tasks.ended(id, at_ms);
    }
}

fn started(content: &str, at_ms: i64) -> Option<Work> {
    let (_, rest) = content.split_once("running as a background task with task id: ")?;
    let (id, rest) = rest.split_once('\n')?;
    let (_, rest) = rest.split_once("Task Description: ")?;
    let (text, rest) = rest.split_once("\nTask logs are available at: ").unwrap_or((rest, ""));
    let log = rest.lines().next().and_then(|l| l.trim().strip_prefix("file:///"));
    let timer = text.strip_prefix("Timer: ").and_then(|t| t.split_once(", Prompt: "));
    Some(Work {
        id: id.trim().to_owned(),
        kind: if timer.is_some() { Kind::Other } else { Kind::Shell },
        description: timer.map(|(_, prompt)| prompt.to_owned()),
        command: timer.is_none().then(|| text.to_owned()),
        since_ms: at_ms,
        until_ms: timer.and_then(|(time, _)| Some(at_ms + length_ms(time)?)),
        output: log.filter(|_| timer.is_none()).map(PathBuf::from),
        told_ms: at_ms,
    })
}

/// `10m`, `1h30m`, `45s`.
fn length_ms(text: &str) -> Option<i64> {
    let (mut all, mut number) = (0i64, String::new());
    for c in text.trim().chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c {
            'h' => 3_600_000,
            'm' => 60_000,
            's' => 1_000,
            _ => return None,
        };
        all = all.checked_add(number.parse::<i64>().ok()?.checked_mul(unit)?)?;
        number.clear();
    }
    (all > 0 && number.is_empty()).then_some(all)
}
