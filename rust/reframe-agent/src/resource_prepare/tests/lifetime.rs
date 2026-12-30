//! What survives a preparation or a command and what does not: retries, the status after a release, changed models and
//! settings or instructions, resources that disappear, and a console session that was not set up yet (#1000,
//! #1005–#1007, #1011, #1020, #1022).
use super::*;
use crate::resource_prepare::retry::RETRY;

const TEMPLATES: &str = "ListMcpResourceTemplatesTool";
/// Logs its start and every request with its cursor. With `$fails` page two of that many traversals is an error.
const PAGED: &str = r#"
$out = [Console]::Out
[IO.File]::AppendAllText($log, "start`n")
while ($null -ne ($line = [Console]::ReadLine())) {
    $rpc = $line | ConvertFrom-Json
    if ($rpc.method -eq 'notifications/initialized') { continue }
    $cursor = $rpc.params.cursor
    [IO.File]::AppendAllText($log, "$($rpc.method) $cursor".Trim() + "`n")
    if ($cursor) {
        $fails--
        $out.WriteLine('{"jsonrpc":"2.0","id":' + $rpc.id + ',"error":{"code":-32000,"message":"private server words"}}')
        $out.Flush()
        continue
    }
    $next = if ($fails -gt 0) { ',"nextCursor":"p2"' } else { '' }
    $result = switch ($rpc.method) {
        'initialize' { '{"protocolVersion":"2025-03-26","capabilities":{"resources":{}}}' }
        'resources/list' { '{"resources":[{"name":"row","uri":"x:' + $name + '"}]' + $next + '}' }
        'resources/templates/list' { '{"resourceTemplates":[{"name":"row","uriTemplate":"x:' + $name + '/{id}"}]' + $next + '}' }
        default { exit 3 }
    }
    $out.WriteLine('{"jsonrpc":"2.0","id":' + $rpc.id + ',"result":' + $result + '}')
    $out.Flush()
}
"#;

/// Two servers, of which `bad` fails in its first `fails` traversals.
fn pair(fails: usize) -> Desk {
    let desk = Desk::new();
    let server = |name: &str, fails: usize| {
        let log = desk.dir.path().join(name);
        let script = format!(
            "$log = '{}'\n$name = '{name}'\n$fails = {fails}\n{PAGED}",
            log.display()
        );
        json!({"command":"pwsh","args":["-NoProfile","-NonInteractive","-Command",script]})
    };
    let servers = json!({"good":server("good", 0),"bad":server("bad", fails)});
    desk.write("config.json", &json!({ "mcpServers": servers }).to_string());
    desk
}

fn log(desk: &Desk, server: &str) -> Vec<String> {
    let log = fs::read_to_string(desk.dir.path().join(server)).unwrap_or_default();
    log.lines().map(str::to_owned).collect()
}

/// One command as the host runs it.
fn turn(desk: &mut Desk, prompt: &str) -> Result<(), String> {
    turn_until(desk, prompt, &Arc::default())
}

fn turn_until(desk: &mut Desk, prompt: &str, cancel: &Arc<AtomicBool>) -> Result<(), String> {
    let Some(mut session) = desk.send(prompt, cancel)? else {
        return Ok(());
    };
    let result = session.turn_with_images(prompt, &mut Attachments::default(), &mut desk.ui);
    desk.life.close_turn(session);
    result
}

