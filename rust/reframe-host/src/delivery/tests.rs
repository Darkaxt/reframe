use super::decide::words;
use super::*;

/// A profile with these threads: the manager m1 and the service thread s1 are owners.
struct Profile(PathBuf);

impl Profile {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("reframe-delivery-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("tasks")).unwrap();
        let profile = Self(dir);
        profile.threads(json!([]));
        profile
    }

    fn threads(&self, workers: Value) {
        let mut threads = vec![
            json!({ "id": "m1", "name": "Lead", "provider": "claude", "parent": null, "status": "busy" }),
            json!({ "id": "s1", "name": "Service", "provider": "claude", "parent": "m1", "role": "service", "status": "busy" }),
            json!({ "id": "r1", "name": "Review", "provider": "claude", "parent": "m1", "role": "reviewer", "status": "busy" }),
        ];
        threads.extend(workers.as_array().unwrap().iter().cloned());
        std::fs::write(self.0.join("threads.json"), json!({ "threads": threads }).to_string()).unwrap();
    }

    fn tasks(&self, owner: &str) -> Tasks {
        Tasks {
            dir: self.0.join("tasks"),
            session_id: owner.into(),
        }
    }

    /// A worker is asked for, and opened when that is let pass.
    fn ask(&self, owner: &str, arguments: Value, issue: ReadIssue<'_>) -> Result<Checked, String> {
        let threads = read_threads(&self.0).unwrap();
        let caller = Caller {
            profile: &self.0,
            owner,
            threads: &threads,
            now_ms: NOW,
        };
        let me = threads.iter().find(|t| field(t, "id") == owner).unwrap();
        let given = arguments["delivers"].as_str().unwrap();
        let checked = opening(&caller, me, &arguments, given, issue)?;
        checked.send(b"{}", &mut |body| {
            self.settle(&serde_json::from_slice(body).unwrap(), true);
            true
        });
        Ok(checked)
    }

    /// What the shell writes once it has carried a request out or refused it (Deliveries.Settle).
    fn settle(&self, posted: &Value, accepted: bool) {
        let mut line = posted["deliveryRecord"].clone();
        if line.is_null() {
            return;
        }
        if !accepted {
            line["events"] = json!([]);
        }
        let file = self.0.join("deliveries.jsonl");
        let mut text = std::fs::read(&file).unwrap_or_default();
        if text.last().is_some_and(|last| *last != b'\n') {
            text.push(b'\n');
        }
        text.extend(format!("{line}\n").bytes());
        std::fs::write(file, text).unwrap();
    }

    fn open(&self, owner: &str, delivers: &str) {
        self.ask(owner, json!({ "delivers": delivers }), &mut never).unwrap();
    }

    fn book(&self, owner: &str) -> Vec<String> {
        let book = Book::open(&self.0, owner).unwrap();
        book.open.iter().map(|open| open.name.clone()).collect()
    }

    /// A tool's call through JSON-RPC, carried out by the shell: its answer, whether it is an error, and what the shell got.
    fn call(&self, owner: &str, tool: &str, arguments: Value) -> (String, bool, Vec<Value>) {
        let called = self.call_unsettled(owner, tool, arguments);
        called.2.iter().for_each(|posted| self.settle(posted, true));
        called
    }

