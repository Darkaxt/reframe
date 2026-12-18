//! Whether the user's Claude Code settings set a status line (the quota itself: usage.rs).

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde_json::Value;

use crate::launch::truthy;

/// Whether the user's Claude Code settings set a status line; true also when they cannot be read (but are there).
pub fn user_has_status_line(claude_home: &str) -> bool {
    match fs::read(Path::new(claude_home).join("settings.json")) {
        Err(error) => error.kind() != ErrorKind::NotFound,
        Ok(bytes) => match serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)) {
            // A file that is not JSON, or JSON `null` (whose statusLine cannot be read), counts as one.
            Err(_) | Ok(Value::Null) => true,
            Ok(settings) => settings.get("statusLine").is_some_and(truthy),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn reads_status_line_settings() {
        let dir = TestDir::new();
        let home = dir.text("");
        assert!(!user_has_status_line(&home));
        for (settings, has) in [
            (r#"{"statusLine":{"type":"command"}}"#, true),
            (r#"{"statusLine":""}"#, false),
            (r#"{"statusLine":null}"#, false),
            (r#"{"theme":"dark"}"#, false),
            ("[]", false),
            ("null", true),
            ("{not json", true),
        ] {
            dir.write("settings.json", settings);
            assert_eq!(user_has_status_line(&home), has, "{settings}");
        }
    }
}
