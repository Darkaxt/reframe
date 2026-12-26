use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};

use super::{body, checkpoint, record};

const LIMIT: usize = 2000;

pub(crate) struct Recall {
    profile: PathBuf,
    agy: Mutex<HashMap<String, Option<u64>>>,
}

impl Recall {
    pub(crate) fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            agy: Mutex::default(),
        }
    }

    pub(crate) fn answer(&self, id: &str, event: &str, payload: &Value) -> Option<Value> {
        let agy_start = event == "SessionStart" && payload["reframe_agy"] == true;
        let agy_pre = event == "UserPromptSubmit" && payload["reframe_agy"] == true;
        let compact = event == "SessionStart" && payload["source"] == "compact" && !agy_start;
        if agy_start {
            self.agy.lock().ok()?.remove(id);
        }
        if !compact && !agy_pre {
            return None;
        }
        let entry = record::read(&record::dir(&self.profile), id).ok()?;
        if !entry.open {
            return None;
        }
        if agy_pre {
            let step = payload["transcript_path"]
                .as_str()
                .and_then(|path| checkpoint::latest(Path::new(path)));
            let mut last = self.agy.lock().ok()?;
            if last.get(id).is_some_and(|&seen| step <= seen) {
                return None;
            }
            last.insert(id.to_owned(), step);
        }
        let note = render(&entry, super::facts::has_newer_commit(&entry));
        Some(json!({"hookSpecificOutput":{"hookEventName":event,"additionalContext":note}}))
    }
}

pub(super) fn render(entry: &record::Record, newer: bool) -> String {
    let header = format!("Stage: {}", entry.url);
    let open = body::criteria(&entry.body)
        .filter_map(|(id, open)| open.then_some(id))
        .collect::<Vec<_>>();
    let state = body::current(&entry.body)
        .lines()
        .filter(|line| !line.starts_with("**Update receipt:** "))
        .collect::<Vec<_>>()
        .join("\n");
    let mut content = format!(
        "{}\n{}\nUnticked: {}",
        entry.title,
        state,
        if open.is_empty() {
            "none".into()
        } else {
            open.join(", ")
        }
    );
    if newer {
        content.insert_str(0, "Commits newer than the last stage update exist.\n");
    }
    for decision in entry.decisions.iter().rev().take(3) {
        content.push_str("\nDecision: ");
        content.push_str(decision);
    }
    let full = format!("{header}\n{content}");
    if full.chars().count() <= LIMIT {
        return full;
    }
    let tail = "\n[Stage note cut; see issue link above.]";
    full.chars().take(LIMIT - tail.chars().count()).collect::<String>() + tail
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_long_multibyte_note_without_losing_link_or_newer_warning() {
        let record = record::Record {
            url: "https://example.invalid/org/repo/issues/42".into(),
            title: "é".repeat(3000),
            ..Default::default()
        };
        let note = render(&record, true);
        assert_eq!(note.chars().count(), LIMIT);
        assert!(note.contains(&record.url));
        assert!(note.contains("Commits newer"));
        assert!(note.contains("note cut"));
    }
}
