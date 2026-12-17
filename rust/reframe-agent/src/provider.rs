//! Messages protocol and provider routing. Reference: https://github.com/Twigpine/openclaude @ 2fb88b8.
use crate::{stream, Ui};
use serde_json::{json, Value};
use std::{env, fs, io::BufReader, path::PathBuf, time::Duration};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

pub struct Provider {
    pub name: String,
    pub model: String,
    pub effort: Option<String>,
    agent: ureq::Agent,
}

fn secret(name: &str) -> Result<String, String> {
    env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| format!("Set {name} for this provider"))
}

fn subscription() -> Result<String, String> {
    let path = PathBuf::from(secret("USERPROFILE")?).join(".claude/.credentials.json");
    let missing = "No current Claude login. Sign in with the native client or set ANTHROPIC_API_KEY.";
    if fs::metadata(&path).map_err(|_| missing)?.len() > 128 * 1024 {
        return Err(missing.into());
    }
    let credentials: Value = serde_json::from_slice(&fs::read(path).map_err(|_| missing)?).map_err(|_| missing)?;
    let oauth = &credentials["claudeAiOauth"];
    if oauth["expiresAt"].as_i64().unwrap_or_default() <= time::OffsetDateTime::now_utc().unix_timestamp() * 1000 {
        return Err(missing.into());
    }
    Ok(oauth["accessToken"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(missing)?
        .to_owned())
}

impl Provider {
    pub fn new(name: &str, model: &str, effort: Option<String>) -> Result<Self, String> {
        if model.is_empty()
            || model.len() > 128
            || !model.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return Err("Supply an exact provider model ID".into());
        }
        match name {
            "chatgpt" if model.starts_with("gpt-") => (),
            "anthropic" if model.starts_with("claude-") => (),
            "gemini" if model.starts_with("gemini-") => (),
            _ => return Err(format!("Expected a full model ID for {name}; no provider fallback")),
        }
        let agent = ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .proxy(None)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(600)))
            .build()
            .new_agent();
        Ok(Self {
            name: name.into(),
            model: model.into(),
            effort,
            agent,
        })
    }

    pub fn query(
        &self,
        mut request: Value,
        ui: &mut dyn Ui,
        session: uuid::Uuid,
        agent: Option<uuid::Uuid>,
    ) -> Result<Value, String> {
        let gemini = self.name == "gemini";
        let mut post = match self.name.as_str() {
            "gemini" => {
                request = stream::gemini_request(&request)?;
                self.agent
                    .post(format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{}:streamGenerateContent?alt=sse",
                        self.model
                    ))
                    .header("x-goog-api-key", secret("GEMINI_API_KEY")?)
            }
            "anthropic" => {
                let post = self.agent.post("https://api.anthropic.com/v1/messages");
                if let Ok(key) = secret("ANTHROPIC_API_KEY") {
                    post.header("x-api-key", key)
                } else {
                    let token = secret("CLAUDE_CODE_OAUTH_TOKEN").or_else(|_| subscription())?;
                    post.header("anthropic-beta", "oauth-2025-04-20")
                        .header("Authorization", format!("Bearer {token}"))
                }
            }
            "chatgpt" => {
                if let Some(effort) = &self.effort {
                    request["output_config"] = json!({"effort":effort});
                }
                // claude-code-proxy request_identity.rs: preserve cache affinity without
                // mixing the parent and a subagent's independent history.
                let post = self
                    .agent
                    .post("http://127.0.0.1:8317/v1/messages")
                    .header("x-claude-code-session-id", session.to_string());
                if let Some(id) = agent {
                    post.header("x-claude-code-agent-id", id.to_string())
                } else {
                    post
                }
            }
            _ => return Err("Unknown provider".into()),
        };
        if !gemini {
            post = post.header("anthropic-version", "2023-06-01");
        }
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
        stream::parse(BufReader::new(response.body_mut().as_reader()), gemini, &mut |s| {
            ui.delta(s)
        })
    }
}
