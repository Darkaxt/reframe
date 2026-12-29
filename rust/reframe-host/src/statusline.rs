//! The status line relay: `reframe-host --status-line-relay <url> <token> <hex command>`, the status line command of
//! an Anthropic session whose user has a status line of their own (reframe-services' spawn_plan). Claude Code gives
//! it the status line input (JSON on standard input, with `rate_limits`: the quota reframe shows); it posts that to
//! the host's hook server (as curl does without a status line of the user's), then runs the user's command (hex-coded
//! UTF-8, through cmd.exe) with the same input, and what that prints is the status line. Its exit code is the user
//! command's. The post never holds the status line up for long: two seconds at most, and a failed one is ignored.

use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

pub(crate) use reframe_services::hook_post::{post, post_for_answer};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_INPUT: u64 = 4 * 1024 * 1024;

pub fn relay(args: &[String]) -> i32 {
    let [url, token, hex] = args else {
        return 2;
    };
    let mut input = Vec::new();
    let _ = std::io::stdin().take(MAX_INPUT).read_to_end(&mut input);
    let _ = post(url, token, &input);
    let Some(command) = decode_hex(hex) else {
        return 2;
    };
    run(&command, &input)
}

pub(crate) fn stage_recall(args: &[String]) -> i32 {
    let (url, token, part) = match args {
        [url, token] => (url, token, None),
        [url, token, part] => (url, token, Some(part.as_str())),
        _ => return 0,
    };
    let mut input = Vec::new();
    if std::io::stdin().take(MAX_INPUT).read_to_end(&mut input).is_ok() {
        let body = match part {
            Some(part) => inject_part(&input, part),
            None => input,
        };
        if let Some(answer) = post_for_answer(url, token, &body) {
            if serde_json::from_str::<serde_json::Value>(&answer)
                .ok()
                .is_some_and(|json| json["hookSpecificOutput"]["additionalContext"].is_string())
            {
                let _ = writeln!(std::io::stdout().lock(), "{answer}");
            }
        }
    }
    0
}

fn inject_part(input: &[u8], part: &str) -> Vec<u8> {
    let mut value = serde_json::from_slice::<serde_json::Value>(input).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(map) = value.as_object_mut() {
        map.insert("reframe_part".into(), serde_json::json!(part));
    }
    value.to_string().into_bytes()
}

fn decode_hex(hex: &str) -> Option<String> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

/// The user's command through cmd.exe, as typed (no quoting added), with the input and the relay's own output.
fn run(command: &str, input: &[u8]) -> i32 {
    let child = Command::new("cmd.exe")
        .raw_arg(format!("/d /s /c \"{command}\""))
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    let Ok(mut child) = child else {
        return 1;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    child.wait().ok().and_then(|s| s.code()).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn decodes_the_command() {
        let hex: String = "\"C:\\a b\\x.exe\" go".bytes().map(|b| format!("{b:02x}")).collect();
        assert_eq!(decode_hex(&hex).as_deref(), Some("\"C:\\a b\\x.exe\" go"));
        assert_eq!(decode_hex("4"), None);
        assert_eq!(decode_hex("zz"), None);
    }

    #[test]
    fn posts_the_input_with_the_token() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0u8; 1024];
            while !String::from_utf8_lossy(&seen).ends_with("{\"a\":1}") {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&chunk[..n]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            String::from_utf8(seen).unwrap()
        });
        post(
            &format!("http://127.0.0.1:{port}/hook/s/StatusLine"),
            "tok",
            b"{\"a\":1}",
        )
        .unwrap();
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /hook/s/StatusLine HTTP/1.1\r\n"));
        assert!(request.contains("X-Reframe-Token: tok\r\n"));
        assert!(request.contains("Content-Length: 7\r\n"));
    }

    #[test]
    fn runs_the_users_command_with_the_input() {
        let code = run("findstr /c:\"rate\" >NUL", b"{\"rate_limits\":{}}\r\n");
        assert_eq!(code, 0);
        assert_eq!(run("exit 3", b""), 3);
    }
}
