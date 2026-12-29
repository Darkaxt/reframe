use super::*;

const HELPERS: [&str; 3] = [
    "ListMcpResourcesTool",
    "ListMcpResourceTemplatesTool",
    "ReadMcpResourceTool",
];

#[test]
fn strict_agent_preserves_default_and_empty_selections() {
    let transformed = crate::codex_schema::tools(&[agent_schema()]);
    let schema = &transformed[0]["parameters"];
    assert!(schema["required"].as_array().unwrap().contains(&json!("tools")));
    assert_eq!(schema["properties"]["tools"]["type"], json!(["array", "null"]));
    for input in [json!({}), json!({"tools":null}), json!({"tools":["*"]})] {
        assert!(Surface::Explore(&input).accepts("LSP"));
        for tool in HELPERS {
            assert!(Surface::Explore(&input).accepts(tool));
            assert!(Surface::Wrapper.accepts(tool));
            assert!(Surface::Parent.accepts(tool));
        }
        assert!(!Surface::Explore(&input).accepts("ToolSearch"));
    }
    assert!(!Surface::Wrapper.accepts("ToolSearch") && !Surface::Wrapper.accepts("Read"));
    for input in [
        json!({"tools":[]}),
        json!({"tools":["Read"]}),
        json!({"run_in_background":true}),
    ] {
        for tool in ["LSP", HELPERS[0]] {
            assert!(!Surface::Explore(&input).accepts(tool), "{input}");
        }
    }
}

fn bare_session() -> (tempfile::TempDir, Session) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(dir.path(), &path, false, provider, Arc::default()).unwrap();
    session.configured = true;
    (dir, session)
}

fn docs(before: &str) -> Value {
    let script = include_str!("../../tests/resources.ps1");
    let args = json!([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        format!("{before}; {script}")
    ]);
    json!({"mcpServers":{"docs":{"command":"pwsh","args":args}}})
}

/// `docs` answers normally until it is asked for templates, which ends it.
fn session() -> (tempfile::TempDir, Session) {
    let (dir, mut session) = bare_session();
    let config = docs("$env:MCP_RESOURCE_FIXTURE_MODE = 'dies'");
    session.extensions = process::Extensions::open(dir.path(), &config, &session.cancel).unwrap();
    (dir, session)
}

/// Approves everything and remembers for what.
struct Approver(Vec<String>);

impl Ui for Approver {
    fn approve(&mut self, name: &str, _: &Value) -> bool {
        self.0.push(name.to_owned());
        true
    }
    fn delta(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn a_cold_wrapper_call_waits_for_the_approved_startup_but_passive_queries_do_not() {
    for (helper, input, expected) in [
        (HELPERS[2], json!({"server":"docs","uri":"fixture:two"}), "MAGNOLIA-59"),
        (HELPERS[1], json!({}), "fixture:{id}"),
    ] {
        let (dir, mut session) = bare_session();
        // Answers `initialize` only when the test allows it, so what comes first does not depend on time.
        let go = dir.path().join("go");
        let config = docs(&format!(
            "while (-not [IO.File]::Exists('{}')) {{ Start-Sleep -Milliseconds 20 }}",
            go.display()
        ));
        session.extensions = process::Extensions::begin(dir.path(), &config, &session.cancel).unwrap();
        assert!(session.resource_inventory().is_empty());
        session.resource_generation().unwrap();
        assert!(session.resource_suggestions("")["items"].as_array().unwrap().is_empty());
        // A refusal needs no server, so it does not wait either.
        session.policy = permissions::Policy::parse(&json!({"permissions":{"deny":[helper]}})).unwrap();
        assert!(session.resource_guard(helper, &input, Surface::Wrapper).is_err());
        session.policy = permissions::Policy::default();
        assert_eq!(session.resource_status()["startup"], "connecting");

        let mut ui = Approver(Vec::new());
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_secs(1));
                std::fs::write(&go, "x").unwrap();
            });
            session.invoke_resource(helper, &input, &mut ui).unwrap()
        });
        assert_eq!(result["isError"], false);
        assert!(result["content"].to_string().contains(expected), "{result}");
        assert_eq!(ui.0, [helper]);
        assert_eq!(session.resource_status()["startup"], "ready");
    }
}