    /// The same while the shell has not come to it yet.
    fn call_unsettled(&self, owner: &str, tool: &str, arguments: Value) -> (String, bool, Vec<Value>) {
        let mut posted = Vec::new();
        let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": arguments } });
        let answer = crate::threads::answer(&message, Some(&self.tasks(owner)), &mut |body| {
            posted.push(serde_json::from_slice(body).unwrap());
            true
        })
        .unwrap();
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (text, result["isError"] == true, posted)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const NOW: i64 = 1_798_600_000_000;

fn never(name: &str) -> Result<Look, String> {
    panic!("{name} must not be looked up")
}

fn still_open(_: &str) -> Result<Look, String> {
    Ok(Look {
        closed: false,
        left: vec!["AC1 It works".into()],
    })
}

fn is_closed(_: &str) -> Result<Look, String> {
    Ok(Look {
        closed: true,
        left: Vec::new(),
    })
}

fn no_answer(_: &str) -> Result<Look, String> {
    Err("GitHub did not answer".into())
}

#[test]
fn another_delivery_waits_and_a_part_of_the_open_one_passes() {
    let profile = Profile::new("one");
    profile.open("m1", "o/r#1");
    profile.threads(json!([
        { "id": "w1", "name": "W1", "parent": "m1", "role": "worker", "status": "idle", "delivers": "o/r#1" },
        { "id": "w3", "name": "W3", "parent": "m1", "role": "worker", "status": "idle", "delivers": "o/r#1", "paused": "2026-12-30T04:13:00+02:00" },
        { "id": "w4", "name": "W4", "parent": "m1", "role": "worker", "status": "idle", "delivers": "o/r#1", "waitsFor": { "text": "the GitHub run \"CI\" of o/r", "since": "2026-12-30T14:05:00+02:00" } },
        { "id": "w2", "name": "W2", "parent": "s1", "role": "worker", "status": "busy", "delivers": "o/r#1" },
    ]));
    let text = profile
        .ask("m1", json!({ "delivers": "o/r#2" }), &mut still_open)
        .unwrap_err();
    for part in [
        "o/r#2 waits",
        "o/r#1 is open since 2026-12-30",
        "Its workers: \"W1\" (idle), \"W3\" (idle, paused), \"W4\" (idle, waits for the GitHub run \"CI\" of o/r).",
        "- AC1 It works",
        "an audit fix, also one with an issue of its own",
        "delivers: \"o/r#1\"",
        "previous: \"released: <version or commit>\"",
        "beside: \"owner: ",
        "\"repair: ",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("W2"), "{text}");
    // Written in another way it is the same one; a record read anew each time, as after a restart.
    for same in ["O/R#1", "https://github.com/o/r/issues/1", " o/r#01 "] {
        let checked = profile.ask("m1", json!({ "delivers": same }), &mut never).unwrap();
        assert_eq!(checked.delivers.as_deref(), Some("o/r#1"));
        assert!(checked.notes.is_empty());
    }
    // It is open without any worker left too, and another owner has its own.
    profile.threads(json!([]));
    assert!(profile
        .ask("m1", json!({ "delivers": "o/r#2" }), &mut still_open)
        .is_err());
    profile.open("s1", "o/r#2");
    assert_eq!(
        (profile.book("m1"), profile.book("s1")),
        (vec!["o/r#1".into()], vec!["o/r#2".into()])
    );
}

#[test]
fn it_ends_with_its_issue_or_by_the_owners_word() {
    let profile = Profile::new("ends");
    profile.open("m1", "o/r#1");
    let text = profile
        .ask("m1", json!({ "delivers": "o/r#2" }), &mut no_answer)
        .unwrap_err();
    assert!(
        text.contains("could not be read (GitHub did not answer), so it counts as open"),
        "{text}"
    );
    for wrong in ["released:", "parked:  ", "done", "o/r#1 released:"] {
        let asked = json!({ "delivers": "o/r#2", "previous": wrong });
        let text = profile.ask("m1", asked, &mut never).unwrap_err();
        assert!(text.contains("released: <version or commit>"), "{text}");
    }
    // The word is enough while GitHub does not answer.
    let asked = json!({ "delivers": "o/r#2", "previous": "Released: 1.4.0" });
    let checked = profile.ask("m1", asked, &mut never).unwrap();
    assert_eq!(
        checked.lines,
        [json!({ "kind": "ended", "delivery": "o/r#1", "for": "o/r#2", "line": "released: 1.4.0" })]
    );
    assert_eq!(profile.book("m1"), ["o/r#2"]);
    // A closed issue ends it without a word, and there is nothing to tell the user.
    let checked = profile
        .ask("m1", json!({ "delivers": "o/r#3" }), &mut is_closed)
        .unwrap();
    assert!(checked.lines.is_empty());
    assert_eq!(profile.book("m1"), ["o/r#3"]);
    // Nothing is in the way: a word that ends nothing is told as that, not refused.
    let asked = json!({ "delivers": "o/r#3", "previous": "parked: later", "beside": "owner: go" });
    let checked = profile.ask("m1", asked, &mut never).unwrap();
    assert_eq!(checked.notes.len(), 2, "{:?}", checked.notes);
    assert!(checked.notes[0].contains("ended nothing"));
    let unused = |line: &str| json!({ "kind": "unused", "delivery": "", "for": "o/r#3", "line": line });
    assert_eq!(checked.lines, [unused("parked: later"), unused("owner: go")]);
    // Its issue was closed just before the exception was asked for (#1036), with one word that counts and one that does not.
    let asked = json!({ "delivers": "o/r#4", "beside": "repair: 1.0 does not start" });
    let checked = profile.ask("m1", asked, &mut is_closed).unwrap();
    assert_eq!((checked.lines.len(), &checked.lines[0]["kind"]), (1, &json!("unused")));
    let asked = json!({ "delivers": "o/r#5", "previous": "released: 4\no/r#8 parked: gone" });
    let checked = profile.ask("m1", asked, &mut never).unwrap();
    assert_eq!(
        checked.lines,
        [
            json!({ "kind": "ended", "delivery": "o/r#4", "for": "o/r#5", "line": "released: 4" }),
            json!({ "kind": "unused", "delivery": "", "for": "o/r#5", "line": "o/r#8 parked: gone" }),
        ]
    );
    assert!(checked.notes[0].contains("o/r#8 parked: gone"), "{:?}", checked.notes);
    assert_eq!(profile.book("m1"), ["o/r#5"]);
}

#[test]
fn the_user_can_ask_for_two_and_each_then_ends_by_name() {
    let profile = Profile::new("two");
    profile.open("m1", "o/r#1");
    let text = profile
        .ask("m1", json!({ "delivers": "o/r#2", "beside": "owner:" }), &mut never)
        .unwrap_err();
    assert!(text.contains("beside is"), "{text}");
    let asked = json!({ "delivers": "o/r#2", "beside": "owner: do both now" });
    let checked = profile.ask("m1", asked, &mut still_open).unwrap();
    assert_eq!(
        checked.lines,
        [json!({ "kind": "owner", "delivery": "o/r#2", "for": "o/r#1", "line": "owner: do both now" })]
    );
    profile.open("m1", "o/r#1");
    profile.open("m1", "o/r#2");
    // One word does not say which of the two it ends, and nothing of it is kept.
    for previous in ["released: 1", "#1 released: 1"] {
        let asked = json!({ "delivers": "o/r#3", "previous": previous });
        let text = profile.ask("m1", asked, &mut still_open).unwrap_err();
        assert!(
            text.contains("o/r#1 is open") && text.contains("o/r#2 is open"),
            "{text}"
        );
        assert_eq!(profile.book("m1").len(), 2);
    }
    // The retry a refusal gives after a partial previous works as it stands, also while GitHub does not answer (#1034).
    let copy = Profile::new("two-retry");
    std::fs::copy(profile.0.join("deliveries.jsonl"), copy.0.join("deliveries.jsonl")).unwrap();
    let asked = json!({ "delivers": "o/r#3", "previous": "#1 released: 1" });
    let text = copy.ask("m1", asked, &mut no_answer).unwrap_err();
    assert_eq!(advised(&text), "  o/r#1 released: 1\n  o/r#2 released: 2", "{text}");
    let asked = json!({ "delivers": "o/r#3", "previous": advised(&text) });
    copy.ask("m1", asked, &mut never).unwrap();
    assert_eq!(copy.book("m1"), ["o/r#3"]);
    let asked = json!({ "delivers": "o/r#3", "previous": "#1 released: 1\no/r#2 parked: waits for a part" });
    let checked = profile.ask("m1", asked, &mut never).unwrap();
    assert_eq!(checked.lines.len(), 2);
    assert_eq!(profile.book("m1"), ["o/r#3"]);
    let parsed = words(Some("App: two released: 1.2")).unwrap();
    let word = &parsed[0];
    assert_eq!(
        (word.named.as_deref(), word.text.as_str()),
        (Some("App: two"), "released: 1.2")
    );
}

/// The lines for previous that a refusal gives, filled in.
fn advised(text: &str) -> String {
    let lines = text.lines().filter(|line| line.starts_with("  o/r#"));
    let lines: Vec<String> = lines.map(|line| line.replace("<version or commit>", "2")).collect();
    lines.join("\n")
}

/// Two are open and the issue of one is closed: what the refusal advises works as it stands (#1034).
#[test]
fn the_advice_works_when_one_of_two_issues_is_closed() {
    let first_closed = |name: &str| {
        if name == "o/r#1" {
            is_closed(name)
        } else {
            still_open(name)
        }
    };
    let start = || {
        let profile = Profile::new("mixed");
        profile.open("m1", "o/r#1");
        let asked = json!({ "delivers": "o/r#2", "beside": "owner: both" });
        profile.ask("m1", asked, &mut still_open).unwrap();
        let asked = json!({ "delivers": "o/r#3" });
        let text = profile.ask("m1", asked, &mut { first_closed }).unwrap_err();
        assert!(!text.contains("o/r#1 is open"), "{text}");
        assert_eq!(advised(&text), "  o/r#2 released: 2", "{text}");
        assert_eq!(profile.book("m1").len(), 2);
        (profile, json!({ "delivers": "o/r#3", "previous": advised(&text) }))
    };
    let (profile, retry) = start();
    let checked = profile.ask("m1", retry, &mut { first_closed }).unwrap();
    assert_eq!(
        (checked.lines.len(), &checked.lines[0]["delivery"]),
        (1, &json!("o/r#2"))
    );
    assert_eq!(profile.book("m1"), ["o/r#3"]);

    // GitHub does not answer the second time: the closed one counts as open, and the next advice names both.
    let (profile, retry) = start();
    let text = profile.ask("m1", retry, &mut no_answer).unwrap_err();
    assert_eq!(advised(&text), "  o/r#1 released: 2\n  o/r#2 released: 2", "{text}");
    let retry = json!({ "delivers": "o/r#3", "previous": advised(&text) });
    profile.ask("m1", retry, &mut no_answer).unwrap();
    assert_eq!(profile.book("m1"), ["o/r#3"]);

    // A line without a name is about the one that remains.
    let (profile, _) = start();
    let asked = json!({ "delivers": "o/r#3", "previous": "parked: waits" });
    let checked = profile.ask("m1", asked, &mut { first_closed }).unwrap();
    assert_eq!(checked.lines[0]["delivery"], "o/r#2");
    assert_eq!(profile.book("m1"), ["o/r#3"]);
}

#[test]
fn a_repair_goes_first_until_it_has_ended() {
    let profile = Profile::new("repair");
    profile.open("m1", "o/r#1");
    let asked = json!({ "delivers": "o/r#9", "beside": "repair: 1.4.0 does not start" });
    let checked = profile.ask("m1", asked, &mut no_answer).unwrap();
    assert_eq!(checked.lines[0]["kind"], "repair");
    profile.open("m1", "o/r#9");
    let text = profile
        .ask("m1", json!({ "delivers": "o/r#1" }), &mut still_open)
        .unwrap_err();
    assert!(
        text.contains("A repair goes first") && text.contains("o/r#9 is open") && !text.contains("\no/r#1 is open"),
        "{text}"
    );
    // The user's word lets the older one go on beside it.
    let other = Profile::new("repair-owner");
    std::fs::copy(profile.0.join("deliveries.jsonl"), other.0.join("deliveries.jsonl")).unwrap();
    let asked = json!({ "delivers": "o/r#1", "beside": "owner: both" });
    other.ask("m1", asked, &mut still_open).unwrap();
    other.open("m1", "o/r#1");
    // Else its end does, by word or by its issue.
    profile
        .ask(
            "m1",
            json!({ "delivers": "o/r#1", "previous": "released: 1.4.1" }),
            &mut never,
        )
        .unwrap();
    assert_eq!(profile.book("m1"), ["o/r#1"]);
}

#[test]
fn a_damaged_or_missing_record_locks_nobody_out() {
    let profile = Profile::new("damaged");
    profile.open("m1", "o/r#1");
    let file = profile.0.join("deliveries.jsonl");
    // A line cut off in the middle, and one that is no text, lose only themselves.
    let mut bytes = std::fs::read(&file).unwrap();
    bytes.extend(b"{\"owner\":\"m1\",\xff\n[1]\n{\"owner\":\"m1\",\"events\":7}\n{\"owner\":\"m1\",\"eve");
    std::fs::write(&file, bytes).unwrap();
    assert_eq!(profile.book("m1"), ["o/r#1"]);
    let asked = json!({ "delivers": "o/r#2", "previous": "parked: waits" });
    profile.ask("m1", asked, &mut never).unwrap();
    assert_eq!(profile.book("m1"), ["o/r#2"]);

    // One that cannot be read or written (here: a folder) refuses nothing, and the answer and the user are told.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let asked = json!({ "delivers": "o/r#3", "previous": "released: 2" });
    let checked = profile.ask("m1", asked, &mut never).unwrap();
    assert_eq!(checked.lines[0]["line"], "released: 2");
    assert!(checked.notes().contains("The delivery was not recorded"));
}

/// A request for a worker, with a brief that is there.
fn worker_for(profile: &Profile, more: Value) -> Value {
    let brief = profile.0.join("brief.md");
    std::fs::write(&brief, "Do it.").unwrap();
    // A named provider reads no quota.
    let mut arguments = json!({ "name": "W", "brief_file": brief.to_str().unwrap(), "prompt": "p", "provider": "claude", "reason": "owner" });
    for (key, value) in more.as_object().unwrap() {
        arguments[key] = value.clone();
    }
    arguments
}

/// The shell took the request and then refused it (a missing folder, a worker limit): nothing began or ended (#1031).
#[test]
fn what_the_shell_refused_changes_nothing() {
    for (tool, reason) in [("request_worker", "owner"), ("open_thread", "service")] {
        for words in [
            json!({ "beside": "repair: 1.0 does not start" }),
            json!({ "previous": "released: 1" }),
        ] {
            let profile = Profile::new("refused");
            profile.open("m1", "A");
            let mut asked = worker_for(&profile, words);
            asked["delivers"] = json!("B");
            asked["reason"] = json!(reason);
            let (_, error, posted) = profile.call_unsettled("m1", tool, asked);
            assert!(!error);
            // Sent, and nothing of it is recorded.
            assert_eq!(profile.book("m1"), ["A"]);
            profile.settle(&posted[0], false);
            assert_eq!(profile.book("m1"), ["A"]);
            let asked = |delivers: &str| worker_for(&profile, json!({ "delivers": delivers, "reason": reason }));
            let (text, error, _) = profile.call("m1", tool, asked("A"));
            assert!(!error, "{text}");
            assert!(profile.call("m1", tool, asked("B")).1);
        }
    }

    // Two are open by the user's word. A refused request parks one, and later work for the other leaves it open.
    let profile = Profile::new("refused-parks");
    profile.open("m1", "A");
    let asked = json!({ "delivers": "B", "beside": "owner: both" });
    profile.ask("m1", asked, &mut never).unwrap();
    profile.threads(json!([
        { "id": "w1", "name": "First", "parent": "m1", "role": "worker", "status": "idle", "delivers": "B" },
    ]));
    let asked = worker_for(&profile, json!({ "delivers": "A", "previous": "B parked: waiting" }));
    let (_, error, posted) = profile.call_unsettled("m1", "request_worker", asked);
    assert!(!error);
    profile.settle(&posted[0], false);
    let asked = worker_for(&profile, json!({ "delivers": "A" }));
    assert!(!profile.call("m1", "request_worker", asked).1);
    assert_eq!(profile.book("m1"), ["A", "B"]);
    let message = json!({ "name": "First", "message": "Go on" });
    let (text, error, _) = profile.call("m1", "message_thread", message);
    assert!(!error, "{text}");

    // A worker stays with its delivery until its message is accepted.
    let profile = Profile::new("refused-moves");
    profile.open("m1", "2.0");
    profile.threads(json!([
        { "id": "w1", "name": "First", "parent": "m1", "role": "worker", "status": "idle", "delivers": "1.0" },
    ]));
    let message = json!({ "name": "First", "message": "Go on", "delivers": "2.0" });
    let moved = || Book::open(&profile.0, "m1").unwrap().moved.contains_key("w1");
    for accepted in [false, true] {
        let (_, error, posted) = profile.call_unsettled("m1", "message_thread", message.clone());
        assert!(!error && !moved());
        profile.settle(&posted[0], accepted);
        assert_eq!(moved(), accepted);
    }
}

/// A second worker for the next delivery, asked for before the shell has settled the first (#1031, #1036).
#[test]
fn a_request_waits_for_the_one_before_it() {
    let start = |tag: &str| {
        let profile = Profile::new(tag);
        profile.open("m1", "A");
        let asked = worker_for(&profile, json!({ "delivers": "B", "previous": "released: 1" }));
        let (_, error, mut posted) = profile.call_unsettled("m1", "request_worker", asked);
        assert!(!error && posted[0]["deliveryLines"].as_array().unwrap().len() == 1);
        (profile, posted.remove(0))
    };
    let next = |profile: &Profile| {
        let asked = worker_for(profile, json!({ "delivers": "B" }));
        profile.call("m1", "request_worker", asked)
    };
    // It is settled while the second one waits; the change goes to the shell with the first one only.
    for accepted in [true, false] {
        let (profile, first) = start("waits");
        let (text, error, posted) = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(PATIENCE / 4);
                profile.settle(&first, accepted);
            });
            next(&profile)
        });
        assert_eq!(error, !accepted, "{text}");
        if accepted {
            assert!(posted[0].get("deliveryLines").is_none() && posted[0].get("deliveryRecord").is_none());
            assert_eq!(profile.book("m1"), ["B"]);
        } else {
            assert!(posted.is_empty() && text.contains("A is open"), "{text}");
            assert_eq!(profile.book("m1"), ["A"]);
        }
    }

    // Not settled in time: ask again. Another thread waits for nothing, and neither does a closing word.
    let (profile, _) = start("never-settled");
    let (text, error, posted) = next(&profile);
    assert!(
        error && posted.is_empty() && text.contains("Ask again in a moment"),
        "{text}"
    );
    profile.open("s1", "C");
    profile.threads(json!([
        { "id": "w0", "name": "Before", "parent": "m1", "role": "worker", "status": "idle" },
        { "id": "w1", "name": "First", "parent": "m1", "role": "worker", "status": "idle", "delivers": "A" },
        { "id": "w2", "name": "Both", "parent": "m1", "role": "worker", "status": "idle" },
        { "id": "w3", "name": "Both", "parent": "m1", "role": "worker", "status": "idle", "delivers": "A" },
    ]));
    // Nor does a worker from before there were deliveries (#1046); one that has a delivery does, also among several.
    for tool in ["message_thread", "wake_thread"] {
        let send = |name: &str| profile.call("m1", tool, json!({ "name": name, "message": "Go on" }));
        let (text, error, posted) = send("Before");
        assert!(!error && posted.len() == 1, "{text}");
        for name in ["First", "Both"] {
            let begun = Instant::now();
            let (text, error, posted) = send(name);
            assert!(
                error && posted.is_empty() && text.contains("Ask again in a moment"),
                "{text}"
            );
            assert!(begun.elapsed() >= PATIENCE);
        }
    }
    let message = |more: Value| {
        let mut arguments = json!({ "name": "First", "message": "Go on" });
        for (key, value) in more.as_object().unwrap() {
            arguments[key] = value.clone();
        }
        profile.call("m1", "message_thread", arguments)
    };
    assert!(message(json!({})).0.contains("Ask again in a moment"));
    assert!(!message(json!({ "expect_report": false })).1);
    // The shell was stopped before it came to it: after a minute it holds nothing up, and nothing has changed.
    let owner = (profile.0.clone(), "m1".to_owned());
    let before = Instant::now().checked_sub(HOLD).unwrap();
    pending().get_mut(&owner).unwrap().at = before;
    assert!(next(&profile).0.contains("A is open"));
    assert!(!message(json!({})).1);
    assert_eq!(profile.book("m1"), ["A"]);
}

