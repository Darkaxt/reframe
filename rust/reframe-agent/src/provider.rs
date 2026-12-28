//! Provider dispatch adapted from https://github.com/Twigpine/openclaude @ 2fb88b8,
//! src/services/api/openaiShim/codexDispatch.ts and codexShim.ts.
use crate::{codex, codex_stream, stream, Ui};
use serde_json::Value;
use std::{env, io::BufReader, time::Duration};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

pub(crate) enum QueryError {
    Rejected(String),
    Other(String),
}
impl From<String> for QueryError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}
impl QueryError {
    pub(crate) fn message(self) -> String {
        match self {
            Self::Rejected(s) | Self::Other(s) => s,
        }
    }
}

// Only the documented message field, never headers, request objects or arbitrary response bodies.
pub(crate) fn client_error(provider: &str, status: u16, fallback: &str, body: &[u8], sensitive: &[&str]) -> QueryError {
    let value = serde_json::from_slice::<Value>(body).unwrap_or_default();
    let raw = value["error"]["message"]
        .as_str()
        .or_else(|| value["detail"].as_str())
        .unwrap_or_default()
        .trim();
    // Classify before display filtering. A false positive would discard a prompt on every resume.
    let text = raw.to_ascii_lowercase();
    let picture = text.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| {
        matches!(
            word,
            "image" | "images" | "mime" | "mimetype" | "media" | "mediatype" | "inlinedata"
        )
    }) || text.contains("inline data")
        || text.contains("inline_data");
    // A quota or login error can name the affected image service too.
    let unrelated = [
        "api key",
        "api_key",
        "api-key",
        "credit",
        "billing",
        "quota",
        "rate limit",
        "authentication",
        "expired login",
    ]
    .iter()
    .any(|term| text.contains(term));
    let rejected = matches!(status, 400 | 413 | 415 | 422) && picture && !unrelated;
    let detail = reason(raw, sensitive).unwrap_or_else(|| fallback.to_owned());
    let message = format!("{provider} returned HTTP {status}: {detail}; request not replayed");
    if rejected {
        QueryError::Rejected(message)
    } else {
        QueryError::Other(message)
    }
}

fn reason(raw: &str, sensitive: &[&str]) -> Option<String> {
    let mut message = raw.to_owned();
    for secret in sensitive.iter().filter(|s| !s.is_empty()) {
        message = message.replace(*secret, "[redacted]");
    }
    let lower = message.to_ascii_lowercase();
    if [
        "api key",
        "api_key",
        "api-key",
        "bearer",
        "account",
        "project",
        "consumer",
        "authorization",
        "token=",
        "sk-",
        "aiza",
        "organization",
        "org-",
        "@",
    ]
    .iter()
    .any(|key| lower.contains(key))
    {
        return None;
    }
    let opaque = regex::Regex::new(r"[A-Za-z0-9_+/=-]{24,}").ok()?;
    let clean: String = opaque
        .replace_all(&message, "[redacted]")
        .chars()
        .filter(|c| !c.is_control())
        .take(384)
        .collect();
    (!clean.trim().is_empty()).then_some(clean)
}

pub struct Provider {
    pub name: String,
    pub model: String,
    pub effort: Option<String>,
    agent: ureq::Agent,
    pending: crate::interrupt::Stop,
    #[cfg(test)]
    pub(crate) test_error: Option<(u16, String)>,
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
            #[cfg(test)]
            test_error: None,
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

    pub(crate) fn search_headers(&self) -> Result<Vec<(String, String)>, String> {
        match self.name.as_str() {
            "chatgpt" => {
                let (key, account) = Self::codex_login()?;
                Ok(vec![
                    ("originator".into(), "openclaude".into()),
                    ("chatgpt-account-id".into(), account),
                    ("authorization".into(), format!("Bearer {key}")),
                ])
            }
            "anthropic" => Ok(vec![
                ("anthropic-version".into(), "2023-06-01".into()),
                ("x-api-key".into(), secret("ANTHROPIC_API_KEY")?),
            ]),
            _ => Err("No native search for this provider".into()),
        }
    }

    pub fn usage(&self) -> Result<Value, String> {
        if self.name != "chatgpt" {
            return Err("Usage lookup requires the direct Codex provider".into());
        }
        let (key, account) = Self::codex_login()?;
        crate::usage::usage(&self.agent, &key, &account)
    }

    pub(crate) fn query(&self, request: Value, ui: &mut dyn Ui) -> Result<Value, QueryError> {
        self.query_with_limit(request, ui, Duration::from_secs(600))
    }
    pub(crate) fn query_with_limit(
        &self,
        request: Value,
        ui: &mut dyn Ui,
        limit: Duration,
    ) -> Result<Value, QueryError> {
        self.dispatch(request, ui, limit, None)
    }

