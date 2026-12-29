//! The post to the host's own hook server (`POST /hook/<session id>/<event>` with the token), as the host's relays
//! and the page gate send it.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const POST_TIMEOUT: Duration = Duration::from_secs(2);

/// `http://127.0.0.1:<port><path>` only: the host's own hook server.
fn split_url(url: &str) -> Option<(u16, &str)> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let slash = rest.find('/')?;
    Some((rest[..slash].parse().ok()?, &rest[slash..]))
}

/// Whether the hook server answered 200 (also the thread tools' post, threads.rs).
pub fn post(url: &str, token: &str, body: &[u8]) -> std::io::Result<bool> {
    let mut stream = send(url, token, body)?;
    // The answer (200) only says it arrived.
    let mut answer = [0u8; 256];
    let n = stream.read(&mut answer).unwrap_or(0);
    Ok(answer[..n].starts_with(b"HTTP/1.1 200"))
}

/// The body of the hook server's 200 answer (the agy relay's PreToolUse, agyhook.rs); None for any other answer.
pub fn post_for_answer(url: &str, token: &str, body: &[u8]) -> Option<String> {
    let stream = send(url, token, body).ok()?;
    let mut answer = Vec::new();
    let _ = stream.take(1024 * 1024).read_to_end(&mut answer);
    let answer = String::from_utf8(answer).ok()?;
    let (head, body) = answer.split_once("\r\n\r\n")?;
    head.starts_with("HTTP/1.1 200").then(|| body.to_string())
}

fn send(url: &str, token: &str, body: &[u8]) -> std::io::Result<TcpStream> {
    let (port, path) = split_url(url).ok_or(std::io::ErrorKind::InvalidInput)?;
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, POST_TIMEOUT)?;
    stream.set_read_timeout(Some(POST_TIMEOUT))?;
    stream.set_write_timeout(Some(POST_TIMEOUT))?;
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Reframe-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    Ok(stream)
}

/// JavaScript's decodeURIComponent: %XX escapes to UTF-8; None where it would throw.
pub fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_the_local_hook_server() {
        assert_eq!(
            split_url("http://127.0.0.1:4100/hook/a/StatusLine"),
            Some((4100, "/hook/a/StatusLine"))
        );
        assert_eq!(split_url("http://example.com:80/hook"), None);
    }
}