/// The shell was done with a request and could not write that down, while the record can still be opened (#1047).
#[test]
fn a_request_that_could_not_be_recorded_holds_nothing_up() {
    let profile = Profile::new("not-written");
    profile.open("m1", "A");
    profile.threads(json!([
        { "id": "w1", "name": "First", "parent": "m1", "role": "worker", "status": "idle", "delivers": "A" },
    ]));
    // What the shell does then, with a handle of its own that it closes (DeliveriesTests.cs); false when no event is there.
    let fail = |posted: &Value| {
        let id = posted["deliveryRecord"]["request"].as_str().unwrap();
        reframe_conpty::event::signal(&event_name(id))
    };
    let change = || {
        let asked = worker_for(&profile, json!({ "delivers": "B", "previous": "released: 1" }));
        profile.call_unsettled("m1", "request_worker", asked)
    };
    let message = || profile.call("m1", "message_thread", json!({ "name": "First", "message": "Go on" }));

    let (_, error, posted) = change();
    assert!(!error);
    assert!(fail(&posted[0]));
    let (text, error, _) = message();
    assert!(!error && text.contains(NOT_WRITTEN), "{text}");
    assert!(!fail(&posted[0]));
    // Told once, and judged by the record as it is.
    assert!(!message().0.contains(NOT_WRITTEN));
    assert_eq!(profile.book("m1"), ["A"]);

    // A newer request is waited for as ever.
    let (_, error, posted) = change();
    assert!(!error);
    let (text, error, _) = message();
    assert!(error && text.contains("Ask again in a moment"), "{text}");
    // It fails too: a request that is then refused says so as well.
    assert!(fail(&posted[0]));
    let asked = worker_for(&profile, json!({ "delivers": "C" }));
    let (text, error, _) = profile.call("m1", "request_worker", asked);
    assert!(
        error && text.contains("A is open") && text.contains(NOT_WRITTEN),
        "{text}"
    );
}

