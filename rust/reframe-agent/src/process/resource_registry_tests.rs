//! Eligibility, freshness and status against real child processes.
use super::resources::{ResourceError, ServerFailureKind};
use super::search::RESOURCE_TOOLS;
use super::*;
use crate::permissions::Policy;

const LIST: &str = "ListMcpResourcesTool";
const TEMPLATES: &str = "ListMcpResourceTemplatesTool";
const READ: &str = "ReadMcpResourceTool";

/// No resources but one template. With `$late` the change follows the last page in the same write, so it is queued
/// behind a list that is already complete. With `$gone` the server ends when it is asked for its resources.
/// With `$moving` the first reply of each list follows a change, and templates are an unknown method.
const TEMPLATE_ONLY: &str = r#"
$asked = @{}
while ($null -ne ($line = [Console]::ReadLine())) {
    $rpc = $line | ConvertFrom-Json
    if ($gone -and $rpc.method -eq 'resources/list') { exit 5 }
    $result = switch ($rpc.method) {
        'initialize' { '{"protocolVersion":"2025-03-26","capabilities":{"resources":{"listChanged":true}}}' }
        'resources/list' { '{"resources":[]}' }
        'resources/templates/list' { '{"resourceTemplates":[{"name":"n","uriTemplate":"x:{id}"}]}' }
        default { $null }
    }
    if ($null -eq $result) { continue }
    $text = '{"jsonrpc":"2.0","id":' + $rpc.id + ',"result":' + $result + "}`n"
    $change = '{"jsonrpc":"2.0","method":"notifications/resources/list_changed"}' + "`n"
    if ($late -and $rpc.method -eq 'resources/list') { $text += $change }
    if ($moving -and $rpc.method -ne 'initialize') {
        if ($rpc.method -eq 'resources/templates/list') {
            $text = '{"jsonrpc":"2.0","id":' + $rpc.id + ',"error":{"code":-32601,"message":"Method not found"}}' + "`n"
        }
        if (-not $asked[$rpc.method]) { $text = $change + $text }
        $asked[$rpc.method] = $true
    }
    [Console]::Write($text)
}
"#;

fn command(script: String) -> Value {
    json!({ "command": "pwsh", "args": ["-NoProfile", "-NonInteractive", "-Command", script] })
}

fn server(mode: &str) -> Value {
    let script = include_str!("../../tests/resources.ps1");
    command(format!("$env:MCP_RESOURCE_FIXTURE_MODE = '{mode}'; {script}"))
}

struct Fixture {
    // First, so that the servers have left the directory when it is removed.
    ext: Extensions,
    dir: tempfile::TempDir,
    cancel: AtomicBool,
}

impl Fixture {
    fn open(servers: Value) -> Self {
        let (dir, cancel) = (tempfile::tempdir().unwrap(), AtomicBool::new(false));
        let ext = Extensions::open(dir.path(), &json!({ "mcpServers": servers }), &cancel).unwrap();
        Self { ext, dir, cancel }
    }

    /// As a caller that needs no ToolSearch.
    fn guard(&mut self, name: &str, input: Value, policy: &Policy) -> Result<Vec<String>> {
        self.ext.resource_guard(name, &input, policy, false, &self.cancel)
    }

    fn parent(&mut self, name: &str, policy: &Policy) -> Result<Vec<String>> {
        self.ext.resource_guard(name, &json!({}), policy, true, &self.cancel)
    }

    fn generation(&mut self) -> u64 {
        self.ext.resource_generation(&self.cancel).unwrap()
    }

    fn status(&self, server: &str) -> Value {
        let status = self.ext.resource_status();
        let mut servers = status["servers"].as_array().unwrap().iter();
        servers.find(|row| row["server"] == server).unwrap().clone()
    }
}

