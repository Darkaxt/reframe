use reframe_agent::workspace_history::{replay_page, HistoryScope, ReplayQuery, ReplayView};
use serde_json::Value;
use std::{path::Path, sync::atomic::AtomicBool};

pub(super) fn optional_str<'a>(p: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match &p[key] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s)),
        _ => Err(format!("Invalid history {key}")),
    }
}

pub(super) fn run(
    store: &Path,
    workspace: &Path,
    scope: HistoryScope,
    p: &Value,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let id = super::parse_uuid(p["conversation"].as_str().ok_or("Missing conversation")?)?;
    let step = match &p["step"] {
        Value::Null => None,
        number => Some(
            number
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or("Invalid replay step number")?,
        ),
    };
    let query = ReplayQuery {
        view: optional_str(p, "view")?
            .map(ReplayView::parse)
            .transpose()?
            .unwrap_or_default(),
        revision: optional_str(p, "revision")?.map(str::to_owned),
        cursor: optional_str(p, "cursor")?.map(str::to_owned),
        step,
    };
    replay_page(store, workspace, id, scope, &query, cancel)
}
