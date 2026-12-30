//! A tool call told over HTTP, from the client's hook to the thread's status.

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

async fn post(port: u16, event: &str, body: Value) -> String {
    let body = body.to_string();
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!(
        "POST /hook/t/{event} HTTP/1.1\r\nX-Reframe-Token: tok\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer
}

// #967
#[tokio::test]
async fn a_turn_that_goes_on_after_its_stop_shows_by_its_tool_call() {
    let mut thread = Thread::at_work();
    let (tx, mut told) = unbounded_channel();
    let attached = Arc::new(AtomicBool::new(true));
    let profile = thread.folder.clone();
    let port = crate::hooks::start("tok".into(), tx, attached, None, profile, thread.running.clone())
        .await
        .unwrap();
    let status = |host: &Host| host.sessions[0].tracker.as_ref().unwrap().status();
    let call = json!({ "tool_name": "Bash", "tool_input": { "command": "git status" } });

    post(port, "Stop", json!({})).await;
    thread.host.handle(Input::Hook(told.recv().await.unwrap()));
    assert_eq!(status(&thread.host), Status::Idle);
    let (revision, held) = (thread.host.status_revision, thread.host.held.len());

    // A helper's call is none of the thread's.
    let mut helpers = call.clone();
    helpers["agent_id"] = json!("a1");
    assert!(post(port, "PreToolUse", helpers).await.ends_with("\r\n\r\n{}"));
    assert!(told.try_recv().is_err());

    let answer = post(port, "PreToolUse", call.clone()).await;
    assert_eq!(answer.matches("HTTP/1.1").count(), 1, "{answer}");
    assert!(answer.ends_with("\r\n\r\n{}"), "{answer}");
    let message = told.recv().await.unwrap();
    assert!(message.payload.get("tool_input").is_none());
    thread.host.handle(Input::Hook(message));
    assert_eq!(status(&thread.host), Status::Busy);
    assert_eq!(thread.host.status_revision, revision + 1);

    // Busy already: nothing changes, is told or kept.
    for _ in 0..3 {
        post(port, "PreToolUse", call.clone()).await;
        thread.host.handle(Input::Hook(told.recv().await.unwrap()));
    }
    assert_eq!(status(&thread.host), Status::Busy);
    assert_eq!(thread.host.status_revision, revision + 1);
    assert_eq!(thread.host.held.len(), held);
}
