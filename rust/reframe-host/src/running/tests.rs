use std::io::Write;
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use super::claude::Calls;
use super::tasks::Tasks;
use super::*;

/// For the tests of what else the hooks tell.
pub(crate) fn nothing_told() -> Running {
    Running::new(Arc::default(), |_| {}, |_, _| {})
}

/// A thread's lines as Claude Code writes them, one a second from 10:00:00 on.
#[derive(Default)]
struct Claude {
    tasks: Tasks,
    calls: Calls,
    second: i64,
}

const TEN: i64 = 1_798_538_400_000; // 2026-12-29T10:00:00Z

impl Claude {
    fn write(&mut self, mut row: Value) {
        row["timestamp"] = json!(format!(
            "2026-12-29T10:{:02}:{:02}.000Z",
            self.second / 60,
            self.second % 60
        ));
        self.second += 1;
        claude::line(&mut self.tasks, &mut self.calls, format!("{row}\n").as_bytes());
    }

    fn calls(&mut self, name: &str, input: Value, result: Value) {
        self.write(call(name, input));
        self.write(answer(result));
    }

    fn notice(&mut self, notice: &str) {
        self.write(json!({ "type": "queue-operation", "operation": "enqueue", "content": notice }));
    }

    fn stops_with(&mut self, list: Value) {
        self.tasks.listed(list.as_array().unwrap(), TEN + self.second * 1_000);
        self.second += 1;
    }

    fn list(&self) -> Vec<Value> {
        self.tasks.to_json().as_array().unwrap().clone()
    }

    fn ids(&self) -> Vec<String> {
        ids(&self.tasks.to_json())
    }
}

fn ids(work: &Value) -> Vec<String> {
    let id = |entry: &Value| entry["id"].as_str().unwrap().to_owned();
    work.as_array().unwrap().iter().map(id).collect()
}

fn call(name: &str, input: Value) -> Value {
    json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "toolu_1", "name": name, "input": input }] } })
}

fn answer(result: Value) -> Value {
    let content = if result.is_array() {
        result.clone()
    } else {
        json!("done")
    };
    json!({ "type": "user", "toolUseResult": result,
        "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": content }] } })
}

fn ended(id: &str, status: &str, summary: &str) -> String {
    format!(
        "<task-notification>\n<task-id>{id}</task-id>\n<status>{status}</status>\n<summary>{summary}</summary>\n</task-notification>"
    )
}

fn background(id: &str) -> Value {
    json!({ "stdout": "", "backgroundTaskId": id, "backgroundOutputPath": format!("C:/run/claude/x/s/tasks/{id}.output") })
}

#[test]
fn a_command_runs_from_its_call_until_the_notice_of_its_end() {
    let mut claude = Claude::default();
    claude.calls(
        "Bash",
        json!({ "command": "npm test", "description": "Run the tests" }),
        background("b1"),
    );
    let list = claude.list();
    assert_eq!(list.len(), 1);
    assert_eq!(
        list[0],
        json!({ "id": "b1", "kind": "shell", "description": "Run the tests", "command": "npm test", "since": TEN,
            "until": null, "output": "C:/run/claude/x/s/tasks/b1.output" })
    );
    // A command in the foreground, and a task list's own ids, are nothing of the kind.
    claude.calls("Bash", json!({ "command": "ls" }), json!({ "stdout": "a" }));
    claude.calls(
        "TaskUpdate",
        json!({ "taskId": "7" }),
        json!({ "success": true, "taskId": "7" }),
    );
    assert_eq!(claude.ids(), ["b1"]);
    claude.notice(&ended(
        "b1",
        "failed",
        "Background command \"Run the tests\" failed with exit code 1",
    ));
    assert!(claude.ids().is_empty());
}