#[test]
fn a_search_beside_a_failed_server_names_what_is_missing() {
    let (dir, mut session) = bare_session();
    let mut config = docs("$env:MCP_RESOURCE_FIXTURE_MODE = ''");
    config["mcpServers"]["gone"] = json!({"command":"reframe-missing-fixture"});
    session.extensions = process::Extensions::begin(dir.path(), &config, &session.cancel).unwrap();
    let query = json!({"query":format!("select:{}", HELPERS[0])});
    let found = session.discover(&query, false).unwrap();
    assert!(
        found.contains(HELPERS[0]) && found.contains("gone (not_started)"),
        "{found}"
    );
}

fn helpers(tools: Vec<Value>) -> Vec<String> {
    let names = tools
        .into_iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned));
    names.filter(|name| HELPERS.contains(&name.as_str())).collect()
}

#[test]
fn child_and_wrapper_use_current_helpers_without_selecting_them_for_the_parent() {
    let (_dir, mut session) = session();
    let docs = ["docs".to_owned()];
    let read = json!({"server":"docs","uri":"fixture:two"});
    let (every, one, none) = (json!({}), json!({"tools":[HELPERS[2]]}), json!({"tools":[]}));
    assert_eq!(helpers(session.explore_inventory(&every, false)), HELPERS);
    assert_eq!(helpers(session.explore_inventory(&one, false)), [HELPERS[2]]);
    assert!(session.explore_inventory(&none, false).is_empty());
    assert_eq!(helpers(session.resource_inventory()), HELPERS);

    for surface in [Surface::Explore(&every), Surface::Explore(&one), Surface::Wrapper] {
        let permitted = session.resource_guard(HELPERS[2], &read, surface).unwrap();
        assert_eq!(permitted, docs);
        // The guard hands over what the actual read needs.
        let cancel = session.cancel.clone();
        let reply = session
            .extensions
            .read_resource("docs", "fixture:two", &permitted, &cancel)
            .unwrap();
        assert_eq!(reply.contents.len(), 1);
    }
    for surface in [Surface::Explore(&none), Surface::Explore(&one)] {
        assert!(session.resource_guard(HELPERS[0], &json!({}), surface).is_err());
    }
    let parent = session.resource_guard(HELPERS[2], &read, Surface::Parent);
    assert!(parent.unwrap_err().contains("deferred"));
    let offered = session.inventory(&[], false, false).unwrap();
    assert!(offered.iter().any(|tool| tool["name"] == "ToolSearch"));
    assert!(helpers(offered).is_empty());

    session.history.plan.transition(true);
    assert!(session.resource_inventory().is_empty());
    assert!(helpers(session.explore_inventory(&every, false)).is_empty());
    assert!(session.resource_guard(HELPERS[2], &read, Surface::Wrapper).is_err());
    session.history.plan.transition(false);

    session.policy = permissions::Policy::parse(&json!({"permissions":{"deny":["mcp__docs"]}})).unwrap();
    assert!(session.resource_inventory().is_empty());
    assert!(session.resource_guard(HELPERS[2], &read, Surface::Wrapper).is_err());
}

#[test]
fn a_server_lost_after_the_first_check_is_refused_by_the_second() {
    let (_dir, mut session) = session();
    let read = json!({"server":"docs","uri":"fixture:two"});
    let permitted = session.resource_guard(HELPERS[2], &read, Surface::Wrapper).unwrap();
    let generation = session.resource_generation().unwrap();
    let cancel = session.cancel.clone();
    let list = session
        .extensions
        .list_resource_templates(None, &permitted, &cancel)
        .unwrap();
    assert_eq!(list.failures.len(), 1);
    let refused = session.resource_guard(HELPERS[2], &read, Surface::Wrapper).unwrap_err();
    assert!(refused.contains("not connected"), "{refused}");
    assert_ne!(session.resource_generation().unwrap(), generation);
    assert!(session.resource_inventory().is_empty());
    assert_eq!(session.resource_status()["servers"][0]["summary"], "disconnected");
}