#[test]
fn only_the_failed_server_is_retried_on_its_connection_and_the_status_outlives_the_release() {
    let (templates, second) = ("resources/templates/list", "resources/templates/list p2");
    for console in [false, true] {
        let mut desk = pair(1);
        let mut session = console.then(|| desk.console());
        let mut enter = |desk: &mut Desk, prompt: &str| match &mut session {
            Some(session) => desk.enter(session, prompt),
            None => turn(desk, prompt),
        };
        enter(&mut desk, "/mcp templates").unwrap();
        assert_eq!(desk.ui.asked, [SETUP, TEMPLATES, RETRY, TEMPLATES], "{console}");
        assert_eq!(log(&desk, "good"), ["start", "initialize", templates]);
        assert_eq!(log(&desk, "bad"), ["start", "initialize", templates, second, templates]);
        let shown = desk.ui.shown.last().unwrap();
        assert!(
            shown.contains("bad: complete") && shown.contains("x:bad/{id}"),
            "{shown}"
        );
        assert!(shown.contains("x:good/{id}") && !shown.contains("private server words"));

        let asked = desk.ui.asked.len();
        let requests = (log(&desk, "good"), log(&desk, "bad"));
        enter(&mut desk, "/mcp status").unwrap();
        let shown = desk.ui.shown.last().unwrap();
        for server in ["good", "bad"] {
            assert!(
                shown.contains(&format!("{server}: disconnected; last known: ")),
                "{shown}"
            );
        }
        assert_eq!(shown.matches("templates loaded (1)").count(), 2, "{shown}");
        assert_eq!(desk.ui.asked.len(), asked);
        assert_eq!((log(&desk, "good"), log(&desk, "bad")), requests);

        // The next command neither reuses the connections nor the approval.
        enter(&mut desk, "/mcp templates good").unwrap();
        assert_eq!(desk.ui.asked[asked..], [SETUP, TEMPLATES], "{console}");
        assert_eq!(
            log(&desk, "good"),
            ["start", "initialize", templates].repeat(2),
            "{console}"
        );

        // The same names with other settings are not the servers these results came from.
        change(&desk.config);
        enter(&mut desk, "/mcp status").unwrap();
        let shown = desk.ui.shown.last().unwrap();
        assert!(
            !shown.contains("loaded") && shown.contains("settings changed"),
            "{shown}"
        );
    }
}

#[test]
fn a_retry_needs_the_choice_and_the_approval_and_ends_with_a_cancellation() {
    // Declined: the first result stays, and its failure is still known after the release.
    let mut desk = pair(1);
    desk.ui.answer = Box::new(|name| name != RETRY);
    turn(&mut desk, "/mcp templates").unwrap();
    assert_eq!(desk.ui.asked, [SETUP, TEMPLATES, RETRY]);
    assert!(desk.ui.shown.last().unwrap().contains("Incomplete"));
    assert_eq!(log(&desk, "bad").len(), 4);
    turn(&mut desk, "/mcp status").unwrap();
    let shown = desk.ui.shown.last().unwrap();
    assert!(shown.contains("templates error, last error: json rpc"), "{shown}");

    // The choice alone does not approve the operation.
    let mut desk = pair(1);
    let mut lists = 0;
    desk.ui.answer = Box::new(move |name| {
        lists += usize::from(name == TEMPLATES);
        name != TEMPLATES || lists == 1
    });
    turn(&mut desk, "/mcp templates").unwrap();
    assert_eq!(desk.ui.asked, [SETUP, TEMPLATES, RETRY, TEMPLATES]);
    assert_eq!(log(&desk, "bad").len(), 4);

    let mut desk = pair(1);
    let cancel = Arc::<AtomicBool>::default();
    let flag = cancel.clone();
    desk.ui.answer = Box::new(move |name| {
        if name == RETRY {
            flag.store(true, Ordering::Release);
        }
        name != RETRY
    });
    assert!(turn_until(&mut desk, "/mcp templates", &cancel).is_err());
    assert_eq!(desk.ui.asked, [SETUP, TEMPLATES, RETRY]);
    assert_eq!(log(&desk, "bad").len(), 4);
}

