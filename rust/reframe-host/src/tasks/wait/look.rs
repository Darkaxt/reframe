//! One look at what a thread waits for: whether it goes on, how it ended, or why that cannot be told. Names from
//! GitHub are put on one line, cut and quoted, as they are typed into the thread.

use std::time::Duration;

use reframe_transcripts::overview::parse_timestamp;
use serde_json::Value;

use super::Target;
use crate::cli_request::{self, Error};

const TIMEOUT: Duration = Duration::from_secs(12);
const LONGEST: usize = 100;
/// Failed jobs named at most.
const MOST: usize = 10;
/// Pages of 100 checks.
const PAGES: usize = 10;

/// The Coordinator lists its jobs per gate only.
pub(super) const GATES: [&str; 25] = [
    "pipeline",
    "rust",
    "dotnet",
    "gradle",
    "wsl",
    "playwright",
    "android-emulator",
    "android-device",
    "windows-sandbox",
    "desktop-access",
    "local-ai",
    "blender",
    "rea",
    "photocraft",
    "vectorcraft",
    "pdfcraft",
    "figcraft",
    "wordcraft",
    "gridcraft",
    "deckcraft",
    "pathweft",
    "mailcraft",
    "outlook",
    "appcontrol",
    "cua",
];

#[derive(Debug, PartialEq, Clone, Copy)]
pub(super) enum State {
    Going,
    Ended,
}

#[derive(Debug, PartialEq)]
pub(super) struct Look {
    pub state: State,
    /// `the GitHub run "CI" of owner/repo`
    pub what: String,
    /// How it ended; empty while it goes on.
    pub text: String,
}

#[derive(Debug, PartialEq)]
pub(super) enum Problem {
    /// It is not there (any more), or this login may not see it: GitHub answers both the same way.
    Gone(String),
    /// This look failed; the next one may not.
    Failed(String),
}

/// Runs gh, or the Coordinator's client for the program `gate`.
pub(super) type Run<'a> = &'a mut dyn FnMut(&str, &[&str]) -> Result<Vec<u8>, Error>;

pub(super) fn run(program: &str, args: &[&str]) -> Result<Vec<u8>, Error> {
    if program != "gate" {
        return cli_request::run(program, args, None, TIMEOUT, None);
    }
    let client = reframe_services::usage_feed::client()
        .ok_or_else(|| Error::Refused("LLM Coordinator is not installed here".into()))?;
    cli_request::run(&client.to_string_lossy(), args, None, TIMEOUT, None)
}

/// The target as it is looked at from now on (a gate job with its gate), and what was seen.
pub(super) fn look(target: &Target, run: Run<'_>) -> Result<(Target, Look), Problem> {
    let seen = match target {
        Target::Run { repo, id } => run_of(repo, *id, run)?,
        Target::Pull { repo, number } => checks(
            repo,
            &format!("the checks of pull request #{number} of {repo}"),
            &format!("https://github.com/{repo}/pull/{number}"),
            &Of::Pull(*number),
            run,
        )?,
        Target::Commit { repo, sha } => checks(
            repo,
            &format!("the checks of commit {} of {repo}", &sha[..7]),
            &format!("https://github.com/{repo}/commit/{sha}"),
            &Of::Commit(sha),
            run,
        )?,
        Target::Gate { gate, ticket } => {
            let (gate, seen) = gate_job(gate.as_deref(), ticket, run)?;
            let target = Target::Gate {
                gate: Some(gate),
                ticket: ticket.clone(),
            };
            return Ok((target, seen));
        }
    };
    Ok((target.clone(), seen))
}

/// On one line, without what is not shown or turns the direction of the text, and cut.
fn line(text: &str) -> String {
    let hidden =
        |c: char| matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() || hidden(c) { ' ' } else { c })
        .collect();
    let words = clean.split_whitespace().collect::<Vec<_>>().join(" ").replace('"', "'");
    if words.chars().count() <= LONGEST {
        return words;
    }
    words.chars().take(LONGEST - 1).chain(['…']).collect()
}

fn name(value: &Value) -> String {
    let name = line(value.as_str().unwrap_or_default());
    format!("\"{}\"", if name.is_empty() { "without a name" } else { &name })
}

