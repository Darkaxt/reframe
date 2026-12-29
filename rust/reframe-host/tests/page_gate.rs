//! The built page gate with the clients' own calls. No test asks it for a web page that it would open.
#![cfg(windows)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("reframe-gate-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn gate() -> Command {
    Command::new(env!("CARGO_BIN_EXE_page-gate"))
}

#[test]
fn a_sales_page_is_told_and_not_opened() {
    let dir = scratch("told");
    for (arguments, address, page) in [
        (
            "url.dll,FileProtocolHandler https://antigravity.google/g1-credits?email=sam%40example.com",
            "https://antigravity.google/g1-credits?email=sam%40example.com",
            "antigravity.google/g1-credits",
        ),
        (
            "url,OpenURL https://claude.ai/upgrade",
            "https://claude.ai/upgrade",
            "claude.ai/upgrade",
        ),
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let file = dir.join("s1-pages.txt");
        let port = listener.local_addr().unwrap().port();
        std::fs::write(&file, format!("http://127.0.0.1:{port}/hook/s1/SalesPage\ntok\n")).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0u8; 1024];
            while !seen.ends_with(b"}") {
                match stream.read(&mut chunk).unwrap() {
                    0 => break,
                    n => seen.extend_from_slice(&chunk[..n]),
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}")
                .unwrap();
            String::from_utf8(seen).unwrap()
        });
        let status = gate().raw_arg(arguments).env("REFRAME_PAGES", &file).status().unwrap();
        assert_eq!(status.code(), Some(0));
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /hook/s1/SalesPage HTTP/1.1\r\n"), "{request}");
        assert!(request.contains("X-Reframe-Token: tok\r\n"));
        let body: serde_json::Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({ "url": address, "page": page }));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Windows' own rundll32 gets the rest: the same call form opens a file here, whose program leaves a trace.
#[test]
fn anything_else_reaches_windows_own_program() {
    let dir = scratch("passed on");
    let (script, trace) = (dir.join("a b.cmd"), dir.join("trace.txt"));
    std::fs::write(&script, "@echo opened> \"%~dp0trace.txt\"\r\n").unwrap();
    let status = gate()
        .raw_arg(format!("url.dll,FileProtocolHandler {}", script.display()))
        .env_remove("REFRAME_PAGES")
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0));
    let until = Instant::now() + Duration::from_secs(30);
    while !trace.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(trace.exists(), "{} was not opened", script.display());
    let _ = std::fs::remove_dir_all(dir);
}
