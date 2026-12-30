//! The tool `monitor`: a thread waits for a GitHub run, for the checks of a pull request or commit, or for a job of
//! LLM Coordinator's gates (docs/monitor-spec.md). A wait is a scheduled task with `wait_for`. The first look is made
//! here, so what cannot be waited for is refused at once; the shell makes the later ones through
//! `reframe-host --wait-look <target>`, and so both read an answer the same way.

use std::path::PathBuf;

use serde_json::{json, Value};

use super::{check_prompt, load, now_ms, reserve, Field, Fields, Tasks};

mod look;
use look::{look, Look, Problem, State};

pub const LOOK_ARG: &str = "--wait-look";
/// Minutes after which the thread is told that its target still runs.
const TELL_AFTER: i64 = 60;
const MOST_MINUTES: i64 = 7 * 24 * 60;
/// What `update_task` answers for a wait.
pub const NOT_CHANGED: &str =
    "This task is a wait (monitor): call monitor again with the same `for` to change it, or delete_task to stop it.";

const USAGE: &str =
    "`for` is github-run:OWNER/REPO#RUN_ID, github-checks:OWNER/REPO#PR, github-checks:OWNER/REPO@SHA, \
    gate:TICKET, or the web address of a GitHub run or pull request.";

#[derive(Debug, Clone, PartialEq)]
enum Target {
    Run {
        repo: String,
        id: u64,
    },
    Pull {
        repo: String,
        number: u64,
    },
    Commit {
        repo: String,
        sha: String,
    },
    /// Without a gate: as the thread gave it. The gate that has it is looked up once.
    Gate {
        gate: Option<String>,
        ticket: String,
    },
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Run { repo, id } => write!(f, "github-run:{repo}#{id}"),
            Target::Pull { repo, number } => write!(f, "github-checks:{repo}#{number}"),
            Target::Commit { repo, sha } => write!(f, "github-checks:{repo}@{sha}"),
            Target::Gate {
                gate: Some(gate),
                ticket,
            } => write!(f, "gate:{gate}/{ticket}"),
            Target::Gate { gate: None, ticket } => write!(f, "gate:{ticket}"),
        }
    }
}

/// In lower case: GitHub does not tell the spellings apart, and one target is one wait and one look.
fn repository(text: &str) -> Option<String> {
    let ok = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    let (owner, name) = text.split_once('/')?;
    (ok(owner) && ok(name)).then(|| text.to_ascii_lowercase())
}

fn number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    text.parse().ok().filter(|n| digits && *n > 0)
}

fn parse(text: &str) -> Option<Target> {
    let text = text.trim();
    if let Some(path) = text.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = path.split(['?', '#']).next()?.split('/').collect();
        let repo = |owner: &str, name: &str| repository(&format!("{owner}/{name}"));
        return match parts.as_slice() {
            [owner, name, "actions", "runs", id, ..] => Some(Target::Run {
                repo: repo(owner, name)?,
                id: number(id)?,
            }),
            [owner, name, "pull", id, ..] => Some(Target::Pull {
                repo: repo(owner, name)?,
                number: number(id)?,
            }),
            _ => None,
        };
    }
    let (kind, rest) = text.split_once(':')?;
    match kind {
        "github-run" => {
            let (repo, id) = rest.split_once('#')?;
            Some(Target::Run {
                repo: repository(repo)?,
                id: number(id)?,
            })
        }
        "github-checks" => {
            if let Some((repo, id)) = rest.split_once('#') {
                return Some(Target::Pull {
                    repo: repository(repo)?,
                    number: number(id)?,
                });
            }
            let (repo, sha) = rest.split_once('@')?;
            let ok = (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit());
            Some(Target::Commit {
                repo: repository(repo)?,
                sha: ok.then(|| sha.to_ascii_lowercase())?,
            })
        }
        "gate" => {
            let (gate, ticket) = match rest.split_once('/') {
                Some((gate, ticket)) => (Some(gate), ticket),
                None => (None, rest),
            };
            if !gate.is_none_or(|gate| look::GATES.contains(&gate))
                || !(8..=64).contains(&ticket.len())
                || !ticket.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return None;
            }
            Some(Target::Gate {
                gate: gate.map(str::to_owned),
                ticket: ticket.to_owned(),
            })
        }
        _ => None,
    }
}

pub(super) fn tool() -> Value {
    json!({
        "name": "monitor",
        "description": "Wait for work that ends by itself: a GitHub Actions run, the checks of a pull request or commit, or a job of \
            LLM Coordinator's gates. Call it once, then end your turn. Reframe looks once a minute and gives this thread one message \
            when the work has ended: how, how long it took, the link and, for a failure, the failed jobs with their failed step. The \
            thread is resumed if it has ended, and shown as waiting meanwhile. Use it instead of guessing a time with schedule_task, a \
            loop, sleep, or a watch in the background. What has already ended is told in the answer. It only looks: it never starts, \
            stops or repeats the work.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "for": { "type": "string", "description": "What to wait for: github-run:OWNER/REPO#RUN_ID, github-checks:OWNER/REPO#PR, \
                    github-checks:OWNER/REPO@SHA (ended when every check has ended), gate:TICKET (the ticket a Coordinator gate gave), \
                    or the web address of a GitHub run or pull request." },
                "then": { "type": "string", "description": "Optional: what to do with the result. It comes back to you with it." },
                "tell_after": { "type": "integer", "description": "Optional: minutes after which you are told once that it still runs \
                    (default 60). The wait goes on." },
            },
            "required": ["for"],
        },
    })
}

pub(super) fn call(tasks: &Tasks, arguments: &Value) -> Result<String, String> {
    call_with(tasks, arguments, &mut look::run)
}