/// The event goes with its request, also when nothing failed (#1047).
#[test]
fn no_event_is_left_of_a_request_that_was_settled_or_not_taken() {
    let profile = Profile::new("no-event");
    let there = |posted: &Value| {
        let id = posted["deliveryRecord"]["request"].as_str().unwrap();
        reframe_conpty::event::signal(&event_name(id))
    };
    let (_, error, posted) =
        profile.call_unsettled("m1", "request_worker", worker_for(&profile, json!({ "delivers": "A" })));
    assert!(!error);
    profile.settle(&posted[0], true);
    let (text, error, _) = profile.call("m1", "request_worker", worker_for(&profile, json!({ "delivers": "A" })));
    assert!(!error && !text.contains(NOT_WRITTEN), "{text}");
    assert!(!there(&posted[0]));

    let asked = worker_for(&profile, json!({ "delivers": "B", "previous": "released: 1" }));
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "request_worker", "arguments": asked } });
    let mut refused = Value::Null;
    let answer = crate::threads::answer(&message, Some(&profile.tasks("m1")), &mut |body| {
        refused = serde_json::from_slice(body).unwrap();
        // It is there while the shell gets the request.
        assert!(there(&refused));
        false
    });
    assert_eq!(answer.unwrap()["result"]["isError"], true);
    assert!(!there(&refused));
}

