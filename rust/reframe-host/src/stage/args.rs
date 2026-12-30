use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::body;
use super::record::ObservedCriterion;
use crate::cli_request::Error;

const MAX_TEXT: usize = 8_000;
const MAX_BODY: usize = 60_000;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Args {
    pub issue: Option<String>,
    pub repository: Option<String>,
    pub next: Option<String>,
    pub remaining: Option<String>,
    pub done: Option<String>,
    pub waiting_for: Option<String>,
    pub decision: Option<Decision>,
    pub met: BTreeMap<String, String>,
    pub status: Option<Status>,
    pub take_over: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decision {
    pub text: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Status {
    Active,
    Blocked,
    Done,
}

/// Room for what is added when an update is sent: the facts and the receipt.
pub(super) const ADDED_WHEN_SENT: usize = 2_000;

pub(super) fn fits(body: &str, added: usize) -> Result<(), Error> {
    if body.chars().count() + added > MAX_BODY {
        return Err(Error::Refused(format!(
            "The stage issue would exceed the {MAX_BODY}-character limit"
        )));
    }
    Ok(())
}

impl Args {
    pub fn fields(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("Next", &self.next),
            ("Remaining", &self.remaining),
            ("Done", &self.done),
            ("Waiting for", &self.waiting_for),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.as_deref().map(|value| (name, value)))
    }

    pub fn updating(&self) -> bool {
        self.fields().next().is_some() || self.decision.is_some() || !self.met.is_empty() || self.status.is_some()
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.take_over && self.issue.as_deref().is_none_or(|s| s.trim().is_empty()) {
            return Err(Error::Refused("take_over requires issue in the same call".into()));
        }
        if self.fields().any(|(_, text)| text.contains(['\n', '\r'])) {
            return Err(Error::Refused(
                "Current-state fields must each fit on one Markdown line".into(),
            ));
        }
        if self
            .decision
            .as_ref()
            .is_some_and(|d| d.text.trim().is_empty() || d.reason.trim().is_empty())
            || self.met.values().any(|text| text.trim().is_empty())
        {
            return Err(Error::Refused(
                "Give a reason with each decision and evidence with each criterion".into(),
            ));
        }
        for (field, text) in self.fields() {
            if text.chars().count() > MAX_TEXT {
                return Err(Error::Refused(format!(
                    "Stage field {field} exceeds the {MAX_TEXT}-character limit"
                )));
            }
        }
        if let Some(decision) = &self.decision {
            if decision.text.chars().count() > MAX_TEXT {
                return Err(Error::Refused(format!(
                    "Stage field decision exceeds the {MAX_TEXT}-character limit"
                )));
            }
            if decision.reason.chars().count() > MAX_TEXT {
                return Err(Error::Refused(format!(
                    "Stage field decision.reason exceeds the {MAX_TEXT}-character limit"
                )));
            }
        }
        for (criterion, evidence) in &self.met {
            if evidence.chars().count() > MAX_TEXT {
                return Err(Error::Refused(format!(
                    "Stage field met ({criterion}) exceeds the {MAX_TEXT}-character limit"
                )));
            }
        }
        Ok(())
    }

    pub fn update_body(
        &self,
        markdown: &str,
        facts: &BTreeMap<String, String>,
        currently_blocked: bool,
        captions: &BTreeMap<String, String>,
        expected_criteria: Option<&[ObservedCriterion]>,
    ) -> Result<String, Error> {
        let mut edits = facts.clone();
        edits.extend(self.fields().map(|(key, value)| (key.to_owned(), value.to_owned())));
        let will_be_blocked = match self.status {
            Some(Status::Blocked) => true,
            Some(_) => false,
            None => currently_blocked,
        };
        if will_be_blocked {
            let waiting = self.waiting_for.as_deref().or_else(|| {
                body::current(markdown)
                    .lines()
                    .find_map(|line| line.strip_prefix("**Waiting for:**"))
            });
            if waiting.is_none_or(|value| value.trim().is_empty()) {
                return Err(Error::Refused("A blocked stage needs waiting_for".into()));
            }
        }
        let ticks: BTreeSet<_> = self.met.keys().cloned().collect();
        let criteria: Vec<_> = body::criteria(markdown).collect();
        for tick in &ticks {
            let matches: Vec<_> = criteria.iter().filter(|(id, _, _)| id == tick).collect();
            if matches.is_empty() {
                return Err(Error::Refused(format!("Unknown acceptance criterion: {tick}")));
            }
            if matches.len() > 1 {
                return Err(Error::Refused(format!(
                    "Ambiguous duplicate acceptance criterion: {tick}"
                )));
            }
            let Some(expected) = captions.get(tick) else {
                return Err(Error::Refused(format!(
                    "Acceptance criterion {tick} has no recorded text from when it was queued"
                )));
            };
            if normalize_caption(matches[0].1) != normalize_caption(expected) {
                return Err(Error::Refused(format!(
                    "Acceptance criterion {tick} changed since it was queued"
                )));
            }
        }
        if self.status == Some(Status::Done) {
            verify_done_criteria(markdown, &ticks, expected_criteria)?;
        }
        let updated = body::replace(markdown, &edits, &ticks);
        fits(&updated, 0)?;
        Ok(updated)
    }
}

pub(super) fn verify_done_criteria(
    markdown: &str,
    ticks: &BTreeSet<String>,
    expected: Option<&[ObservedCriterion]>,
) -> Result<(), Error> {
    let Some(expected) = expected else {
        return Err(Error::Refused(
            "Stage closure has no recorded acceptance criteria from when it was queued".into(),
        ));
    };
    let actual: Vec<_> = body::criteria(markdown).collect();
    let missing_ticks: Vec<_> = actual
        .iter()
        .filter(|(id, _, open)| *open && !ticks.contains(id))
        .map(|(id, _, _)| id.clone())
        .collect();
    if !missing_ticks.is_empty() {
        return Err(Error::Refused(format!(
            "Stage still has unticked criteria: {}",
            missing_ticks.join(", ")
        )));
    }
    let mut expected_map = BTreeMap::new();
    for item in expected {
        if expected_map.insert(item.id.as_str(), item).is_some() {
            return Err(Error::Refused(format!(
                "Ambiguous duplicate acceptance criterion: {}",
                item.id
            )));
        }
    }
    let mut actual_map = BTreeMap::new();
    for (id, caption, _) in &actual {
        if actual_map.insert(id.as_str(), *caption).is_some() {
            return Err(Error::Refused(format!(
                "Ambiguous duplicate acceptance criterion: {id}"
            )));
        }
        let Some(recorded) = expected_map.get(id.as_str()) else {
            return Err(Error::Refused(format!(
                "Acceptance criterion {id} was added since the update was queued"
            )));
        };
        if normalize_caption(caption) != normalize_caption(&recorded.text) {
            return Err(Error::Refused(format!(
                "Acceptance criterion {id} changed since it was queued"
            )));
        }
    }
    for item in expected {
        if !actual_map.contains_key(item.id.as_str()) {
            return Err(Error::Refused(format!(
                "Acceptance criterion {} was removed since the update was queued",
                item.id
            )));
        }
    }
    Ok(())
}

fn normalize_caption(caption: &str) -> String {
    caption.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn schema() -> Value {
    json!({
        "name": "update_stage",
        "description": "Read or update your GitHub stage issue. Update it at checkpoints and before pausing or handing over. Name owner/repo#number once (or give the issue number and repository folder). Give repository if the thread’s folder is not the checkout. Omit update fields to read the current stage. Each current-state field is one line; given values replace old values, an empty string removes a field, and omitted fields stay unchanged. Decisions and acceptance evidence become issue comments. Use take_over with issue to claim another thread’s stage.",
        "inputSchema": {
            "type": "object", "additionalProperties": false,
            "properties": {
                "issue": { "type": "string" }, "repository": { "type": "string", "description": "Repository checkout folder" },
                "next": { "type": "string" }, "remaining": { "type": "string" }, "done": { "type": "string" }, "waiting_for": { "type": "string" },
                "decision": { "type": "object", "properties": { "text": {"type":"string"}, "reason": {"type":"string"} }, "required": ["text", "reason"], "additionalProperties": false },
                "met": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Criterion IDs and their acceptance evidence" },
                "status": { "type": "string", "enum": ["active", "blocked", "done"] }, "take_over": { "type": "boolean" }
            }
        }
    })
}