fn call_with(tasks: &Tasks, arguments: &Value, run: look::Run<'_>) -> Result<String, String> {
    let text = |key: &str| arguments.get(key).and_then(Value::as_str).map_or("", str::trim);
    let target = parse(text("for")).ok_or_else(|| format!("That cannot be waited for. {USAGE}"))?;
    // The colours of a pasted console text would make the shell drop the whole message.
    let then: String = text("then").replace(|c: char| c.is_control() && c != '\n' && c != '\t', "");
    check_prompt(&then)?;
    let tell_after = match arguments.get("tell_after").filter(|v| !v.is_null()) {
        None => TELL_AFTER,
        Some(value) => value
            .as_i64()
            .filter(|n| (1..=MOST_MINUTES).contains(n))
            .ok_or_else(|| format!("tell_after is a number of minutes from 1 to {MOST_MINUTES}."))?,
    };
    let (target, seen) = look(&target, run).map_err(|problem| match problem {
        Problem::Gone(why) => format!("Nothing to wait for: {why}"),
        Problem::Failed(why) => {
            format!("Nothing was set up, as it could not be looked at: {why}. Call monitor again once that is solved.")
        }
    })?;
    if seen.state == State::Ended {
        // An earlier wait of this thread for it would tell the same again; the shell drops what it has queued for it.
        let left = drop_own(tasks, &target.to_string()).err().map_or(String::new(), |e| {
            format!("\nYour earlier wait for it could not be deleted ({e}), so you may be told this once more.")
        });
        return Ok(format!(
            "It has already ended, so nothing was set up.\n{}{left}",
            seen.text
        ));
    }
    let id = keep(tasks, &target, &seen, &then, tell_after).map_err(|e| e.to_string())?;
    Ok(format!(
        "Waiting for {} (id {id}). You get one message here when it has ended; end your turn now. If it still runs after \
         {tell_after} minutes you are told once. delete_task with this id stops the wait.",
        seen.what
    ))
}

/// The wait this thread has for the target already, with its folder.
fn own(tasks: &Tasks, target: &str) -> Option<(PathBuf, Fields)> {
    std::fs::read_dir(&tasks.dir).ok()?.flatten().find_map(|entry| {
        let fields = load(&entry.path())?;
        let is = |key: &str, value: &str| fields.get(key).and_then(Field::text) == Some(value);
        let its = is("wait_for", target) && is("target_thread_id", &tasks.session_id) && is("status", "ACTIVE");
        its.then(|| (entry.path(), fields))
    })
}

/// Deletes it, as it is once nobody else changes the tasks: its folder may be another task's by then.
fn drop_own(tasks: &Tasks, target: &str) -> std::io::Result<()> {
    if own(tasks, target).is_none() {
        return Ok(());
    }
    let _held = reserve::hold(&tasks.dir)?;
    own(tasks, target).map_or(Ok(()), |(folder, _)| std::fs::remove_dir_all(folder))
}

/// Saves the wait. One of this thread for the same target is changed, not doubled. Its id with `updated_at` tells the
/// shell which setting up a result belongs to (WaitKey), so that time is always a later one.
fn keep(tasks: &Tasks, target: &Target, seen: &Look, then: &str, tell_after: i64) -> std::io::Result<String> {
    let target = target.to_string();
    let name = format!("Waiting for {}", seen.what);
    let _held = reserve::hold(&tasks.dir)?;
    let had = own(tasks, &target);
    let now = match had.as_ref().and_then(|(_, fields)| fields.get("updated_at")) {
        Some(Field::Int(before)) => now_ms().max(before + 1),
        _ => now_ms(),
    };
    let (folder, mut fields) = had.map_or_else(
        || {
            let text = |text: &str| Field::Text(text.to_owned());
            let fields = Fields::from([
                ("version".into(), Field::Int(1)),
                ("kind".into(), text("heartbeat")),
                ("status".into(), text("ACTIVE")),
                // Every task has a rule. When a wait is looked at is not by it, but once a minute (ShellController.Waits.cs).
                ("rrule".into(), text("FREQ=MINUTELY;INTERVAL=5")),
                ("target_thread_id".into(), text(&tasks.session_id)),
                ("notification_policy".into(), text("important")),
                ("created_at".into(), Field::Int(now)),
                ("wait_for".into(), Field::Text(target)),
            ]);
            (None, fields)
        },
        |(folder, fields)| (Some(folder), fields),
    );
    fields.insert("name".into(), Field::Text(name.clone()));
    fields.insert("prompt".into(), Field::Text(then.to_owned()));
    fields.insert("wait_what".into(), Field::Text(seen.what.clone()));
    fields.insert("tell_after".into(), Field::Int(tell_after));
    fields.insert("updated_at".into(), Field::Int(now));
    let Some(folder) = folder else {
        return reserve::add(&tasks.dir, &name, fields);
    };
    reserve::save(&folder, &fields)?;
    Ok(fields.get("id").and_then(Field::text).unwrap_or_default().to_owned())
}

/// `reframe-host --wait-look <target>`: one look for the shell, as a line of JSON.
pub fn run(args: &[String]) -> i32 {
    let answer = match args.first().and_then(|text| parse(text)) {
        Some(target) => answer(look(&target, &mut look::run).map(|(_, seen)| seen)),
        None => json!({ "state": "failed", "text": "its target cannot be read" }),
    };
    println!("{answer}");
    0
}

fn answer(seen: Result<Look, Problem>) -> Value {
    let (state, text) = match seen {
        Ok(Look {
            state: State::Going, ..
        }) => ("going", String::new()),
        Ok(seen) => ("ended", seen.text),
        Err(Problem::Gone(why)) => ("gone", why),
        Err(Problem::Failed(why)) => ("failed", why),
    };
    json!({ "state": state, "text": text })
}

#[cfg(test)]
mod tests;