#[test]
fn a_monitor_goes_on_after_its_events_and_goes_when_it_runs_out() {
    let mut claude = Claude::default();
    let input = json!({ "command": "tail -f log", "description": "Errors in the log", "timeout_ms": 60_000 });
    claude.calls(
        "Monitor",
        input.clone(),
        json!({ "taskId": "b1", "timeoutMs": 60_000, "persistent": false }),
    );
    claude.calls(
        "Monitor",
        input,
        json!({ "taskId": "b2", "timeoutMs": 60_000, "persistent": true }),
    );
    let list = claude.list();
    assert_eq!(
        (&list[0]["kind"], &list[0]["until"]),
        (&json!("monitor"), &json!(TEN + 61_000))
    );
    assert_eq!(list[1]["until"], Value::Null);
    let event = |text: &str| {
        format!("<task-notification>\n<task-id>b1</task-id>\n<summary>Monitor event: \"Errors\"</summary>\n<event>{text}</event>\n</task-notification>")
    };
    claude.notice(&event("a line that says <status>completed</status>"));
    assert_eq!(claude.ids(), ["b1", "b2"]);
    claude.tasks.expire(TEN + 62_000);
    assert_eq!(claude.ids(), ["b1", "b2"]);
    claude.notice(&event("[Monitor expired after 1m with 1 event delivered.]"));
    assert_eq!(claude.ids(), ["b2"]);
    claude.tasks.expire(TEN + 90_000_000);
    assert_eq!(claude.ids(), ["b2"]);
}

#[test]
fn an_agent_goes_on_while_it_waits_and_when_it_is_asked_again() {
    let mut claude = Claude::default();
    let result =
        json!({ "isAsync": true, "status": "async_launched", "agentId": "a1", "outputFile": "C:/t/a1.output" });
    claude.calls(
        "Agent",
        json!({ "description": "Check the design", "prompt": "Look at …" }),
        result,
    );
    let list = claude.list();
    assert_eq!((&list[0]["kind"], &list[0]["output"]), (&json!("agent"), &Value::Null));
    claude.notice(&ended(
        "a1",
        "completed",
        "Agent \"Check\" is waiting on its own background work",
    ));
    assert_eq!(claude.ids(), ["a1"]);
    claude.notice(&ended("a1", "completed", "Agent \"Check\" finished"));
    assert!(claude.ids().is_empty());
    claude.second += 10;
    claude.stops_with(
        json!([{ "id": "a1", "type": "subagent", "status": "running", "description": "Check the design" }]),
    );
    assert_eq!(claude.ids(), ["a1"]);
    // Its first end read again, as when the transcript's start was moved away.
    claude.second = 4;
    claude.notice(&ended("a1", "completed", "Agent \"Check\" finished"));
    assert_eq!(claude.ids(), ["a1"]);
}

#[test]
fn a_tool_call_moved_to_the_background_is_named_after_its_tool() {
    let mut claude = Claude::default();
    let text =
        "MCP tool \"reframe/request_audit\" is still running after 120s; moved to the background as task k06f5dr0a; \
        you'll receive a notification";
    claude.calls(
        "mcp__reframe__request_audit",
        json!({ "prompt": "…" }),
        json!([{ "type": "text", "text": text }]),
    );
    let list = claude.list();
    assert_eq!(
        (
            &list[0]["id"],
            &list[0]["kind"],
            &list[0]["description"],
            &list[0]["command"]
        ),
        (
            &json!("k06f5dr0a"),
            &json!("other"),
            &json!("reframe/request_audit"),
            &Value::Null
        )
    );
    // Another tool's text that only quotes one.
    claude.calls(
        "Read",
        json!({}),
        json!([{ "type": "text", "text": format!("1: {}", text.replace("k06f5dr0a", "k2")) }]),
    );
    assert_eq!(claude.ids(), ["k06f5dr0a"]);
}

