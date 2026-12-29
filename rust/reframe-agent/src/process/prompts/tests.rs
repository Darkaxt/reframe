//! Prompt requests to real child processes. The fixture logs every request, which proves what was sent.
use super::*;
use crate::process::frame::json::JsonText;
use crate::process::frame::reply::Block;
use crate::process::resources::ResourceContentBody;
use std::io::Read;

struct Fixture {
    // First, so that the servers have left the directory when it is removed.
    ext: Extensions,
    dir: tempfile::TempDir,
}

impl Fixture {
    /// `docs` offers prompts, `plain` does not.
    fn open() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let server = |name: &str, capabilities: &str| {
            let log = dir.path().join(name);
            let command = format!(
                "$env:MCP_FIXTURE_LOG = '{}'; $env:MCP_FIXTURE_CAPABILITIES = '{capabilities}'; {}",
                log.display(),
                include_str!("../../../tests/prompts.ps1")
            );
            json!({ "command": "pwsh", "args": ["-NoProfile", "-NonInteractive", "-Command", command] })
        };
        let config = json!({ "mcpServers": {
            "docs": server("docs", r#"{"prompts":{}}"#),
            "plain": server("plain", r#"{"prompts":null}"#)
        } });
        let ext = Extensions::open(dir.path(), &config, &AtomicBool::new(false)).unwrap();
        Self { ext, dir }
    }

    fn get(&mut self, server: &str, name: &str) -> std::result::Result<PromptReply, CallError> {
        self.ext
            .get_prompt(server, name, &BTreeMap::new(), &AtomicBool::new(false))
    }

    /// The prompt names a server was asked for, in order.
    fn asked(&self, server: &str) -> Vec<String> {
        let log = std::fs::read_to_string(self.dir.path().join(server)).unwrap_or_default();
        log.lines().map(str::to_owned).collect()
    }
}

fn text(text: &JsonText) -> String {
    text.within(1024).unwrap()
}

#[test]
fn mixed_messages_arrive_typed_in_order_with_their_roles() {
    let mut fixture = Fixture::open();
    let cancel = AtomicBool::new(false);
    let arguments = BTreeMap::from([("count", "7"), ("topic", "say \"hi\"")].map(|(k, v)| (k.into(), v.into())));
    let reply = fixture.ext.get_prompt("docs", "mixed", &arguments, &cancel).unwrap();
    let watch = Watch {
        cancel: &cancel,
        until: None,
    };
    let messages: Vec<_> = reply.messages(watch).map(|message| message.unwrap()).collect();
    let roles: Vec<_> = messages.iter().map(|message| message.role.as_str()).collect();
    assert_eq!(reply.server, "docs");
    assert_eq!(roles, ["user", "assistant", "user", "assistant", "user"]);
    let [ask, image, embedded, link, last] = &messages[..] else {
        panic!("five messages")
    };
    // The server echoes the arguments, so their names and string values arrived unchanged.
    let Block::Text(echo) = &ask.content else {
        panic!("{ask:?}")
    };
    let echo: Value = serde_json::from_str(&text(echo)).unwrap();
    assert_eq!(echo, json!({ "count": "7", "topic": "say \"hi\"" }));
    let Block::Image { mime_type, data } = &image.content else {
        panic!("{image:?}")
    };
    let mut bytes = Vec::new();
    data.reader().read_to_end(&mut bytes).unwrap();
    assert_eq!((text(mime_type).as_str(), bytes), ("image/png", vec![1, 2, 3]));
    let Block::Resource(content) = &embedded.content else {
        panic!("{embedded:?}")
    };
    assert_eq!(text(&content.uri), "x:1");
    assert!(matches!(&content.body, ResourceContentBody::Text(body) if text(body) == "embedded"));
    let Block::Link(link) = &link.content else {
        panic!("{link:?}")
    };
    // The reply claims another server.
    assert_eq!((link.server.as_str(), text(&link.uri).as_str()), ("docs", "x:2"));
    assert!(matches!(&last.content, Block::Text(body) if text(body) == "last"));
    assert_eq!(fixture.asked("docs"), ["mixed"]);
}

#[test]
fn unavailable_servers_and_refused_requests_are_never_asked() {
    let mut fixture = Fixture::open();
    assert_eq!(fixture.ext.offers_prompts("docs"), Some(true));
    assert_eq!(fixture.ext.offers_prompts("plain"), Some(false));
    assert_eq!(fixture.ext.offers_prompts("other"), None);
    for (server, name, expected) in [
        ("plain", "mixed", "MCP server does not support prompts"),
        ("other", "mixed", "MCP server is not connected"),
        ("docs", "", "Expected an MCP prompt name"),
    ] {
        let error = fixture.get(server, name).unwrap_err();
        assert!(
            matches!(&error, CallError::NotSent(message) if message == expected),
            "{error:?}"
        );
    }
    let long = BTreeMap::from([("a".to_owned(), "x".repeat(INPUT))]);
    let refused = [(&long, false), (&BTreeMap::new(), true)];
    for (arguments, cancelled) in refused {
        let error = fixture
            .ext
            .get_prompt("docs", "mixed", arguments, &AtomicBool::new(cancelled))
            .unwrap_err();
        assert!(matches!(error, CallError::NotSent(_)), "{error:?}");
    }
    assert!(fixture.asked("docs").is_empty() && fixture.asked("plain").is_empty());
    // None of these refusals cost the connection.
    fixture.get("docs", "mixed").unwrap();
}

#[test]
fn server_errors_and_bad_replies_are_typed_and_keep_the_connection() {
    let mut fixture = Fixture::open();
    let error = fixture.get("docs", "fail").unwrap_err();
    assert!(!format!("{error:?}").contains("SECRET"));
    assert!(matches!(
        &error,
        CallError::Failed(RpcError::JsonRpc { code: -32602, .. })
    ));
    assert_eq!(error.into_string(), "MCP error -32602: bad input");
    // Its last message is the bad one: no prefix may be returned.
    let error = fixture.get("docs", "bad").unwrap_err();
    assert!(matches!(error, CallError::Failed(RpcError::Invalid(_))), "{error:?}");
    fixture.get("docs", "mixed").unwrap();
    assert_eq!(fixture.asked("docs"), ["fail", "bad", "mixed"]);
}

#[test]
fn a_lost_server_is_not_asked_again() {
    let mut fixture = Fixture::open();
    let error = fixture.get("docs", "exit").unwrap_err();
    assert!(
        matches!(error, CallError::Failed(RpcError::Disconnected(_))),
        "{error:?}"
    );
    assert_eq!(fixture.ext.offers_prompts("docs"), None);
    assert!(matches!(fixture.get("docs", "mixed"), Err(CallError::NotSent(_))));
    assert_eq!(fixture.asked("docs"), ["exit"]);
}

#[test]
fn cancelling_a_half_received_prompt_drops_the_connection_without_a_replay() {
    let mut fixture = Fixture::open();
    let (cancel, started) = (AtomicBool::new(false), Instant::now());
    let log = fixture.dir.path().join("docs");
    let ext = &mut fixture.ext;
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            let logged = || std::fs::metadata(&log).is_ok_and(|log| log.len() > 0);
            while !logged() && started.elapsed() < Duration::from_secs(20) {
                thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Relaxed);
        });
        ext.get_prompt("docs", "stall", &BTreeMap::new(), &cancel)
    });
    assert!(matches!(result, Err(CallError::Failed(RpcError::Cancelled))));
    assert!(matches!(fixture.get("docs", "mixed"), Err(CallError::NotSent(_))));
    assert_eq!(fixture.asked("docs"), ["stall"]);
}
