use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::body;
use crate::cli_request::Error;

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
        Ok(())
    }

    pub fn update_body(&self, markdown: &str, facts: &BTreeMap<String, String>) -> Result<String, Error> {
        let mut edits = facts.clone();
        edits.extend(self.fields().map(|(key, value)| (key.to_owned(), value.to_owned())));
        if self.status == Some(Status::Blocked) {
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
        let mut missing = Vec::new();
        let criteria: Vec<_> = body::criteria(markdown).collect();
        for tick in &ticks {
            if !criteria.iter().any(|(id, _, _)| id == tick) {
                return Err(Error::Refused(format!("Unknown acceptance criterion: {tick}")));
            }
        }
        if self.status == Some(Status::Done) {
            missing.extend(
                criteria
                    .into_iter()
                    .filter(|(id, _, open)| *open && !ticks.contains(id))
                    .map(|(id, _, _)| id),
            );
            if !missing.is_empty() {
                return Err(Error::Refused(format!(
                    "Stage still has unticked criteria: {}",
                    missing.join(", ")
                )));
            }
        }
        Ok(body::replace(markdown, &edits, &ticks))
    }
}

pub(super) fn schema() -> Value {
    json!({
        "name": "update_stage",
        "description": "Read or update your GitHub stage issue. Update it at checkpoints and before pausing or handing over. Name owner/repo#number once (or give the issue number and repository folder). Give repository if the thread’s folder is not the checkout. Omit update fields to read the current stage. Each current-state field is one line; given values replace old values, an empty string removes a field, and omitted fields stay unchanged. Decisions and acceptance evidence become issue comments. Use take_over to claim another thread’s stage.",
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