#[test]
fn stops_by_the_thread_and_the_notice_of_an_ended_process_end_them() {
    let mut claude = Claude::default();
    for id in ["b1", "b2", "b3"] {
        claude.calls("Bash", json!({ "command": "x" }), background(id));
    }
    claude.calls(
        "TaskStop",
        json!({ "task_id": "b1" }),
        json!({ "message": "Stopped", "task_id": "b1", "task_type": "local_bash" }),
    );
    assert_eq!(claude.ids(), ["b2", "b3"]);
    let quoted = format!("It said: {}", ended("b2", "completed", "x"));
    claude.write(json!({ "type": "user", "message": { "content": quoted } }));
    assert_eq!(claude.ids(), ["b2", "b3"]);
    let both =
        "<task-notification>\n<task-id>b2</task-id>\n<task-id>b3</task-id>\n<status>stopped</status>\n<summary>2 tasks";
    claude.write(json!({ "type": "user", "message": { "content": both } }));
    assert!(claude.ids().is_empty());
}

#[test]
fn after_a_compaction_the_client_names_those_that_go_on() {
    let mut claude = Claude::default();
    claude.write(
        json!({ "type": "attachment", "attachment": { "type": "task_status", "taskId": "b1", "taskType": "local_bash",
        "description": "Watch the runs", "status": "running", "outputFilePath": "C:/none/b1.output",
        "shell": { "command": "bash watch.sh", "kind": "bash" } } }),
    );
    let list = claude.list();
    assert_eq!(
        (&list[0]["description"], &list[0]["command"]),
        (&json!("Watch the runs"), &json!("bash watch.sh"))
    );
}

#[test]
fn the_clients_list_at_the_end_of_a_turn_decides() {
    let mut claude = Claude::default();
    claude.calls("Bash", json!({ "command": "a long one" }), background("b1"));
    claude.calls("Bash", json!({ "command": "x" }), background("b2"));
    let b1 = json!({ "id": "b1", "type": "shell", "status": "running", "description": "a", "command": "a …" });
    let b3 = json!({ "id": "b3", "type": "monitor", "status": "running", "description": "Ticks", "command": "tick" });
    claude.stops_with(json!([b1, b3]));
    // What was known of a task stays as it was told whole; b2 ended without a word; b3 was not seen to start.
    let list = claude.list();
    assert_eq!(claude.ids(), ["b1", "b3"]);
    assert_eq!(list[0]["command"], "a long one");
    assert_eq!(
        (&list[1]["kind"], &list[1]["output"]),
        (
            &json!("monitor"),
            &json!(Path::new("C:/run/claude/x/s/tasks").join("b3.output"))
        )
    );
    // A line read again brings nothing back; one that ended as the list was made is not in it any more.
    claude.second = 3;
    claude.write(answer(background("b2")));
    assert_eq!(claude.ids(), ["b1", "b3"]);
    claude.second = 100;
    claude.notice(&ended("b3", "completed", "x"));
    claude.stops_with(json!([b1, b3]));
    assert_eq!(claude.ids(), ["b1"]);
}

#[test]
fn a_gemini_command_and_timer_run_until_their_message() {
    let mut tasks = Tasks::default();
    let mut write = |row: Value| agy::line(&mut tasks, row.to_string().as_bytes());
    let step = |id: &str, text: &str| {
        json!({ "type": "GENERIC", "status": "RUNNING", "created_at": "2026-12-29T10:00:00Z", "content": format!(
            "Created At: 2026-12-29T10:00:00Z\nTool is running as a background task with task id: c/{id}\nTask Description: {text}\n\
             Task logs are available at: file:///C:/brain/{id}.log\nLog output:\n") })
    };
    let message = |id: &str, text: &str| {
        json!({ "type": "SYSTEM_MESSAGE", "status": "DONE", "created_at": "2026-12-29T10:01:00Z", "content": format!(
            "The following is a <SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-29T10:01:00Z sender=c/{id} priority=LOW content={text}") })
    };
    write(step("task-1", "npm test\nnpm run lint"));
    write(step("task-2", "Timer: 1h30m, Prompt: Check the run"));
    write(message(
        "task-1",
        "Background command is still running after 60s: npm test",
    ));
    let list = tasks.to_json();
    assert_eq!(
        list[0],
        json!({ "id": "c/task-1", "kind": "shell", "description": null, "command": "npm test\nnpm run lint", "since": TEN,
            "until": null, "output": "C:/brain/task-1.log" })
    );
    assert_eq!(
        (&list[1]["description"], &list[1]["until"]),
        (&json!("Check the run"), &json!(TEN + 5_400_000))
    );
    let mut write = |row: Value| agy::line(&mut tasks, row.to_string().as_bytes());
    write(message(
        "task-1",
        "Task id \"c/task-1\" finished with result:\nDuration: 14s",
    ));
    write(message("task-2", "Check the run"));
    assert!(!tasks.any());
}

