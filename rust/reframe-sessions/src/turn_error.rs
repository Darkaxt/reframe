//! The API error a turn ended in, as the client's hook tells it. While the client tries again by itself there is none.

use serde_json::{json, Value};

/// Characters of it that are kept: the first line says what it is.
const MAX_TEXT: usize = 400;

#[derive(Clone, Debug, PartialEq)]
pub struct TurnError {
    pub text: String,
    /// The provider's sign-in is lost: nothing works before somebody signs in.
    pub sign_in: bool,
    /// When its hook came (ms since 1970).
    pub at: f64,
}

impl TurnError {
    /// From Claude Code's StopFailure (`error` names the kind, `last_assistant_message` is the line it shows), or agy's
    /// Stop with an error.
    pub fn of(payload: &Value, at: f64) -> Self {
        let field = |key: &str| {
            payload[key]
                .as_str()
                .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|text| !text.is_empty())
        };
        let kind = field("error").unwrap_or_default();
        let said = field("last_assistant_message").unwrap_or_else(|| kind.clone());
        let lower = said.to_lowercase();
        let sign_in = kind == "authentication_failed"
            || ["not authenticated", "unauthenticated", "run /login"]
                .iter()
                .any(|words| lower.contains(words));
        let mut text: String = said.chars().take(MAX_TEXT).collect();
        if text.is_empty() {
            text = "API error".into();
        } else if text.len() < said.len() {
            text.push('…');
        }
        Self { text, sign_in, at }
    }

    pub fn to_json(&self) -> Value {
        json!({ "text": self.text, "signIn": self.sign_in, "at": self.at as i64 })
    }
}
