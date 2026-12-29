//! Claude Code's transcript lines that say what runs in the background: a call's answer that names a task, the notice of its
//! end, a stop, and after a compaction those that go on.

use std::collections::VecDeque;
use std::path::PathBuf;

use memchr::memmem;
use reframe_transcripts::overview::parse_timestamp;
use serde_json::Value;

use super::task_of;
use super::tasks::{is_over, made_ms, Kind, Tasks, Work};

/// A line without any of these says nothing of it, and is not parsed.
const SIGNS: [&str; 8] = [
    "\"tool_use\"",
    "\"backgroundTaskId\"",
    "\"taskId\"",
    "\"task_id\"",
    "\"async_launched\"",
    MOVED,
    NOTICE,
    "\"task_status\"",
];
const NOTICE: &str = "<task-notification>";
const NOTICE_END: &str = "</task-notification>";
/// A tool call of a server that took too long: `MCP tool "server/tool" is still running after 120s; moved to …`.
const MOVED: &str = "moved to the background as task ";
/// Calls that wait for their answer: an answer without its call is still taken.
const MOST_CALLS: usize = 200;

struct Call {
    id: String,
    at_ms: i64,
    name: String,
    description: Option<String>,
    command: Option<String>,
}

#[derive(Default)]
pub(super) struct Calls(VecDeque<Call>);

pub(super) fn line(tasks: &mut Tasks, calls: &mut Calls, line: &[u8]) {
    if !SIGNS.iter().any(|sign| memmem::find(line, sign.as_bytes()).is_some()) {
        return;
    }
    let Ok(row) = serde_json::from_slice::<Value>(line) else {
        return;
    };
    // An inner agent's own work is its line's.
    if row["isSidechain"] == true {
        return;
    }
    let Some(at_ms) = row["timestamp"].as_str().and_then(parse_timestamp) else {
        return;
    };
    match row["type"].as_str() {
        Some("assistant") => {
            for part in parts(&row["message"]["content"]) {
                if part["type"] == "tool_use" {
                    calls.add(part, at_ms);
                }
            }
        }
        Some("user") => {
            let content = &row["message"]["content"];
            notices(tasks, content, at_ms);
            for part in parts(content) {
                if part["type"] == "tool_result" {
                    let call = calls.take(part["tool_use_id"].as_str().unwrap_or_default());
                    answered(tasks, call.as_ref(), &row["toolUseResult"], &part["content"], at_ms);
                }
            }
        }
        Some("queue-operation") if row["operation"] == "enqueue" => notices(tasks, &row["content"], at_ms),
        Some("attachment") => {
            let attached = &row["attachment"];
            match attached["type"].as_str() {
                Some("queued_command") => notices(tasks, &attached["prompt"], at_ms),
                Some("task_status") => goes_on(tasks, attached, at_ms),
                _ => {}
            }
        }
        _ => {}
    }
}

