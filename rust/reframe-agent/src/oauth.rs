//! Port of OpenClaude codexOAuth.ts, codexOAuthShared.ts and codexCredentials.ts.
//! https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78
use crate::vault;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use fs2::FileExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const CLIENT: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const REDIRECT: &str = "http://localhost:1455/auth/callback";
const SCOPE: &str = "openid profile email offline_access api.connectors.read api.connectors.invoke";
const LIMIT: u64 = 128 * 1024;
fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}
fn field<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().map(str::trim).filter(|s| !s.is_empty())
}
fn payload(token: &str) -> Option<Value> {
    let encoded = token.split('.').nth(1)?.trim_end_matches('=');
    serde_json::from_slice(&B64.decode(encoded).ok()?).ok()
}
fn account(token: &str) -> Option<String> {
    let v = payload(token)?;
    field(&v["https://api.openai.com/auth"], "chatgpt_account_id")
        .or_else(|| field(&v, "https://api.openai.com/auth.chatgpt_account_id"))
        .or_else(|| field(&v, "chatgpt_account_id"))
        .map(str::to_owned)
}
fn random() -> Result<String, String> {
    let mut b = [0; 32];
    getrandom::fill(&mut b).map_err(|_| "OS random source unavailable")?;
    Ok(B64.encode(b))
}
fn form(fields: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (key, value) in fields {
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(key);
        out.push('=');
        for b in value.bytes() {
            match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => out.push(b as char),
                b' ' => out.push('+'),
                _ => {
                    use std::fmt::Write;
                    write!(out, "%{b:02X}").unwrap();
                }
            }
        }
    }
    out
}
pub(crate) fn decode(s: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut iter = s.bytes();
    while let Some(b) = iter.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let hi = (iter.next()? as char).to_digit(16)?;
                let lo = (iter.next()? as char).to_digit(16)?;
                (hi * 16 + lo) as u8
            }
            _ => b,
        });
    }
    String::from_utf8(out).ok()
}
fn callback(line: &str, state: &str) -> Option<Result<String, String>> {
    let query = line
        .trim_end()
        .strip_prefix("GET /auth/callback?")?
        .strip_suffix(" HTTP/1.1")?;
    let mut params = std::collections::HashMap::new();
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if params.insert(decode(k)?, decode(v)?).is_some() {
            return None;
        }
    }
    if params.get("state")? != state {
        return None;
    }
    if params.contains_key("error") {
        return Some(Err("OpenAI sign-in cancelled or refused".into()));
    }
    Some(
        params
            .remove("code")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "No authorization code returned".to_owned()),
    )
}
fn reply(socket: &mut TcpStream, ok: bool) {
    let (status, msg) = if ok {
        (
            "200 OK",
            "OpenAI sign-in complete. You can close this tab and return to Reframe Agent.",
        )
    } else {
        ("400 Bad Request", "Sign-in did not complete. Return to Reframe Agent.")
    };
    let _=write!(socket,"HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{msg}",msg.len());
}
fn wait(listener: TcpListener, state: String) -> Result<(TcpStream, Result<String, String>), String> {
    let (tx, rx) = mpsc::sync_channel(1);
    // One-shot console login. The CLI exits on timeout, closing the listener.
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut socket) = incoming else { break };
            if socket.set_read_timeout(Some(Duration::from_secs(3))).is_err() {
                continue;
            }
            let mut reader = BufReader::new((&socket).take(16 * 1024));
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let result = callback(&line, &state);
            let mut host = false;
            loop {
                line.clear();
                if !matches!(reader.read_line(&mut line),Ok(n) if n>0) {
                    host = false;
                    break;
                }
                if line == "\r\n" {
                    break;
                }
                if line.trim().eq_ignore_ascii_case("host: localhost:1455") {
                    host = true;
                }
            }
            if let Some(result) = result.filter(|_| host) {
                let _ = tx.send((socket, result));
                break;
            }
            reply(&mut socket, false);
        }
    });
    rx.recv_timeout(Duration::from_secs(300))
        .map_err(|_| "OpenAI sign-in timed out or listener closed".into())
}
fn exchange(fields: &[(&str, &str)]) -> Result<Value, String> {
    let agent = ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent();
    let mut r = agent
        .post("https://auth.openai.com/oauth/token")
        .header("content-type", "application/x-www-form-urlencoded")
        .send(form(fields).as_bytes())
        .map_err(|e| match e {
            ureq::Error::StatusCode(n) => format!("OpenAI sign-in returned HTTP {n}"),
            _ => "OpenAI token exchange failed; not replayed".to_string(),
        })?;
    if !r.status().is_success() {
        return Err("Unexpected sign-in redirect".into());
    }
    let mut data = Vec::new();
    r.body_mut()
        .as_reader()
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| "Incomplete sign-in response")?;
    if data.len() as u64 > LIMIT {
        return Err("Oversized sign-in response".into());
    }
    serde_json::from_slice(&data).map_err(|_| "Invalid sign-in response".into())
}
fn normalize(tokens: &Value, old: &Value) -> Result<Value, String> {
    let access = field(tokens, "access_token").ok_or("Missing OpenAI access token")?;
    let refresh = field(tokens, "refresh_token")
        .or_else(|| field(old, "refresh_token"))
        .ok_or("Missing OpenAI refresh token")?;
    let id = field(tokens, "id_token");
    let account_id = id
        .and_then(account)
        .or_else(|| account(access))
        .or_else(|| field(old, "account_id").map(str::to_owned))
        .ok_or("No ChatGPT account found")?;
    if field(old, "account_id").is_some_and(|s| s != account_id) {
        return Err("OpenAI account changed during refresh".into());
    }
    let expiry = payload(access)
        .and_then(|v| v["exp"].as_i64())
        .or_else(|| tokens["expires_in"].as_i64().and_then(|s| now().checked_add(s)))
        .or_else(|| id.and_then(payload).and_then(|v| v["exp"].as_i64()))
        .ok_or("Missing token expiration")?;
    Ok(json!({"access_token":access,"refresh_token":refresh,"account_id":account_id,"expires":expiry}))
}
fn directory() -> Result<PathBuf, String> {
    Ok(PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("Missing LOCALAPPDATA")?).join("ReframeAgent"))
}
fn storage(dir: &Path) -> Result<(PathBuf, File), String> {
    if !dir.is_absolute() {
        return Err("Invalid login directory".into());
    }
    fs::create_dir_all(dir).map_err(|_| "Cannot create login directory")?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("openai.lock"))
        .map_err(|_| "Cannot open sign-in lock")?;
    lock.try_lock_exclusive()
        .map_err(|_| "Another OpenAI sign-in or refresh is in progress")?;
    Ok((dir.join("openai.dpapi"), lock))
}
fn save(path: &Path, record: &Value) -> Result<(), String> {
    let mut data = serde_json::to_vec(record).map_err(|_| "Cannot serialize login")?;
    let encrypted = vault::crypt(&mut data, true)?;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("Missing login directory")?)
        .map_err(|_| "Cannot prepare encrypted login")?;
    temp.write_all(&encrypted)
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|_| "Cannot save encrypted login")?;
    temp.persist(path).map_err(|_| "Cannot publish encrypted login")?;
    Ok(())
}
pub fn login_openai() -> Result<(), String> {
    let (path, _lock) = storage(&directory()?)?;
    let listener = TcpListener::bind("127.0.0.1:1455")
        .map_err(|_| "OpenAI sign-in needs localhost port 1455; it is unavailable")?;
    let state = random()?;
    let verifier = random()?;
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let query = form(&[
        ("response_type", "code"),
        ("client_id", CLIENT),
        ("redirect_uri", REDIRECT),
        ("scope", SCOPE),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("state", &state),
        ("originator", "codex_cli_rs"),
    ]);
    eprintln!("Complete OpenAI sign-in in your browser within five minutes. Do not share the redirect URL.");
    vault::open_login(&format!("https://auth.openai.com/oauth/authorize?{query}"))?;
    let (mut socket, code) = wait(listener, state)?;
    let result = code
        .and_then(|code| {
            exchange(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", REDIRECT),
                ("client_id", CLIENT),
                ("code_verifier", &verifier),
            ])
        })
        .and_then(|tokens| normalize(&tokens, &Value::Null))
        .and_then(|record| save(&path, &record));
    reply(&mut socket, result.is_ok());
    result?;
    println!("OpenAI sign-in saved for this Windows user.");
    Ok(())
}
pub fn credentials() -> Result<(String, String), String> {
    credentials_in(&directory()?, |token| {
        exchange(&[
            ("client_id", CLIENT),
            ("grant_type", "refresh_token"),
            ("refresh_token", token),
        ])
    })
}
fn credentials_in(dir: &Path, refresh: impl FnOnce(&str) -> Result<Value, String>) -> Result<(String, String), String> {
    let (path, _lock) = storage(dir)?;
    let mut data = Vec::new();
    File::open(&path)
        .map_err(|_| "Run reframe-agent --login-openai first")?
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| "Cannot read encrypted login")?;
    if data.len() as u64 > LIMIT {
        return Err("Oversized encrypted login".into());
    }
    let mut record: Value =
        serde_json::from_slice(&vault::crypt(&mut data, false)?).map_err(|_| "Invalid encrypted login")?;
    if record["expires"].as_i64().ok_or("Invalid token expiry")? <= now() + 60 {
        if record["retry_after"].as_i64().is_some_and(|t| t > now()) {
            return Err("OpenAI refresh cooling down".into());
        }
        let token = field(&record, "refresh_token").ok_or("Sign in again")?;
        let next = refresh(token).and_then(|tokens| normalize(&tokens, &record));
        match next {
            Ok(new) => record = new,
            Err(e) => {
                record["retry_after"] = json!(now() + 60);
                save(&path, &record)?;
                return Err(e);
            }
        }
        save(&path, &record)?;
    }
    Ok((
        field(&record, "access_token").ok_or("Sign in again")?.to_owned(),
        field(&record, "account_id").ok_or("Sign in again")?.to_owned(),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_requires_exact_state_and_unique_fields() {
        assert_eq!(
            callback("GET /auth/callback?state=x&code=a%2Bb HTTP/1.1\r\n", "x"),
            Some(Ok("a+b".into()))
        );
        for q in [
            "code=a",
            "state=y&code=a",
            "state=x&state=y&code=a",
            "state=x&code=a&code=b",
        ] {
            assert!(callback(&format!("GET /auth/callback?{q} HTTP/1.1"), "x").is_none());
        }
        assert!(callback("GET /auth/callback?state=x&error=access_denied HTTP/1.1", "x")
            .unwrap()
            .is_err());
    }
    #[test]
    fn refresh_excludes_competitors_and_does_not_replay_failed_exchanges() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let path = dir.join("openai.dpapi");
        let expired = json!({"expires":0,"refresh_token":"previous","account_id":"sample"});
        save(&path, &expired).unwrap();
        let result = credentials_in(dir, |token| {
            assert_eq!(token, "previous");
            let conflict = credentials_in(dir, |_| panic!("duplicate refresh")).unwrap_err();
            assert!(conflict.contains("in progress"));
            Ok(json!({"access_token":"fresh","refresh_token":"rotated","expires_in":600}))
        })
        .unwrap();
        assert_eq!(result.0, "fresh");
        assert_eq!(
            credentials_in(dir, |_| panic!("refreshed a fresh login")).unwrap(),
            result
        );
        save(&path, &expired).unwrap();
        assert!(credentials_in(dir, |_| Err("uncertain".into())).is_err());
        assert!(credentials_in(dir, |_| panic!("replayed"))
            .unwrap_err()
            .contains("cooling down"));
    }
    #[test]
    fn login_is_encrypted_and_refresh_preserves_identity() {
        let id = format!(
            "a.{}.c",
            B64.encode(br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"sample"}}"#)
        );
        let first=normalize(&json!({"id_token":id,"access_token":"synthetic-access","refresh_token":"synthetic-refresh","expires_in":600}),&Value::Null).unwrap();
        let next = normalize(&json!({"access_token":"new","expires_in":900}), &first).unwrap();
        assert_eq!(next["refresh_token"], "synthetic-refresh");
        assert_eq!(next["account_id"], "sample");
        assert_eq!(next["access_token"], "new");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.dpapi");
        save(&path, &first).unwrap();
        save(&path, &next).unwrap();
        let mut bytes = fs::read(path).unwrap();
        assert!(!bytes.windows(9).any(|s| s == b"synthetic"));
        assert_eq!(
            serde_json::from_slice::<Value>(&vault::crypt(&mut bytes, false).unwrap()).unwrap(),
            next
        );
    }
}