/// A transcript of a test's own, and what the host is told of the thread.
struct Session {
    folder: PathBuf,
    running: Running,
    told: Receiver<Value>,
    refused: Receiver<(String, Refusal)>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Session {
    fn new() -> Self {
        let folder = std::env::temp_dir().join(format!("reframe-running-{}", crate::files::random_hex(8)));
        std::fs::create_dir_all(&folder).unwrap();
        let (tell, told) = channel();
        let (refuse, refused) = channel();
        let running = Running::new(
            Arc::new(AtomicBool::new(true)),
            move |list| {
                let _ = tell.send(list);
            },
            move |thread, refusal| {
                let _ = refuse.send((thread.to_owned(), refusal));
            },
        );
        Self {
            folder,
            running,
            told,
            refused,
        }
    }

    fn file(&self) -> PathBuf {
        self.folder.join("s.jsonl")
    }

    fn write(&self, row: Value) {
        self.write_at(row, crate::tasks::now_ms());
    }

    fn write_at(&self, mut row: Value, at_ms: i64) {
        row["timestamp"] = json!(iso(at_ms));
        append(&self.file(), &format!("{row}\n"));
    }

    fn hook(&self, event: &str, mut payload: Value) {
        payload["transcript_path"] = json!(self.file());
        self.running.saw("t", event, &payload);
    }

    /// The next list told: that of the thread, as ids.
    fn next(&self) -> Vec<String> {
        let list = self.told.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(list["sessionId"], "t");
        ids(&list["work"])
    }
}

fn append(file: &Path, text: &str) {
    let mut open = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .unwrap();
    open.write_all(text.as_bytes()).unwrap();
}

fn iso(at_ms: i64) -> String {
    let (day, ms) = (at_ms.div_euclid(86_400_000), at_ms.rem_euclid(86_400_000));
    // 2026-12-29 is day 20816; the tests' days are found from there.
    let mut date = (2026, 12, 29);
    for _ in 20_816..day {
        let leap = date.0 % 4 == 0;
        let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        date.2 += 1;
        if date.2 > days[date.1 - 1] {
            date = if date.1 == 12 {
                (date.0 + 1, 1, 1)
            } else {
                (date.0, date.1 + 1, 1)
            };
        }
    }
    let seconds = ms / 1_000;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        date.0,
        date.1,
        date.2,
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60,
        ms % 1_000
    )
}

#[test]
fn a_task_is_told_as_it_starts_and_as_it_ends_without_another_hook() {
    let session = Session::new();
    session.write(answer(background("before")));
    session.hook("SessionStart", json!({ "source": "resume" }));
    // What an earlier process of the client ran is gone; an empty list says that it is followed.
    assert!(session.next().is_empty());
    session.hook("PostToolUse", json!({}));
    session.write(answer(background("b1")));
    assert_eq!(session.next(), ["b1"]);
    assert_eq!(session.running.list()["sessions"][0]["work"][0]["id"], "b1");
    session
        .write(json!({ "type": "queue-operation", "operation": "enqueue", "content": ended("b1", "completed", "x") }));
    assert!(session.next().is_empty());
}

#[test]
fn a_transcript_whose_start_was_moved_away_is_read_on() {
    let session = Session::new();
    session.hook("SessionStart", json!({ "source": "startup" }));
    assert!(session.next().is_empty());
    session.write(answer(background("b1")));
    session.write(answer(background("b2")));
    session.hook(
        "Stop",
        json!({ "background_tasks": [{ "id": "b1", "type": "shell" }, { "id": "b2", "type": "shell" }] }),
    );
    // A look between the two lines may tell of the first alone.
    while session.next().len() < 2 {}
    let lines = std::fs::read_to_string(session.file()).unwrap();
    let rest = lines.split_once('\n').unwrap().1.to_owned();
    std::fs::write(session.file(), rest).unwrap();
    session
        .write(json!({ "type": "queue-operation", "operation": "enqueue", "content": ended("b1", "completed", "x") }));
    assert_eq!(session.next(), ["b2"]);
}

