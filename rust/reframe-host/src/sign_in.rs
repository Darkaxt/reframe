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
            "anthropic" => Some("claude"),
            other => Some(other),
        })
        .collect();
    let quota = if reading.get("quota").is_some() {
        &mut reading["quota"]
    } else {
        &mut reading
    };
    let mut seen = Vec::new();
    for provider in quota["providers"].as_array_mut().into_iter().flatten() {
        if let Some(id) = provider["id"].as_str().filter(|id| out.contains(id)) {
            seen.push(id.to_owned());
            provider["signedOut"] = json!(true);
        }
    }
    if let Some(providers) = quota["providers"].as_array_mut() {
        for id in out {
            if !seen.iter().any(|s| s == id) {
                providers.push(json!({ "id": id, "signedOut": true, "windows": [] }));
            }
        }
    }
    reading
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_openai_gemini_and_claude_from_threads_map() {
        let dir = std::env::temp_dir().join(format!("reframe-signin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("threads.json"),
            json!({ "signedOut": ["openai", "gemini", "claude"], "threads": [] }).to_string(),
        )
        .unwrap();
        let reading = json!({
            "providers": [
                { "id": "codex", "state": "available", "windows": [] },
                { "id": "antigravity", "state": "available", "windows": [] }
            ]
        });
        let out = marked(&dir, reading);
        let providers = out["providers"].as_array().unwrap();
        assert_eq!(
            providers.iter().find(|p| p["id"] == "codex").unwrap()["signedOut"],
            true
        );
        assert_eq!(
            providers.iter().find(|p| p["id"] == "antigravity").unwrap()["signedOut"],
            true
        );
        assert_eq!(
            providers.iter().find(|p| p["id"] == "claude").unwrap()["signedOut"],
            true
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