fn parts(content: &Value) -> &[Value] {
    content.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> Option<String> {
    value.as_str().filter(|t| !t.trim().is_empty()).map(str::to_owned)
}

impl Calls {
    fn add(&mut self, part: &Value, at_ms: i64) {
        let input = &part["input"];
        if self.0.len() == MOST_CALLS {
            self.0.pop_front();
        }
        self.0.push_back(Call {
            id: part["id"].as_str().unwrap_or_default().to_owned(),
            at_ms,
            name: part["name"].as_str().unwrap_or_default().to_owned(),
            description: text(&input["description"]),
            command: text(&input["command"]).or_else(|| text(&input["prompt"])),
        });
    }

    fn take(&mut self, id: &str) -> Option<Call> {
        let at = self.0.iter().position(|call| call.id == id)?;
        self.0.remove(at)
    }
}

/// A call's answer: its command, agent or tool goes on in the background, or it stopped or asked after one that did.
fn answered(tasks: &mut Tasks, call: Option<&Call>, result: &Value, content: &Value, at_ms: i64) {
    let name = call.map(|call| call.name.as_str()).unwrap_or_default();
    let asked = &result["task"];
    if let Some(id) = asked["task_id"].as_str() {
        if asked["status"].as_str().is_some_and(is_over) {
            tasks.ended(id, at_ms);
        }
        return;
    }
    if let (Some(id), true) = (result["task_id"].as_str(), result["task_type"].is_string()) {
        return tasks.ended(id, at_ms);
    }
    let mut new = Work {
        id: String::new(),
        kind: Kind::Shell,
        description: call.and_then(|call| call.description.clone()),
        command: call.and_then(|call| call.command.clone()),
        since_ms: call.map_or(at_ms, |call| call.at_ms),
        until_ms: None,
        output: None,
        told_ms: at_ms,
    };
    let id = if result["status"] == "async_launched" {
        new.kind = if result["agentId"].is_string() {
            Kind::Agent
        } else {
            Kind::Other
        };
        new.description = new.description.or_else(|| text(&result["description"]));
        new.command = new.command.or_else(|| text(&result["prompt"]));
        new.output = text(&result["outputFile"]).map(PathBuf::from);
        result["agentId"].as_str().or_else(|| result["taskId"].as_str())
    } else if name == "Monitor" || result["timeoutMs"].is_number() && result["persistent"].is_boolean() {
        new.kind = Kind::Monitor;
        let ends = result["persistent"] != true;
        new.until_ms = result["timeoutMs"].as_i64().filter(|_| ends).map(|ms| at_ms + ms);
        task_of(result)
    } else if result["backgroundTaskId"].is_string() {
        new.output = text(&result["backgroundOutputPath"]).map(PathBuf::from);
        task_of(result)
    } else {
        let first = parts(content).first().map_or(content, |part| &part["text"]);
        let Some((tool, id)) = first.as_str().and_then(moved) else {
            return;
        };
        new.kind = Kind::Other;
        new.description = Some(tool.to_owned());
        new.command = None;
        Some(id)
    };
    if let Some(id) = id {
        new.id = id.to_owned();
        tasks.started(new);
    }
}

/// The tool and the task of a call that was moved to the background.
fn moved(answer: &str) -> Option<(&str, &str)> {
    let (tool, rest) = answer.strip_prefix("MCP tool \"")?.split_once('"')?;
    let id = rest.split_once(MOVED)?.1;
    let end = id.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(id.len());
    (end > 0).then(|| (tool, &id[..end]))
}

/// The client's notices of ends. A text that only quotes one is none.
fn notices(tasks: &mut Tasks, content: &Value, at_ms: i64) {
    let first = parts(content).first().map_or(content, |part| &part["text"]);
    let mut rest = first.as_str().unwrap_or_default().trim_start();
    while let Some(body) = rest.strip_prefix(NOTICE) {
        let (body, after) = body.split_once(NOTICE_END).unwrap_or((body, ""));
        rest = after.trim_start();
        // The texts after the head are the task's own.
        let (head, told) = body.split_once("<summary>").unwrap_or((body, ""));
        let status = between(head, "<status>", "</status>").next().unwrap_or_default();
        let (summary, more) = told.split_once("</summary>").unwrap_or((told, ""));
        // An agent that waits for what it started itself goes on after that.
        let waits = summary.ends_with("is waiting on its own background work");
        let ran_out = more.trim_start().starts_with("<event>[Monitor expired");
        if is_over(status) && !waits || ran_out {
            for id in between(head, "<task-id>", "</task-id>") {
                tasks.ended(id, at_ms);
            }
        }
    }
}

fn between<'a>(text: &'a str, open: &'a str, close: &'a str) -> impl Iterator<Item = &'a str> {
    text.split(open)
        .skip(1)
        .filter_map(move |part| Some(part.split_once(close)?.0.trim()))
}

/// What the client tells the model after a compaction: the calls that started these may be gone from the transcript.
fn goes_on(tasks: &mut Tasks, told: &Value, at_ms: i64) {
    let Some(id) = told["taskId"].as_str() else {
        return;
    };
    if told["status"].as_str().is_some_and(is_over) {
        return tasks.ended(id, at_ms);
    }
    let shell = &told["shell"];
    let output = text(&told["outputFilePath"]).map(PathBuf::from);
    tasks.started(Work {
        id: id.to_owned(),
        kind: if shell["kind"] == "monitor" {
            Kind::Monitor
        } else {
            Kind::of(told["taskType"].as_str().unwrap_or_default())
        },
        description: text(&told["description"]),
        command: text(&shell["command"]),
        since_ms: output.as_deref().and_then(made_ms).unwrap_or(at_ms).min(at_ms),
        until_ms: None,
        output,
        told_ms: at_ms,
    });
}