fn deny(rules: &[&str]) -> Policy {
    Policy::parse(&json!({ "permissions": { "deny": rules } })).unwrap()
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn offered(ext: &Extensions, policy: &Policy) -> Vec<String> {
    let tools = ext.available(policy).into_iter();
    tools.map(|tool| tool["name"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn helpers_are_offered_once_and_need_selection_unless_search_is_denied() {
    let mut fixture = Fixture::open(json!({ "alpha": server(""), "beta": server("") }));
    let (policy, eager) = (deny(&[READ]), deny(&["ToolSearch", READ]));
    let hint = fixture.ext.available(&policy);
    assert_eq!((hint.len(), &hint[0]["name"]), (1, &json!("ToolSearch")));
    let hint = hint[0]["description"].as_str().unwrap();
    assert!(hint.contains(LIST) && hint.contains(TEMPLATES) && !hint.contains(READ));
    assert_eq!(offered(&fixture.ext, &deny(&["ToolSearch"])), RESOURCE_TOOLS);
    assert_eq!(offered(&fixture.ext, &eager), [LIST, TEMPLATES]);

    assert!(fixture.parent(LIST, &policy).unwrap_err().contains("deferred"));
    let all = owned(&["alpha", "beta"]);
    assert_eq!(fixture.parent(LIST, &eager).unwrap(), all);
    // Other callers neither need nor create a selection of the parent.
    assert_eq!(fixture.guard(LIST, json!({}), &policy).unwrap(), all);
    assert!(fixture.parent(LIST, &policy).is_err());
    let query = json!({ "query": format!("select:{LIST},{READ}") });
    let found = fixture.ext.search(&policy, &query, &fixture.cancel).unwrap();
    assert!(found.contains(LIST) && !found.contains(READ));
    assert_eq!(fixture.parent(LIST, &policy).unwrap(), all);
    let read = json!({ "server": "alpha", "uri": "fixture:two" });
    assert!(fixture.guard(READ, read, &policy).unwrap_err().contains("denied"));
}

#[test]
fn server_denials_hide_the_name_and_selectors_follow_the_original() {
    let mut fixture = Fixture::open(json!({
        "alpha": server(""),
        "beta": server(""),
        "tools": server("no-resources")
    }));
    let scoped = deny(&["mcp__alpha__*", "mcp__beta__ReadMcpResourceTool"]);
    let named = |server: &str| json!({ "server": server });
    let beta = owned(&["beta"]);
    // Missing, null and empty mean all servers for the ordinary list.
    for input in [json!({}), json!({ "server": null }), named(""), named("beta")] {
        assert_eq!(fixture.guard(LIST, input, &scoped).unwrap(), beta);
    }
    let denied = fixture.guard(LIST, named("alpha"), &scoped).unwrap_err();
    let missing = fixture.guard(LIST, named("ghost"), &scoped).unwrap_err();
    assert_eq!(denied.replace("alpha", "ghost"), missing);
    assert!(missing.ends_with("Available servers: beta, tools"), "{missing}");
    let empty = fixture.guard(TEMPLATES, named(""), &scoped).unwrap_err();
    assert!(empty.contains("not found"), "{empty}");
    let unsupported = fixture.guard(LIST, named("tools"), &scoped).unwrap_err();
    assert!(unsupported.contains("does not support resources"), "{unsupported}");
    for input in [json!({}), named(""), named("beta"), json!({ "server": 1 })] {
        assert!(fixture.guard(READ, input, &scoped).is_err());
    }
    let none = fixture.guard(LIST, json!({}), &deny(&["mcp__alpha", "mcp__beta"]));
    assert!(none.unwrap_err().contains("denied for all"));
}

#[test]
fn a_lost_server_stays_named_and_changes_the_generation_once() {
    let mut fixture = Fixture::open(json!({ "alpha": server("dies"), "beta": server("counted") }));
    let (policy, all) = (Policy::default(), owned(&["alpha", "beta"]));
    let before = fixture.generation();
    assert_eq!(fixture.generation(), before);
    let kinds = |fixture: &mut Fixture| -> Vec<_> {
        let list = fixture
            .ext
            .list_resource_templates(None, &all, &fixture.cancel)
            .unwrap();
        let failures = list.failures.into_iter();
        failures.map(|failure| (failure.server, failure.kind)).collect()
    };
    let lost = [("alpha".to_owned(), ServerFailureKind::Disconnected)];
    assert_eq!(kinds(&mut fixture), lost);
    let after = fixture.generation();
    assert_ne!(after, before);
    assert_eq!(fixture.generation(), after);
    // A model boundary must not turn the remaining servers into apparently complete coverage.
    fixture.ext.refresh(&fixture.cancel).unwrap();
    assert_eq!(fixture.guard(TEMPLATES, json!({}), &policy).unwrap(), all);
    assert_eq!(kinds(&mut fixture), lost);
    let named = fixture.guard(READ, json!({ "server": "alpha", "uri": "x:1" }), &policy);
    assert!(named.unwrap_err().contains("not connected"));
    let alpha = fixture.status("alpha");
    assert_eq!(alpha["connected"], false);
    assert_eq!(alpha["summary"], "disconnected");
    let lost = json!({ "state": "disconnected", "lastError": "disconnected" });
    assert_eq!(alpha["templates"], lost);
    let beta = fixture.status("beta");
    assert_eq!(beta["templates"], json!({ "state": "loaded", "count": 1 }));

    fixture.ext.selected.insert(LIST.into());
    fixture.ext.servers[1] = None;
    assert!(fixture.ext.refresh(&fixture.cancel).unwrap());
    assert!(fixture.ext.selected.is_empty() && fixture.ext.available(&policy).is_empty());
    let refused = fixture.guard(LIST, json!({}), &policy).unwrap_err();
    assert!(refused.ends_with("not connected: alpha, beta"), "{refused}");
}

#[test]
fn replacement_never_reuses_a_generation_or_a_selection() {
    let mut fixture = Fixture::open(json!({ "docs": server("") }));
    let config = json!({ "mcpServers": { "docs": server("") } });
    let old = fixture.generation();
    fixture.ext = Extensions::begin(fixture.dir.path(), &config, &fixture.cancel).unwrap();
    let starting = fixture.ext.generation;
    fixture.ext.selected.insert(LIST.into());
    fixture.ext.finish_discovery(true, &fixture.cancel).unwrap();
    let new = fixture.generation();
    assert!(old != starting && starting != new && old != new);
    // The same name is connected again, but the earlier selection does not reach it.
    let policy = Policy::default();
    assert!(fixture.parent(LIST, &policy).unwrap_err().contains("deferred"));
}

#[test]
fn a_change_behind_the_final_page_rejects_the_snapshot() {
    let mut fixture = Fixture::open(json!({
        "late": command(format!("$late = $true; {TEMPLATE_ONLY}")),
        "quiet": server("")
    }));
    let quiet = owned(&["quiet"]);
    let list = fixture.ext.list_resources(None, &quiet, &fixture.cancel).unwrap();
    assert_eq!(list.generation, fixture.generation());

    let late = owned(&["late"]);
    let list = fixture.ext.list_resources(None, &late, &fixture.cancel).unwrap();
    assert!(list.failures.is_empty());
    let deadline = Instant::now() + Duration::from_secs(20);
    while fixture.generation() == list.generation {
        assert!(Instant::now() < deadline, "the queued change was never noticed");
        thread::sleep(TICK);
    }
    let changed = fixture.generation();
    assert_eq!(fixture.generation(), changed);
    assert_eq!(fixture.status("late")["resources"], json!({ "state": "changed" }));
    let loaded = json!({ "state": "loaded", "count": 2 });
    assert_eq!(fixture.status("quiet")["resources"], loaded);
}

/// The change arrives before the reply with the last page, so the traversal itself sees it.
#[test]
fn a_change_during_the_listing_rejects_the_snapshot_but_a_reported_loss_does_not() {
    let moving = command(format!("$moving = $true; {TEMPLATE_ONLY}"));
    let mut fixture = Fixture::open(json!({ "good": server(""), "moving": moving }));
    let all = owned(&["good", "moving"]);
    let loaded = |count: usize| json!({ "state": "loaded", "count": count });
    let empty = json!({ "state": "empty", "count": 0 });
    let list = fixture.ext.list_resources(None, &all, &fixture.cancel).unwrap();
    assert_eq!((list.resources.len(), list.failures.len()), (2, 1));
    assert_eq!(list.failures[0].kind, ServerFailureKind::ListChanged);
    let changed = json!({ "state": "changed", "lastError": "list_changed" });
    assert_eq!(fixture.status("moving")["resources"], changed);
    assert_eq!(fixture.status("good")["resources"], loaded(2));
    assert_ne!(list.generation, fixture.generation());
    assert_eq!(fixture.status("moving")["resources"], changed);
    let list = fixture.ext.list_resources(None, &all, &fixture.cancel).unwrap();
    assert!(list.failures.is_empty());
    assert_eq!(list.generation, fixture.generation());
    assert_eq!(fixture.status("moving")["resources"], empty);

    // An unknown template method is a complete, empty list, so here a count exists that is already outdated.
    for expected in [json!({ "state": "changed" }), empty] {
        let list = fixture.ext.list_resource_templates(None, &all, &fixture.cancel);
        assert!(list.unwrap().failures.is_empty());
        assert_eq!(fixture.status("moving")["templates"], expected);
        fixture.generation();
        assert_eq!(fixture.status("moving")["templates"], expected);
        assert_eq!(fixture.status("good")["templates"], loaded(1));
    }

    // The rows of the healthy server stay usable beside a failure the caller was told about.
    let gone = command(format!("$gone = $true; {TEMPLATE_ONLY}"));
    let mut fixture = Fixture::open(json!({ "good": server(""), "moving": gone }));
    let before = fixture.generation();
    let list = fixture.ext.list_resources(None, &all, &fixture.cancel).unwrap();
    assert_eq!((list.resources.len(), list.failures.len()), (2, 1));
    assert_eq!(list.failures[0].kind, ServerFailureKind::Disconnected);
    assert_ne!(list.generation, before);
    assert_eq!(list.generation, fixture.generation());
}

#[test]
fn status_separates_unloaded_empty_template_only_and_unsupported() {
    let mut fixture = Fixture::open(json!({
        "docs": command(TEMPLATE_ONLY.into()),
        "tools": server("no-resources")
    }));
    let docs = owned(&["docs"]);
    let empty = json!({ "state": "empty", "count": 0 });
    let first = fixture.status("docs");
    assert_eq!(first["summary"], "not_loaded");
    assert_eq!(first["resources"]["state"], "not_loaded");
    let capabilities = json!({ "tools": false, "resources": true, "prompts": false });
    assert_eq!(first["capabilities"], capabilities);
    fixture.ext.list_resources(None, &docs, &fixture.cancel).unwrap();
    assert_eq!(fixture.status("docs")["resources"], empty);
    let listed = fixture.ext.list_resource_templates(None, &docs, &fixture.cancel);
    assert_eq!(listed.unwrap().templates.len(), 1);
    assert_eq!(fixture.status("docs")["summary"], "template_only");
    assert!(!fixture.ext.resource_status().to_string().contains("x:{id}"));
    let tools = fixture.status("tools");
    assert_eq!(tools["summary"], "not_advertised");
    assert_eq!(tools["tools"], empty);
}

#[test]
fn cancellation_costs_no_connection_and_a_startup_failure_reaches_the_turn() {
    let mut fixture = Fixture::open(json!({ "docs": server("") }));
    let before = fixture.generation();
    fixture.cancel.store(true, Ordering::Release);
    assert!(fixture.ext.resource_generation(&fixture.cancel).is_err());
    fixture.ext.poll_resources(&fixture.cancel);
    let docs = owned(&["docs"]);
    let list = fixture.ext.list_resources(None, &docs, &fixture.cancel);
    assert_eq!(list.unwrap_err(), ResourceError::Cancelled);
    fixture.cancel.store(false, Ordering::Release);
    assert_eq!(fixture.generation(), before);

    let config = json!({ "mcpServers": { "docs": { "command": "reframe-missing-fixture" } } });
    fixture.ext = Extensions::begin(fixture.dir.path(), &config, &fixture.cancel).unwrap();
    assert_eq!(fixture.ext.resource_status()["startup"], "connecting");
    let deadline = Instant::now() + Duration::from_secs(20);
    while fixture.ext.pending.is_some() {
        assert!(Instant::now() < deadline);
        fixture.ext.poll_resources(&fixture.cancel);
        thread::sleep(TICK);
    }
    assert_eq!(fixture.ext.resource_status()["startup"], "failed");
    fixture.ext.poll_resources(&fixture.cancel);
    assert!(fixture.ext.refresh(&fixture.cancel).is_err());
    assert!(fixture.ext.refresh(&fixture.cancel).is_ok());
}