/// A record that can be read and not added to (#1032).
#[test]
fn a_record_that_cannot_be_added_to_refuses_nothing() {
    let profile = Profile::new("readonly");
    profile.open("m1", "1.0");
    let asked = json!({ "delivers": "2.0", "previous": "parked: waits" });
    profile.ask("m1", asked, &mut never).unwrap();
    profile.threads(json!([
        { "id": "w1", "name": "First", "parent": "m1", "role": "worker", "status": "idle", "delivers": "1.0" },
    ]));
    let worker = worker_for(&profile, json!({ "delivers": "3.0" }));
    let message = json!({ "name": "First", "message": "Go on" });
    // Healthy, both are refused.
    assert!(profile.call("m1", "request_worker", worker.clone()).1);
    assert!(profile.call("m1", "message_thread", message.clone()).1);

    let file = profile.0.join("deliveries.jsonl");
    let healthy = std::fs::metadata(&file).unwrap().permissions();
    let mut readonly = healthy.clone();
    readonly.set_readonly(true);
    std::fs::set_permissions(&file, readonly).unwrap();
    let opened = profile.call("m1", "request_worker", worker);
    let sent = profile.call("m1", "message_thread", message);
    std::fs::set_permissions(&file, healthy).unwrap();
    assert!(
        !opened.1 && opened.0.contains("The delivery was not recorded"),
        "{}",
        opened.0
    );
    assert!(!sent.1 && sent.0.contains("delivery was not checked"), "{}", sent.0);
    assert_eq!(profile.book("m1"), ["2.0"]);
}

