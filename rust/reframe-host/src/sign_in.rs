//! Providers whose sign-in is lost, as the window writes them in threads.json (`signedOut`): every request to them fails
//! before anything is done, whatever quota is left, so nothing is given to them.

use std::path::Path;

use serde_json::{json, Value};

/// The quota reading with those providers marked (quota.rs reads the mark).
pub(crate) fn marked(profile: &Path, mut reading: Value) -> Value {
    let list = std::fs::read(profile.join("threads.json")).unwrap_or_default();
    let list: Value = serde_json::from_slice(&list).unwrap_or_default();
    let out: Vec<&str> = list["signedOut"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|provider| match provider.as_str()? {
            "openai" => Some("codex"),
            "gemini" => Some("antigravity"),
            other => Some(other),
        })
        .collect();
    let quota = if reading.get("quota").is_some() {
        &mut reading["quota"]
    } else {
        &mut reading
    };
    for provider in quota["providers"].as_array_mut().into_iter().flatten() {
        if provider["id"].as_str().is_some_and(|id| out.contains(&id)) {
            provider["signedOut"] = json!(true);
        }
    }
    reading
}