#[test]
fn a_partial_preparation_leads_to_the_named_list_on_the_held_connection() {
    let mut desk = pair(2);
    turn(&mut desk, "/mcp prepare").unwrap();
    let shown = desk.ui.shown.last().unwrap();
    assert!(
        shown.contains("/mcp list bad") && !shown.contains("reconnect"),
        "{shown}"
    );
    // It fails once more, and the retry is offered in the same command.
    turn(&mut desk, "/mcp list bad").unwrap();
    assert_eq!(desk.ui.asked, [SETUP, LIST, LIST, RETRY, LIST]);
    let (first, second) = ("resources/list", "resources/list p2");
    assert_eq!(
        log(&desk, "bad"),
        ["start", "initialize", first, second, first, second, first]
    );
    assert_eq!(log(&desk, "good"), ["start", "initialize", first]);
    assert!(desk.ui.shown.last().unwrap().contains("x:bad"));
    assert!(!desk.life.holds_resources());
}

#[test]
fn passive_commands_of_an_idle_client_open_nothing() {
    for (manual, console) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut desk = Desk::new();
        desk.ui.manual = manual;
        let provider = provider();
        let mut session =
            console.then(|| Session::open(desk.dir.path(), &desk.path, true, provider, Arc::default()).unwrap());
        for (prompt, expected) in [
            ("/mcp", "docs: not started"),
            ("/mcp status", "docs: not started"),
            ("/mcp help", "/mcp prepare reconnect"),
            ("/mcp read docs", "Unknown or incomplete"),
        ] {
            match &mut session {
                Some(session) => desk.enter(session, prompt).unwrap(),
                None => assert!(desk.send(prompt, &Arc::default()).unwrap().is_none()),
            }
            let shown = desk.ui.shown.last().unwrap();
            assert!(shown.contains(expected), "{prompt}: {shown}");
        }
        if !manual {
            for prompt in ["/mcp list", "/mcp read docs x:a", "/mcp prepare", "/mcp discard"] {
                let refused = match &mut session {
                    Some(session) => desk.enter(session, prompt).is_err(),
                    None => desk.send(prompt, &Arc::default()).is_err(),
                };
                assert!(refused, "{prompt}");
            }
        }
        assert!(desk.ui.asked.is_empty() && desk.requests().is_empty());
        assert!(!desk.life.needs_finish());
        desk.life.finish("other").unwrap();
    }
}

#[test]
fn a_cold_console_session_is_set_up_once_by_the_first_input_that_needs_it() {
    let mut desk = Desk::new();
    let mut value: Value = serde_json::from_slice(&fs::read(&desk.config).unwrap()).unwrap();
    let hook = |file: &str| json!([{"hooks":[{"type":"command","command":format!("cat >> {file}")}]}]);
    value["hooks"] = json!({"SessionStart":hook("starts"),"SessionEnd":hook("ends")});
    desk.write("config.json", &value.to_string());
    let starts = desk.dir.path().join("starts");
    let mut session = Session::open(desk.dir.path(), &desk.path, true, provider(), Arc::default()).unwrap();

    desk.enter(&mut session, "/jobs").unwrap();
    desk.ui.refuse_setup = true;
    for prompt in ["/status", "/mcp prepare"] {
        assert!(desk.enter(&mut session, prompt).is_err(), "{prompt}");
    }
    assert_eq!(desk.ui.asked, [SETUP_END, SETUP_END], "a refusal is not final");
    assert!(!starts.exists() && desk.requests().is_empty() && !desk.life.needs_finish());

    desk.ui.refuse_setup = false;
    desk.enter(&mut session, "/mcp prepare").unwrap();
    let once = fs::read(&starts).unwrap();
    desk.enter(&mut session, "/status").unwrap();
    desk.enter(&mut session, "/mcp list").unwrap();
    assert_eq!(desk.ui.asked[2..], [SETUP_END, LIST, SETUP_END, LIST]);
    assert_eq!(fs::read(&starts).unwrap(), once, "the start hook ran once");

    // The session of another conversation is not adopted.
    let path = desk.dir.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut other = Session::open(desk.dir.path(), &path, false, provider(), Arc::default()).unwrap();
    assert!(desk.enter(&mut other, "/mcp help").is_err());
    assert!(!desk.dir.path().join("ends").exists());
    desk.life.finish("other").unwrap();
    assert!(desk.dir.path().join("ends").exists());
}