#[test]
fn a_name_is_an_issue_where_there_is_a_repository() {
    let book = Book::default();
    let some = |_: &Path| Some("Own/Repo".to_owned());
    let none = |_: &Path| None;
    let full = |given: &str| full_name(given, "", &book, &some);
    assert_eq!(full("#12").as_deref(), Ok("Own/Repo#12"));
    assert_eq!(full("12").as_deref(), Ok("Own/Repo#12"));
    assert_eq!(full("a/b#3").as_deref(), Ok("a/b#3"));
    assert!(full("Version 3").unwrap_err().contains("Own/Repo#number"));
    assert_eq!(full_name("Version  3", "", &book, &none).as_deref(), Ok("Version 3"));
    assert!(full_name("#12", "", &book, &none)
        .unwrap_err()
        .contains("owner/repo#12"));
    for wrong in ["repo#12", "a/b#x", "a\nb", &"n".repeat(101)] {
        assert!(full_name(wrong, "", &book, &none).is_err(), "{wrong}");
    }
}

#[test]
fn the_tools_check_what_hands_work_out() {
    let profile = Profile::new("tools");
    let worker = |name: &str, more: Value| {
        let mut arguments = worker_for(&profile, more);
        arguments["name"] = json!(name);
        arguments
    };
    let (text, error, posted) = profile.call("m1", "request_worker", worker("A", json!({})));
    assert!(error && posted.is_empty() && text.contains("Give delivers"), "{text}");
    let (text, error, posted) = profile.call("m1", "request_worker", worker("A", json!({ "delivers": "1.0" })));
    assert!(!error && text.contains("1.0 is your open delivery"), "{text}");
    assert_eq!(posted[0]["delivers"], "1.0");
    let (text, error, posted) = profile.call("m1", "request_worker", worker("B", json!({ "delivers": "2.0" })));
    assert!(error && posted.is_empty() && text.contains("1.0 is open"), "{text}");
    let (_, error, _) = profile.call("m1", "request_worker", worker("Fix", json!({ "delivers": "1.0" })));
    assert!(!error);
    // A request Reframe did not take opens nothing and ends nothing.
    let asked = worker("B", json!({ "delivers": "2.0", "previous": "released: 1.0" }));
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "request_worker", "arguments": asked } });
    let answer = crate::threads::answer(&message, Some(&profile.tasks("m1")), &mut |_| false).unwrap();
    assert_eq!(answer["result"]["isError"], true);
    assert_eq!(profile.book("m1"), ["1.0"]);

    let thread = |reason: &str, more: Value| {
        let mut arguments = json!({ "name": "T", "prompt": "p", "provider": "claude", "reason": reason });
        for (key, value) in more.as_object().unwrap() {
            arguments[key] = value.clone();
        }
        profile.call("m1", "open_thread", arguments)
    };
    assert!(thread("service", json!({})).0.contains("Give delivers"));
    assert!(thread("service", json!({ "delivers": "2.0" }))
        .0
        .contains("1.0 is open"));
    assert!(!thread("service", json!({ "delivers": "1.0" })).1);
    assert!(!thread("owner", json!({})).1);
    assert!(thread("owner", json!({ "delivers": "2.0" })).1);
    assert!(!thread("reviewer", json!({})).1);
    assert!(thread("reviewer", json!({ "delivers": "1.0" })).1);
    // A reviewer's own workers help its review.
    let (_, error, posted) = profile.call("r1", "request_worker", worker("Count", json!({})));
    assert!(!error && posted[0].get("delivers").is_none());

    let asked = worker("B", json!({ "delivers": "2.0", "previous": "released: 1.0" }));
    let (_, error, posted) = profile.call("m1", "request_worker", asked);
    assert!(!error);
    assert_eq!(posted[0]["deliveryLines"][0]["line"], "released: 1.0");
    assert_eq!(profile.book("m1"), ["2.0"]);
}