fn gh(args: &[&str], what: &str, run: Run<'_>) -> Result<Value, Problem> {
    let bytes = run("gh", args).map_err(|error| match error {
        Error::Offline => Problem::Failed("GitHub did not answer, or its limit of requests is used up".into()),
        Error::Refused(why) if why.contains("HTTP 404") || why.contains("Could not resolve to a") => {
            Problem::Gone(format!("GitHub does not have {what}, or this login may not read it."))
        }
        Error::Refused(why) => Problem::Failed(format!("gh said \"{}\"", line(&why))),
    })?;
    serde_json::from_slice(&bytes).map_err(|_| Problem::Failed("gh gave no readable answer".into()))
}

/// " after 12 min", or nothing when the times do not tell.
fn after(from: Option<f64>, to: Option<f64>) -> String {
    let (Some(from), Some(to)) = (from, to) else {
        return String::new();
    };
    let seconds = (to - from).round() as i64;
    match seconds {
        ..0 => String::new(),
        0..60 => format!(" after {seconds} s"),
        60..3600 => format!(" after {} min", seconds / 60),
        _ => format!(" after {} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}

fn at(value: &Value) -> Option<f64> {
    parse_timestamp(value.as_str()?).map(|ms| ms as f64 / 1000.0)
}

fn upper(text: &str) -> String {
    format!("T{}", &text[1..])
}

fn ended(what: &str, text: String) -> Look {
    Look {
        state: State::Ended,
        what: what.to_owned(),
        text,
    }
}

fn going(what: &str) -> Look {
    Look {
        state: State::Going,
        what: what.to_owned(),
        text: String::new(),
    }
}

fn passes(conclusion: &str) -> bool {
    matches!(conclusion, "success" | "neutral" | "skipped")
}

fn word(conclusion: &str) -> &str {
    match conclusion {
        "success" => "passed",
        "failure" | "error" => "failed",
        "cancelled" => "was cancelled",
        "timed_out" => "failed, as it ran out of time",
        "startup_failure" => "failed, as it could not start",
        "action_required" => "stopped, as it needs an approval on GitHub",
        "skipped" => "was skipped",
        _ => "ended without a verdict",
    }
}

/// `- "rust" failed at the step "cargo clippy"`
fn job_line(job: &Value, conclusion: &str) -> String {
    let step = job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|step| matches!(step["conclusion"].as_str(), Some("failure" | "timed_out" | "cancelled")));
    let step = step.map_or(String::new(), |step| format!(" at the step {}", name(&step["name"])));
    format!("\n- {} {}{step}", name(&job["name"]), word(conclusion))
}

fn more(count: usize) -> String {
    if count > MOST {
        format!("\n- and {} more", count - MOST)
    } else {
        String::new()
    }
}

fn run_of(repo: &str, id: u64, run: Run<'_>) -> Result<Look, Problem> {
    let path = format!("repos/{repo}/actions/runs/{id}");
    let found = gh(&["api", &path], &format!("a run {id} in {repo}"), run)?;
    let what = format!("the GitHub run {} of {repo}", name(&found["name"]));
    if found["status"] != "completed" {
        return Ok(going(&what));
    }
    let conclusion = found["conclusion"].as_str().unwrap_or_default();
    let mut text = format!(
        "{} {}{}: https://github.com/{repo}/actions/runs/{id}",
        upper(&what),
        word(conclusion),
        after(at(&found["run_started_at"]), at(&found["updated_at"]))
    );
    if !passes(conclusion) {
        match gh(&["api", &format!("{path}/jobs?per_page=100")], "its jobs", run) {
            Ok(jobs) => {
                let bad: Vec<(&Value, &str)> = jobs["jobs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|job| Some((job, job["conclusion"].as_str()?)))
                    .filter(|(_, conclusion)| !passes(conclusion))
                    .collect();
                text.extend(bad.iter().take(MOST).map(|(job, conclusion)| job_line(job, conclusion)));
                text.push_str(&more(bad.len()));
            }
            Err(Problem::Failed(why)) => return Err(Problem::Failed(why)),
            Err(Problem::Gone(_)) => text.push_str("\nIts jobs cannot be read."),
        }
    }
    Ok(ended(&what, text))
}

enum Of<'a> {
    Pull(u64),
    Commit(&'a str),
}

const CONTEXTS: &str = "statusCheckRollup{contexts(first:100,after:$after){pageInfo{hasNextPage endCursor} nodes{__typename \
    ... on CheckRun{databaseId name status conclusion startedAt completedAt checkSuite{id status workflowRun{event workflow{name}}}} \
    ... on StatusContext{context state createdAt}}}}";

struct Check {
    /// Its check suite and name. A check that was repeated is there twice in one suite; those of another app, workflow or
    /// run have a suite of their own.
    key: String,
    name: String,
    job: Option<u64>,
    over: bool,
    conclusion: String,
    from: Option<f64>,
    to: Option<f64>,
}

fn check(node: &Value) -> Check {
    let lower = |key: &str| node[key].as_str().unwrap_or_default().to_ascii_lowercase();
    if node["__typename"] == "StatusContext" {
        let (state, name) = (lower("state"), node["context"].as_str().unwrap_or_default());
        return Check {
            key: format!("status\n{name}"),
            name: name.to_owned(),
            job: None,
            over: !matches!(state.as_str(), "pending" | "expected"),
            conclusion: state,
            from: at(&node["createdAt"]),
            to: at(&node["createdAt"]),
        };
    }
    let (suite, name) = (&node["checkSuite"], node["name"].as_str().unwrap_or_default());
    let workflow = &suite["workflowRun"];
    Check {
        key: format!("{}\n{name}", suite["id"]),
        name: name.to_owned(),
        job: node["databaseId"].as_u64().filter(|_| !workflow.is_null()),
        // A workflow makes the check of a job only once the jobs before it have ended.
        over: node["status"] == "COMPLETED" && (workflow.is_null() || suite["status"] == "COMPLETED"),
        conclusion: lower("conclusion"),
        from: at(&node["startedAt"]),
        to: at(&node["completedAt"]),
    }
}

/// Every check of the commit, each once: of its key the one that is not over, else the latest.
fn all_checks(repo: &str, what: &str, of: &Of<'_>, run: Run<'_>) -> Result<Vec<Check>, Problem> {
    let (owner, repo_name) = repo.split_once('/').unwrap_or_default();
    let (given, query) = match of {
        Of::Pull(number) => (
            format!("number={number}"),
            format!(
                "query($owner:String!,$name:String!,$number:Int!,$after:String){{repository(owner:$owner,name:$name){{\
                 pullRequest(number:$number){{commits(last:1){{nodes{{commit{{{CONTEXTS}}}}}}}}}}}}}"
            ),
        ),
        Of::Commit(sha) => (
            format!("sha={sha}"),
            format!(
                "query($owner:String!,$name:String!,$sha:String!,$after:String){{repository(owner:$owner,name:$name){{\
                 object(expression:$sha){{... on Commit{{oid {CONTEXTS}}}}}}}}}"
            ),
        ),
    };
    let (query, owner, repo_name) = (
        format!("query={query}"),
        format!("owner={owner}"),
        format!("name={repo_name}"),
    );
    // -F makes a number of what looks like one: only for the pull request's.
    let flag = if matches!(of, Of::Pull(_)) { "-F" } else { "-f" };
    let mut checks: Vec<Check> = Vec::new();
    let mut after = String::new();
    for _ in 0..PAGES {
        let mut args = vec![
            "api", "graphql", "-f", &query, "-f", &owner, "-f", &repo_name, flag, &given,
        ];
        if !after.is_empty() {
            args.extend(["-f", after.as_str()]);
        }
        let answer = gh(&args, what, run)?;
        let repository = &answer["data"]["repository"];
        let commit = match of {
            Of::Pull(_) => &repository["pullRequest"]["commits"]["nodes"][0]["commit"],
            Of::Commit(_) => &repository["object"],
        };
        if !commit.is_object() {
            return Err(Problem::Gone(format!(
                "GitHub does not have {what}, or this login may not read it."
            )));
        }
        let contexts = &commit["statusCheckRollup"]["contexts"];
        for found in contexts["nodes"].as_array().into_iter().flatten().map(check) {
            match checks.iter_mut().find(|had| had.key == found.key) {
                Some(had) if (!found.over, found.from) >= (!had.over, had.from) => *had = found,
                Some(_) => {}
                None => checks.push(found),
            }
        }
        match contexts["pageInfo"]["endCursor"].as_str() {
            Some(cursor) if contexts["pageInfo"]["hasNextPage"] == true => after = format!("after={cursor}"),
            _ => break,
        }
    }
    Ok(checks)
}

fn checks(repo: &str, what: &str, link: &str, of: &Of<'_>, run: Run<'_>) -> Result<Look, Problem> {
    let all = all_checks(repo, what, of, run)?;
    if all.is_empty() || all.iter().any(|check| !check.over) {
        return Ok(going(what));
    }
    let time = |pick: fn(f64, f64) -> f64, of: fn(&Check) -> Option<f64>| all.iter().filter_map(of).reduce(pick);
    let took = after(time(f64::min, |c| c.from), time(f64::max, |c| c.to));
    let bad: Vec<&Check> = all.iter().filter(|check| !passes(&check.conclusion)).collect();
    let (what_, count) = (upper(what), all.len());
    if bad.is_empty() {
        let text = format!("{what_} have ended{took}, and none of the {count} failed: {link}");
        return Ok(ended(what, text));
    }
    let mut text = format!(
        "{what_} have ended{took}. {} of {count} did not pass: {link}",
        bad.len()
    );
    for check in bad.iter().take(MOST) {
        // The check of a workflow's job has the job's number. Its step is a help: without it the result is told as well.
        let job = check
            .job
            .and_then(|id| gh(&["api", &format!("repos/{repo}/actions/jobs/{id}")], "the job", run).ok());
        let mut shown = job.unwrap_or(Value::Null);
        shown = serde_json::json!({ "name": check.name, "steps": shown["steps"] });
        text.push_str(&job_line(&shown, &check.conclusion));
    }
    text.push_str(&more(bad.len()));
    Ok(ended(what, text))
}

fn gate_job(gate: Option<&str>, ticket: &str, run: Run<'_>) -> Result<(String, Look), Problem> {
    let mut failed = None;
    for gate in GATES
        .iter()
        .copied()
        .filter(|name| gate.is_none_or(|gate| gate == *name))
    {
        let answer = run("gate", &["gate", "status", "--tool", gate]);
        let jobs = match answer.map(|bytes| serde_json::from_slice::<Value>(&bytes)) {
            Ok(Ok(value)) if value["workflows"].is_array() => value,
            Ok(_) => {
                failed = Some("LLM Coordinator gave no readable answer".to_owned());
                continue;
            }
            Err(Error::Offline) => {
                failed = Some("LLM Coordinator did not answer".to_owned());
                continue;
            }
            Err(Error::Refused(why)) => {
                failed = Some(format!("LLM Coordinator said \"{}\"", line(&why)));
                continue;
            }
        };
        let job = jobs["workflows"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|job| job["ticket"] == ticket);
        if let Some(job) = job {
            return Ok((gate.to_owned(), gate_look(gate, ticket, job)));
        }
    }
    Err(match failed {
        Some(why) => Problem::Failed(why),
        None => Problem::Gone(format!(
            "LLM Coordinator does not list the gate job {ticket}. It lists a job that has ended for about an hour; its log tells more."
        )),
    })
}

fn gate_look(gate: &str, ticket: &str, job: &Value) -> Look {
    let short: String = ticket.chars().take(8).collect();
    let what = format!("the gate job {short} ({gate})");
    let phase = job["phase"].as_str().unwrap_or_default();
    if !job["finished_at"].is_number() && !matches!(phase, "COMPLETED" | "FAILED") {
        return going(&what);
    }
    let code = job["workflow_exit_code"].as_i64().or(job["native_exit_code"].as_i64());
    let passed = phase == "COMPLETED" && code.unwrap_or(0) == 0;
    let how = match phase {
        _ if passed => "passed".to_owned(),
        "COMPLETED" | "FAILED" => "failed".to_owned(),
        other => format!("ended as {}", name(&Value::from(other))),
    };
    let took = after(job["started_at"].as_f64(), job["finished_at"].as_f64());
    let mut text = format!("The gate job {ticket} ({gate}) {how}{took}");
    if let Some(code) = code.filter(|_| !passed) {
        text.push_str(&format!(", exit code {code}"));
    }
    text.push('.');
    if let Some(why) = job["failure"].as_str().filter(|why| !passed && !why.trim().is_empty()) {
        text.push_str(&format!(" Its gate says: \"{}\"", line(why)));
    }
    ended(&what, text)
}