#[test]
fn a_failed_start_hook_is_neither_repeated_nor_ignored() {
    let mut desk = Desk::new();
    let mut value: Value = serde_json::from_slice(&fs::read(&desk.config).unwrap()).unwrap();
    let command = "cat >> starts; exit 2";
    value["hooks"] = json!({"SessionStart":[{"hooks":[{"type":"command","command":command}]}]});
    desk.write("config.json", &value.to_string());
    let mut session = Session::open(desk.dir.path(), &desk.path, true, provider(), Arc::default()).unwrap();
    let first = desk.enter(&mut session, "/status").unwrap_err();
    let ran = fs::read(desk.dir.path().join("starts")).unwrap();
    for prompt in ["/status", "/mcp prepare", "/mcp list"] {
        assert_eq!(desk.enter(&mut session, prompt).unwrap_err(), first, "{prompt}");
    }
    desk.enter(&mut session, "/mcp help").unwrap();
    assert_eq!(desk.ui.asked, [SETUP]);
    assert_eq!(fs::read(desk.dir.path().join("starts")).unwrap(), ran);
    assert!(session.extensions.connected(&session.cancel).is_empty());
}

#[test]
fn another_effort_or_model_ends_a_preparation_but_an_alias_of_the_same_does_not() {
    let other = |model: &str, effort: Option<&str>| Provider::new("chatgpt", model, effort.map(str::to_owned)).unwrap();
    for (next, kept) in [
        (other("gpt-5.6-sol", Some("high")), true),
        (other("codexplan", Some("low")), false),
        (other("gpt-5.5", None), false),
    ] {
        let mut desk = Desk::new();
        turn(&mut desk, "/mcp prepare").unwrap();
        let input = TurnInput {
            prompt: "hello",
            root: desk.dir.path(),
            path: &desk.path,
            provider: next,
            cancel: Arc::default(),
            config: Some(&desk.config),
        };
        let session = desk.life.open_input(input, &mut desk.ui).unwrap().unwrap();
        let asked: &[&str] = if kept { &[SETUP, LIST] } else { &[SETUP, LIST, SETUP] };
        assert_eq!(desk.ui.asked, asked);
        assert_eq!(desk.ui.last_state(), "none");
        drop(session);

        // The host checks it before it lets a queued message wait.
        turn(&mut desk, "/mcp prepare").unwrap();
        desk.life.release_unless(&other("codexplan", None));
        assert!(desk.life.holds_resources());
        desk.life.release_unless(&other("codexplan", Some("low")));
        assert!(!desk.life.holds_resources());
    }

    let mut desk = Desk::new();
    let mut session = desk.console();
    desk.enter(&mut session, "/mcp prepare").unwrap();
    desk.enter(&mut session, "/effort low").unwrap();
    assert_eq!(session.resource_suggestions("")["state"], "none");
    assert!(session.extensions.connected(&session.cancel).is_empty());
}

#[test]
fn completion_ends_with_the_approved_settings_or_instructions_and_starts_nothing() {
    let changes = ["settings", "CLAUDE.md", "AGENTS.md", "oversized", "removed"];
    for (console, change_of) in changes.into_iter().flat_map(|change| [(false, change), (true, change)]) {
        let case = format!("console {console}, {change_of}");
        let mut desk = Desk::new();
        desk.write("AGENTS.md", "approved");
        let mut session = console.then(|| desk.console());
        match &mut session {
            Some(session) => desk.enter(session, "/mcp prepare").unwrap(),
            None => turn(&mut desk, "/mcp prepare").unwrap(),
        }
        let mut complete = |desk: &mut Desk| match &mut session {
            Some(session) => session.resource_suggestions("alph"),
            None => desk.life.resource_suggestions("alph"),
        };
        assert_eq!(complete(&mut desk)["items"].as_array().unwrap().len(), 1, "{case}");
        match change_of {
            "settings" => change(&desk.config),
            "oversized" => desk.write("AGENTS.md", &oversized()),
            "removed" => fs::remove_file(desk.dir.path().join("AGENTS.md")).unwrap(),
            file => desk.write(file, "changed"),
        }
        // The same call answers when a row is chosen.
        let found = complete(&mut desk);
        assert_eq!(
            (&found["state"], &found["items"]),
            (&json!("none"), &json!([])),
            "{case}"
        );
        assert!(found["text"].as_str().unwrap().contains("changed"), "{case}");
        assert!(!desk.life.holds_resources(), "{case}");
        eventually("the server ends", || {
            let lock = fs::OpenOptions::new().write(true).open(&desk.ui.lock);
            lock.is_ok()
        });
        assert_eq!(desk.ui.asked, [SETUP, LIST], "{case}");
        assert_eq!(desk.requests(), ["initialize", "resources/list"], "{case}");
    }
}