#[test]
fn a_message_gives_a_worker_no_work_for_a_delivery_that_has_ended() {
    let profile = Profile::new("message");
    profile.open("m1", "1.0");
    let worker = |id: &str, name: &str, delivers: Value| json!({ "id": id, "name": name, "parent": "m1", "role": "worker", "status": "idle", "delivers": delivers });
    profile.threads(json!([
        worker("w1", "First", json!("1.0")),
        worker("w0", "Before", Value::Null),
        { "id": "x1", "name": "Other", "parent": null, "status": "idle", "delivers": "0.9" },
    ]));
    let send = |tool: &str, name: &str, more: Value| {
        let mut arguments = json!({ "name": name, "message": "Go on" });
        for (key, value) in more.as_object().unwrap() {
            arguments[key] = value.clone();
        }
        profile.call("m1", tool, arguments)
    };
    let passes = |tool: &str, name: &str, more: Value| {
        let (text, error, posted) = send(tool, name, more);
        assert!(!error && posted.len() == 1, "{text}");
        posted[0].clone()
    };
    passes("message_thread", "first", json!({}));
    assert!(send("message_thread", "First", json!({ "delivers": "2.0" })).1);
    let asked = json!({ "delivers": "2.0", "previous": "parked: waits" });
    profile.ask("m1", asked, &mut never).unwrap();

    for tool in ["message_thread", "wake_thread"] {
        let (text, error, posted) = send(tool, "First", json!({}));
        assert!(error && posted.is_empty(), "{text}");
        assert!(
            text.contains("1.0, which has ended (parked: waits)") && text.contains("expect_report: false"),
            "{text}"
        );
    }
    // A closing word, a worker from before, anyone else, and another thread's answer pass.
    let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
    let list = crate::threads::answer(&list, Some(&profile.tasks("m1")), &mut |_| true).unwrap();
    for tool in ["message_thread", "wake_thread"] {
        // What the refusal recommends can be given (#1035), and leaves the worker where it was.
        let tools = list["result"]["tools"].as_array().unwrap();
        let schema = &tools.iter().find(|t| t["name"] == tool).unwrap()["inputSchema"];
        assert_eq!(schema["properties"]["expect_report"]["type"], "boolean");
        assert_eq!(schema["properties"].get("wake").is_some(), tool == "message_thread");
        let posted = passes(tool, "First", json!({ "expect_report": false }));
        assert!(posted["expect_report"] == false && posted.get("deliveryRecord").is_none());
    }
    assert!(send("wake_thread", "First", json!({})).1);
    let posted = passes(
        "message_thread",
        "First",
        json!({ "expect_report": false, "previous": "released: 7" }),
    );
    assert_eq!(posted["deliveryLines"][0]["kind"], "unused");
    passes("message_thread", "Before", json!({}));
    passes("message_thread", "Other", json!({}));
    let (text, _, _) = send("message_thread", "Before", json!({ "delivers": "3.0" }));
    assert!(text.contains("were not used"), "{text}");
    assert_eq!(profile.book("m1"), ["2.0"]);
    // Given to the open one, it belongs to that from then on.
    let posted = passes("message_thread", "First", json!({ "delivers": "2.0" }));
    assert_eq!(
        (&posted["delivers"], &posted["deliveryRecord"]["events"]),
        (
            &json!("2.0"),
            &json!([{ "event": "worker", "delivery": "2.0", "id": "w1" }])
        )
    );
    passes("message_thread", "First", json!({}));

    // While a repair goes first it waits, unless it is given to the repair.
    let asked = json!({ "delivers": "1.0.1", "beside": "repair: 1.0 does not start" });
    profile.ask("m1", asked, &mut never).unwrap();
    let (text, error, _) = send("message_thread", "First", json!({}));
    assert!(error && text.contains("A repair goes first"), "{text}");
    passes("message_thread", "First", json!({ "delivers": "1.0.1" }));
    passes("message_thread", "First", json!({}));
}