    // Isolate cancellation and bind allowance and dispatch to one login.
    #[cfg(not(test))]
    pub(crate) fn review_dispatch(
        self,
        request: Value,
        mut stream: impl Ui + Send,
        admit: impl FnOnce(&Value) -> Result<Option<Box<dyn crate::ReviewSeat>>, String>,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value, String> {
        if self.name != "chatgpt" || env::var_os("CODEX_API_KEY").is_some() {
            return Err("Independent review requires a direct subscription login".into());
        }
        let login = crate::oauth::credentials()?;
        let usage = crate::usage::fetch(&self.agent, &login.0, &login.1)?;
        let _seat = admit(&usage)?;
        if cancelled() {
            return Err("Cancelled before dispatch".into());
        }
        let interrupt = self.interrupt();
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let result = self.dispatch(request, &mut stream, Duration::from_secs(120), Some(login));
                let _ = tx.send(result);
            });
            loop {
                let reply = rx.recv_timeout(Duration::from_millis(100));
                if cancelled() {
                    interrupt();
                    return Err("Cancelled independent review; any late response discarded".into());
                }
                match reply {
                    Ok(Ok(out)) => return Ok(out),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => return Err("Review request failed or interrupted; outcome uncertain, not replayed".into()),
                }
            }
        })
    }

    fn dispatch(
        &self,
        mut request: Value,
        ui: &mut dyn Ui,
        limit: Duration,
        review_login: Option<(String, String)>,
    ) -> Result<Value, QueryError> {
        use std::io::Read;
        #[cfg(test)]
        if let Some((code, body)) = &self.test_error {
            return Err(client_error(
                &self.name,
                *code,
                "Request rejected",
                body.as_bytes(),
                &[],
            ));
        }
        let effort = if review_login.is_some() {
            Some("high")
        } else {
            self.effort.as_deref()
        };
        let (key, account) = match self.name.as_str() {
            "gemini" => (secret("GEMINI_API_KEY")?, String::new()),
            "anthropic" => (secret("ANTHROPIC_API_KEY")?, String::new()),
            "chatgpt" => match review_login {
                Some(login) => login,
                None => Self::codex_login()?,
            },
            _ => return Err(QueryError::Other("Unknown provider".into())),
        };
        let post = match self.name.as_str() {
            "gemini" => {
                request = stream::gemini_request(&request)?;
                self.agent
                    .post(format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{}:streamGenerateContent?alt=sse",
                        self.model
                    ))
                    .header("x-goog-api-key", key.as_str())
            }
            "anthropic" => self
                .agent
                .post("https://api.anthropic.com/v1/messages")
                .header("anthropic-version", "2023-06-01")
                .header("x-api-key", key.as_str()),
            "chatgpt" => {
                request = codex::request(&request, effort)?;
                self.agent
                    .post("https://chatgpt.com/backend-api/codex/responses")
                    .header("originator", "openclaude")
                    .header("chatgpt-account-id", account.as_str())
                    .header("authorization", format!("Bearer {key}"))
            }
            _ => unreachable!(),
        };
        let body = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        drop(request);
        let mut response = post
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .config()
            .http_status_as_error(false)
            .timeout_global(Some(limit))
            .build()
            .send(body.as_slice())
            .map_err(|_| "Connection failed; outcome uncertain, not replayed".to_string())?;
        let status = response.status();
        if status.is_client_error() {
            let mut data = Vec::new();
            if response
                .body_mut()
                .as_reader()
                .take(16384)
                .read_to_end(&mut data)
                .is_err()
            {
                data.clear();
            }
            return Err(client_error(
                &self.name,
                status.as_u16(),
                status.canonical_reason().unwrap_or("Request rejected"),
                &data,
                &[&key, &account],
            ));
        }
        if !status.is_success() {
            return Err(QueryError::Other(format!("Unexpected provider status {status}")));
        }
        let reader = BufReader::new(response.body_mut().as_reader());
        if self.name == "chatgpt" {
            codex_stream::parse(reader, &mut |s| ui.delta(s))
        } else {
            stream::parse(reader, self.name == "gemini", &mut |s| ui.delta(s))
        }
        .map_err(QueryError::Other)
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
    fn error_detail_uses_only_bounded_message_without_credentials() {
        let classify = |code, body: &[u8]| client_error("test", code, "fallback", body, &["key123", "id456"]);
        let data = br#"{"error":{"message":"Invalid PNG data\n key123 id456","debug":"hidden"}}"#;
        assert_eq!(
            classify(400, data).message(),
            "test returned HTTP 400: Invalid PNG data [redacted] [redacted]; request not replayed"
        );
        for message in [
            "Incorrect API key: partial",
            "project 123456789012",
            "consumer 123456789012",
        ] {
            let body = serde_json::json!({"detail":message}).to_string();
            assert!(classify(400, body.as_bytes()).message().contains("fallback"));
        }
        assert!(matches!(
            classify(400, br#"{"detail":"Image quota exceeded"}"#),
            QueryError::Other(_)
        ));
        assert!(matches!(classify(400, b"<html>image</html>"), QueryError::Other(_)));
        assert!(matches!(
            classify(415, br#"{"detail":"unsupported MIME type"}"#),
            QueryError::Rejected(_)
        ));
        assert!(matches!(
            classify(422, br#"{"detail":"invalid inlineData"}"#),
            QueryError::Rejected(_)
        ));
        assert_eq!(reason(&"bad image ".repeat(90), &[]).unwrap().len(), 384);
    }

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