/// One byte more than the instructions of a workspace may have.
fn oversized() -> String {
    "x".repeat(1024 * 1024 + 1)
}

#[test]
fn the_console_follows_changed_instructions_only_after_a_new_setup_approval() {
    let mut desk = Desk::new();
    desk.write("AGENTS.md", "first rules");
    let mut session = desk.console();
    desk.enter(&mut session, "/mcp prepare").unwrap();
    desk.write("AGENTS.md", "second rules");
    desk.ui.refuse_setup = true;
    for prompt in ["hello @docs:x:a", "/mcp list", "/mcp prepare"] {
        let asked = desk.ui.asked.len();
        assert!(desk.enter(&mut session, prompt).is_err(), "{prompt}");
        assert_eq!(desk.ui.asked[asked..], [SETUP], "{prompt}");
        assert_eq!(desk.ui.last_state(), "none", "{prompt}");
        assert!(session.extensions.connected(&session.cancel).is_empty(), "{prompt}");
        assert!(session.system.contains("first rules") && !session.system.contains("second rules"));
    }

    // Nothing is asked for instructions that could not be used.
    desk.ui.refuse_setup = false;
    let asked = desk.ui.asked.len();
    desk.write("AGENTS.md", &oversized());
    for prompt in ["/mcp list", "/mcp prepare"] {
        assert!(desk.enter(&mut session, prompt).is_err(), "{prompt}");
    }
    assert_eq!(desk.ui.asked.len(), asked);
    assert_eq!(desk.requests(), ["initialize", "resources/list"]);

    desk.write("AGENTS.md", "second rules");
    desk.enter(&mut session, "/mcp prepare").unwrap();
    assert_eq!(desk.ui.asked[asked..], [SETUP, LIST]);
    assert_eq!(session.resource_suggestions("")["state"], "ready");
    assert!(session.system.contains("second rules") && !session.system.contains("first rules"));

    // A change while the listing waits for its approval ends the preparation it was meant for.
    let file = desk.dir.path().join("AGENTS.md");
    desk.ui.during = Box::new(move || fs::write(&file, "third rules").is_ok());
    assert!(desk.enter(&mut session, "/mcp prepare").is_err());
    assert_eq!(desk.ui.last_state(), "none");
    assert!(session.extensions.connected(&session.cancel).is_empty());
}

#[test]
fn servers_of_an_ordinary_console_setup_are_not_used_after_the_instructions_changed() {
    let mut desk = Desk::new();
    let mut session = desk.console();
    desk.write("AGENTS.md", "changed");
    let context = session.resource_mentions("see @docs:x:a", &mut desk.ui).unwrap();
    assert!(
        context.contains("instructions changed since they were approved"),
        "{context}"
    );
    assert_eq!(desk.ui.asked, [SETUP]);
    desk.enter(&mut session, "/mcp list").unwrap();
    assert_eq!(desk.ui.asked, [SETUP, SETUP, LIST]);
}