#[test]
fn a_thread_first_heard_of_in_mid_turn_is_read_from_its_start_but_not_what_is_older_than_the_host() {
    let session = Session::new();
    session.write_at(answer(background("old")), crate::tasks::now_ms() - 60_000);
    session.write_at(answer(background("b1")), crate::tasks::now_ms() + 1_000);
    session.hook("StatusLine", json!({}));
    assert_eq!(session.next(), ["b1"]);
    session.running.gone("t");
    assert!(session.next().is_empty());
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !session.running.list()["sessions"].as_array().unwrap().is_empty() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn an_output_is_found_in_the_clients_own_temporary_folder_also_when_that_is_made_later() {
    let session = Session::new();
    let runtime = session.folder.join("runtime");
    let env = json!({ "Path": "x", "Temp": runtime });
    session.running.starts("t", env.as_object().unwrap());
    session.write(json!({ "type": "user" }));
    session.hook(
        "Stop",
        json!({ "background_tasks": [{ "id": "m1", "type": "monitor" }] }),
    );
    let next = || session.told.recv_timeout(Duration::from_secs(20)).unwrap()["work"][0].clone();
    assert_eq!(next()["output"], Value::Null);
    let tasks = runtime.join("claude").join("project").join("s").join("tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    assert_eq!(next()["output"], json!(tasks.join("m1.output")));
}

#[test]
fn a_refusal_for_the_limit_is_handed_on_from_the_transcript_and_from_agys_stop() {
    let session = Session::new();
    session.hook("SessionStart", json!({ "source": "startup" }));
    session.write(refused_line());
    let next = || session.refused.recv_timeout(Duration::from_secs(20)).unwrap();
    let line = std::fs::read(session.file()).unwrap();
    assert_eq!(next(), ("t".to_owned(), refusal::in_transcript(&line).unwrap()));
    let error = "Individual quota reached. Resets in 34m42s.";
    session.hook("Stop", json!({ "reframe_agy": true, "error": error }));
    assert_eq!(next().0, "t");
}

#[test]
fn what_the_client_writes_before_its_start_is_worked_in_is_not_skipped() {
    let mut session = Session::new();
    // The follower comes to the start only after the lines below.
    let (tells, received) = channel();
    session.running.tells = tells;
    session.write(answer(background("old")));
    session.hook("SessionStart", json!({ "source": "resume" }));
    session.write(answer(background("b1")));
    session.write(answer(background("b2")));
    let end = ended("b1", "completed", "x");
    session.write(json!({ "type": "queue-operation", "operation": "enqueue", "content": end }));
    session.write(refused_line());
    let (tell, told) = channel();
    let (refuse, refused) = channel();
    let tellers = Tellers {
        told: Box::new(move |list| drop(tell.send(list))),
        refused: Box::new(move |thread, _| drop(refuse.send(thread.to_owned()))),
    };
    let follower = Follower::new(Arc::default(), Lists::default(), tellers, 0);
    std::thread::spawn(move || follower.follow(&received));
    session.told = told;
    assert!(session.next().is_empty(), "the start itself");
    assert_eq!(session.next(), ["b2"]);
    let wait = Duration::from_secs(20);
    assert_eq!(refused.recv_timeout(wait).unwrap(), "t");
    // Its last lines, written just before the process ends.
    session.write(refused_line());
    session.running.gone("t");
    assert_eq!(refused.recv_timeout(wait).unwrap(), "t");
}

fn refused_line() -> Value {
    let limits = json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": 1 });
    json!({ "type": "assistant", "isApiErrorMessage": true, "error": "rate_limit", "quotaLimits": limits })
}