/// The same threads as ThreadNamesTests.cs has for the shell (#1033).
#[test]
fn a_threads_own_name_wins_over_a_folders() {
    let threads = [
        json!({ "id": "aaaa1111", "name": "Docs", "named": true, "provider": "claude", "parent": "m1", "status": "ended" }),
        json!({ "id": "bbbb2222", "name": "Docs", "named": false, "provider": "claude", "parent": "m1", "status": "idle" }),
        json!({ "id": "cccc3333", "name": "shop", "named": false, "provider": "claude", "parent": "m1", "status": "idle" }),
    ];
    let ids = |name: &str| -> Vec<&str> {
        let found = reached(&threads, "m1", &json!({ "name": name }));
        found.into_iter().map(|thread| field(thread, "id")).collect()
    };
    assert_eq!(ids("docs"), ["aaaa1111"]);
    assert_eq!(ids("Docs [aaaa]"), ["aaaa1111"]);
    assert!(ids("Docs [bbbb]").is_empty());
    assert_eq!(ids("bbbb2222"), ["bbbb2222"]);
    assert_eq!(ids("Shop"), ["cccc3333"]);

    // So the ended worker is checked, though a thread without a name runs in a folder called like it.
    let profile = Profile::new("names");
    profile.open("m1", "1.0");
    profile
        .ask(
            "m1",
            json!({ "delivers": "2.0", "previous": "parked: waits" }),
            &mut never,
        )
        .unwrap();
    profile.threads(json!([
        { "id": "aaaa1111", "name": "Docs", "named": true, "parent": "m1", "role": "worker", "status": "ended", "delivers": "1.0" },
        { "id": "bbbb2222", "name": "Docs", "named": false, "parent": "m1", "status": "idle" },
    ]));
    for tool in ["message_thread", "wake_thread"] {
        let (text, error, _) = profile.call("m1", tool, json!({ "name": "Docs", "message": "Go on", "wake": true }));
        assert!(error && text.contains("which has ended"), "{text}");
    }
}

#[test]
fn the_tools_say_what_they_take() {
    let mut tools = vec![
        json!({ "name": "request_worker", "inputSchema": { "properties": {}, "required": ["name"] } }),
        json!({ "name": "wake_thread", "inputSchema": { "properties": {}, "required": ["name"] } }),
        json!({ "name": "read_thread", "inputSchema": { "properties": {}, "required": ["name"] } }),
    ];
    add_fields(&mut tools);
    assert_eq!(tools[0]["inputSchema"]["required"], json!(["name", "delivers"]));
    assert_eq!(tools[1]["inputSchema"]["required"], json!(["name"]));
    for (tool, count) in tools.iter().zip([3, 3, 0]) {
        let properties = tool["inputSchema"]["properties"].as_object().unwrap();
        assert_eq!(properties.len(), count);
        for property in properties.values() {
            assert!(property["description"].as_str().unwrap().chars().count() <= 300);
        }
    }
}