#[test]
fn every_direct_console_command_ends_its_servers_also_when_it_fails() {
    for (prompt, refused, succeeds) in [
        ("/mcp list", false, true),
        ("/mcp read docs x:a", false, true),
        ("/mcp list", true, false),
        ("/mcp read docs x:a", true, false),
        ("/mcp list missing", false, false),
    ] {
        let case = format!("{prompt}, refused {refused}");
        let mut desk = Desk::new();
        let mut session = desk.console();
        desk.ui.answer = Box::new(move |_| !refused);
        let result = desk.enter(&mut session, prompt);
        assert_eq!(result.is_ok(), succeeds, "{case}: {result:?}");
        assert!(session.extensions.connected(&session.cancel).is_empty(), "{case}");

        let asked = desk.ui.asked.len();
        desk.enter(&mut session, "/mcp status").unwrap();
        let shown = desk.ui.shown.last().unwrap();
        assert!(shown.contains("MCP servers are not running"), "{case}: {shown}");
        if succeeds {
            assert!(shown.contains("docs: disconnected; last known: "), "{case}: {shown}");
        }
        assert_eq!(desk.ui.asked.len(), asked, "{case}");
        desk.ui.answer = Box::new(|_| true);
        desk.enter(&mut session, "/mcp list").unwrap();
        assert_eq!(desk.ui.asked[asked..], [SETUP, LIST], "{case}");
    }
}

#[test]
fn a_chosen_resource_that_disappears_is_never_replaced_by_a_shorter_neighbour() {
    let rows = |uris: &[&str]| {
        let rows: Vec<_> = uris.iter().map(|uri| json!({"name":"row","uri":uri})).collect();
        json!({ "resources": rows }).to_string()
    };
    let chosen = "see @docs:x:item/ and @docs:x:item. and @docs:x:item.) or @docs:x:itemé";
    // The list changes while it is prepared, or the draft outlives its preparation.
    for (console, changes) in [(false, true), (false, false), (true, true), (true, false)] {
        let case = format!("console {console}, changes {changes}");
        let mut desk = Desk::new();
        // The console code page of the server does not matter for ASCII.
        let all = rows(&["x:item/", "x:item", "x:item.", "x:itemé"]).replace('é', "\\u00e9");
        desk.write("log.list", &all);
        if changes {
            desk.write("log.then", "change");
        }
        let mut held = console.then(|| desk.console());
        match &mut held {
            Some(session) => desk.enter(session, "/mcp prepare").unwrap(),
            None => turn(&mut desk, "/mcp prepare").unwrap(),
        }
        desk.write("log.list", &rows(&["x:item"]));
        if changes {
            desk.write("log.go", "");
            eventually("the change arrives", || {
                let status = match &mut held {
                    Some(session) => session.resource_suggestions(""),
                    None => desk.life.resource_suggestions(""),
                };
                status["state"] == "changed"
            });
            fs::remove_file(desk.dir.path().join("log.then")).unwrap();
        } else {
            match &mut held {
                Some(session) => {
                    desk.enter(session, "/mcp discard").unwrap();
                    desk.enter(session, "/mcp prepare").unwrap();
                }
                None => turn(&mut desk, "/mcp discard").unwrap(),
            }
        }
        let mut session = match held {
            Some(session) => session,
            None => desk.send(chosen, &Arc::default()).unwrap().unwrap(),
        };
        let context = session.resource_mentions(chosen, &mut desk.ui).unwrap();
        assert_eq!(context.matches("was NOT attached").count(), 4, "{case}: {context}");
        assert!(!context.contains("alpha text"), "{case}");
        assert!(!desk.ui.asked.iter().any(|name| name == READ), "{case}");
        assert!(!desk.requests().iter().any(|line| line.contains("read")), "{case}");

        // Prose around a reference that was never offered in that form still works.
        let context = session.resource_mentions("(see @docs:x:item),", &mut desk.ui).unwrap();
        assert!(context.contains("alpha text"), "{case}: {context}");
        assert_eq!(desk.requests().last().unwrap(), "resources/read x:item", "{case}");
    }
}
