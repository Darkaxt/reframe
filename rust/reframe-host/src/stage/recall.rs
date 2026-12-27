use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

use super::{body, checkpoint, record};

const LIMIT: usize = 2000;

pub(crate) struct Recall {
    pub(super) profile: PathBuf,
    agy: Mutex<HashMap<String, Option<u64>>>,
    /// The commands that commit each thread ran (reminder.rs).
    pub(super) commands: Mutex<HashMap<String, Vec<super::reminder::Run>>>,
}

impl Recall {
    pub(crate) fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            agy: Mutex::default(),
            commands: Mutex::default(),
        }
    }

    pub(crate) fn handles(&self, event: &str, payload: &Value) -> bool {
        let agy = payload["reframe_agy"] == true;
        (event == "SessionStart" && (agy || payload["source"] == "compact")) || (event == "UserPromptSubmit" && agy)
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
        if !entry.open || entry.owner_epoch == 0 {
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
        let note = render(
            &entry,
            super::facts::has_newer_commit_within(&entry, Duration::from_millis(150)),
        );
        Some(json!({"hookSpecificOutput":{"hookEventName":event,"additionalContext":note}}))
    }
}

pub(super) fn render(entry: &record::Record, newer: bool) -> String {
    let mut output = String::new();
    let mut cut = false;
    push(
        &mut output,
        &mut cut,
        "This is your GitHub stage. Call update_stage without fields to read the current stage.",
        100,
    );
    push(&mut output, &mut cut, &entry.url, 300);
    push(&mut output, &mut cut, &entry.title, 150);
    let (mut next, mut waiting, mut done, mut state) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut field = "";
    for line in body::current(&entry.body)
        .lines()
        .filter(|line| !body::is_receipt(line))
    {
        if let Some((key, _)) = body::key(line) {
            field = key;
        }
        if line.trim().is_empty() {
            field = "";
        }
        match field {
            "Next" => next.push(line),
            "Waiting for" => waiting.push(line),
            "Done" if !body::is_criterion(line) => done.push(line),
            _ if !body::is_criterion(line) => state.push(line),
            _ => {}
        }
    }
    push(&mut output, &mut cut, &next.join("\n"), 225);
    push(&mut output, &mut cut, &waiting.join("\n"), 155);
    let mut tail = String::new();
    for decision in entry.decisions.iter().rev().take(3) {
        push(&mut tail, &mut cut, &format!("Decision: {decision}"), 140);
    }
    if newer {
        push(
            &mut tail,
            &mut cut,
            "Commits newer than the last stage update exist.",
            50,
        );
    }
    push(&mut tail, &mut cut, &done.join("\n"), 160);
    push(&mut tail, &mut cut, state.join("\n").trim(), 160);
    let criteria = body::criteria(&entry.body)
        .filter_map(|(id, text, open)| {
            if !open {
                return None;
            }
            let caption = if text.chars().count() > 80 {
                cut = true;
                let mut shortened = text.chars().take(79).collect::<String>();
                shortened.push('…');
                shortened
            } else {
                text.to_owned()
            };
            // A caption starts with its own id; only a criterion without one is known by its position.
            Some(if id.starts_with('#') {
                format!("- {id}: {caption}")
            } else {
                format!("- {caption}")
            })
        })
        .collect::<Vec<_>>();
    let criteria = if criteria.is_empty() {
        "Unticked: none".into()
    } else {
        format!("Unticked:\n{}", criteria.join("\n"))
    };
    // The criteria get what the other parts leave, so a stage with many of them still names most.
    let budget = LIMIT - 60 - output.chars().count() - tail.chars().count();
    push(&mut output, &mut cut, &criteria, budget);
    if !tail.is_empty() {
        output.push('\n');
        output.push_str(&tail);
    }
    if cut {
        output.push_str("\n[Stage note cut; see issue link above.]");
    }
    debug_assert!(output.chars().count() <= LIMIT);
    output
}

fn push(output: &mut String, cut: &mut bool, part: &str, budget: usize) {
    if part.is_empty() {
        return;
    }
    if !output.is_empty() {
        output.push('\n');
    }
    if part.chars().count() > budget {
        *cut = true;
        output.extend(part.chars().take(budget - 1));
        output.push('…');
    } else {
        output.push_str(part);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // #776
    #[test]
    fn what_is_done_has_room_beside_long_facts() {
        let record = record::Record {
            url: "https://example.invalid/org/repo/issues/42".into(),
            body: format!(
                "## Current state\n\n**Audit:** {}\n**Next:** read\n\nProse.\n- [ ] C1 One\n**Done:** built\n",
                "a".repeat(400)
            ),
            ..Default::default()
        };
        let note = render(&record, false);
        assert!(note.contains("**Done:** built"), "{note}");
        assert!(note.contains("**Next:** read") && note.contains("- C1 One"));
    }

    #[test]
    fn bounds_long_multibyte_note_without_losing_link_or_newer_warning() {
        let record = record::Record {
            url: "https://example.invalid/org/repo/issues/42".into(),
            title: "é".repeat(3000),
            body: format!(
                "## Current state\n**Next:** {}\n**Waiting for:** wait\n\n## Checks\n- [ ] AC-1 run the check\n",
                "é".repeat(3000)
            ),
            decisions: vec!["first".into(), "second".into(), format!("third {}", "é".repeat(3000))],
            ..Default::default()
        };
        let note = render(&record, true);
        assert!(note.chars().count() <= LIMIT);
        for part in [
            "**Next:**",
            "**Waiting for:** wait",
            "AC-1",
            "run the check",
            "Decision: first",
            "Decision: second",
            "Decision: third",
        ] {
            assert!(note.contains(part), "missing {part}");
        }
        assert!(note.contains(&record.url));
        assert!(note.contains("Commits newer"));
        assert!(note.contains("note cut"));
    }
}
