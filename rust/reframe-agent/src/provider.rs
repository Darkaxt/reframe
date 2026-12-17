//! Provider dispatch adapted from https://github.com/Twigpine/openclaude @ 2fb88b8,
//! src/services/api/openaiShim/codexDispatch.ts and codexShim.ts.
use crate::{codex, codex_stream, stream, Ui};
use serde_json::Value;
use std::{env, io::BufReader, time::Duration};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

pub struct Provider {
    pub name: String,
    pub model: String,
    pub effort: Option<String>,
    agent: ureq::Agent,
    pending: crate::interrupt::Stop,
}

fn secret(name: &str) -> Result<String, String> {
    env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("Set {name} for this provider"))
}

impl Provider {
    pub fn new(name: &str, model: &str, effort: Option<String>) -> Result<Self, String> {
        if model.is_empty()
            || model.len() > 128
            || (name != "chatgpt" && !model.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)))
        {
            return Err("Supply an exact provider model ID".into());
        }
        if name != "chatgpt" && effort.is_some() {
            return Err("Effort controls currently require direct Codex".into());
        }
        let (model, effort) = match name {
            "chatgpt" => crate::models::resolve(model, effort.as_deref())?,
            "anthropic" if model.starts_with("claude-") => (model.to_owned(), effort),
            "gemini" if model.starts_with("gemini-") => (model.to_owned(), effort),
            _ => return Err(format!("Expected a full model ID for {name}; no provider fallback")),
        };
        let config = ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .proxy(None)
            .max_redirects(0)
            .timeout_resolve(Some(Duration::from_secs(15)))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(600)))
            .build();
        let pending = crate::interrupt::Stop::default();
        let agent = pending.agent(config);
        Ok(Self {
            name: name.into(),
            model,
            effort,
            agent,
            pending,
        })
    }

    /// Host providers are per turn. Interrupt their entire connection pool, never
    /// another turn's requests, even when no stream delta is arriving.
    pub fn interrupt(&self) -> impl Fn() + Send + Sync + 'static {
        let agent = self.agent.clone();
        let pending = self.pending.clone();
        move || {
            agent.clone().shutdown();
            pending.cancel();
        }
    }

    fn codex_login() -> Result<(String, String), String> {
        if let Ok(key) = secret("CODEX_API_KEY") {
            Ok((
                key,
                secret("CODEX_ACCOUNT_ID").or_else(|_| secret("CHATGPT_ACCOUNT_ID"))?,
            ))
        } else {
            crate::oauth::credentials()
        }
    }

    pub fn usage(&self) -> Result<Value, String> {
        if self.name != "chatgpt" {
            return Err("Usage lookup requires the direct Codex provider".into());
        }
        let (key, account) = Self::codex_login()?;
        crate::usage::usage(&self.agent, &key, &account)
    }

    pub fn query(&self, mut request: Value, ui: &mut dyn Ui) -> Result<Value, String> {
        let post = match self.name.as_str() {
            "gemini" => {
                request = stream::gemini_request(&request)?;
                self.agent
                    .post(format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{}:streamGenerateContent?alt=sse",
                        self.model
                    ))
                    .header("x-goog-api-key", secret("GEMINI_API_KEY")?)
            }
            "anthropic" => self
                .agent
                .post("https://api.anthropic.com/v1/messages")
                .header("anthropic-version", "2023-06-01")
                .header("x-api-key", secret("ANTHROPIC_API_KEY")?),
            "chatgpt" => {
                let (key, account) = Self::codex_login()?;
                request = codex::request(&request, self.effort.as_deref())?;
                self.agent
                    .post("https://chatgpt.com/backend-api/codex/responses")
                    .header("originator", "openclaude")
                    .header("chatgpt-account-id", account)
                    .header("authorization", format!("Bearer {key}"))
            }
            _ => return Err("Unknown provider".into()),
        };
        let body = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        drop(request);
        let mut response = post
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .send(body.as_slice())
            .map_err(|e| match e {
                ureq::Error::StatusCode(code) => format!("{} returned HTTP {code}; request not replayed", self.name),
                _ => "Connection failed; outcome uncertain, not replayed".to_string(),
            })?;
        if !response.status().is_success() {
            return Err(format!("Unexpected provider status {}", response.status()));
        }
        let reader = BufReader::new(response.body_mut().as_reader());
        if self.name == "chatgpt" {
            codex_stream::parse(reader, &mut |s| ui.delta(s))
        } else {
            stream::parse(reader, self.name == "gemini", &mut |s| ui.delta(s))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
        thread,
    };

    #[test]
    fn cancel_interrupts_a_stalled_response_without_replaying() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        let provider = Provider::new("chatgpt", "gpt-6.2-sol", None).unwrap();
        let interrupt = provider.interrupt();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut response = provider.agent.get(url).call().unwrap();
            let mut reader = response.body_mut().as_reader();
            let mut byte = [0];
            reader.read_exact(&mut byte).unwrap();
            tx.send(byte[0]).unwrap();
            tx.send(u8::from(reader.read_exact(&mut byte).is_err())).unwrap();
        });
        let (mut socket, _) = server.accept().unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nx")
            .unwrap();
        let wait = Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(wait).unwrap(), b'x');
        interrupt();
        assert_eq!(rx.recv_timeout(wait).unwrap(), 1);
        worker.join().unwrap();
        server.set_nonblocking(true).unwrap();
        assert_eq!(server.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }
}
