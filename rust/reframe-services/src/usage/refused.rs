//! What a provider itself said of its limit, `refused: { at, until, window }` beside its windows. It holds against every
//! reading until the time it named; without a time only until the next reading.

use serde_json::{json, Value};

use super::{number, provider, RESET_JUMP_SECONDS};

/// A refusal's time and a reading's of the same reset differ by less than this (one is said in whole minutes).
const SAME_RESET_SECONDS: f64 = 600.0;

/// Notes that the provider `id` refused at `at` for its limit, until `until` when it said so; `window`: the minutes of
/// the window it named. Whether it changed the store.
pub fn refuse(store: &mut Value, id: &str, at: f64, until: Option<f64>, window: Option<i64>) -> bool {
    let bucket = if id == "antigravity" { "gemini" } else { id };
    let data = provider(store, id);
    if let Some(kept) = data.get("refused") {
        let later = until.is_none() && number(&kept["until"]).is_some_and(|until| until > at);
        if later || number(&kept["at"]).is_some_and(|kept| kept >= at) {
            return false;
        }
    }
    let same = |row: &&Value| {
        row["bucket"] == bucket
            && until
                .zip(number(&row["reset"]))
                .is_some_and(|(until, reset)| (until - reset).abs() <= SAME_RESET_SECONDS)
    };
    let window = window.or_else(|| {
        let rows = data["windows"].as_object()?;
        rows.values().find(same)?["window"].as_i64()
    });
    let window = window.map(|minutes| format!("{bucket}:{minutes}"));
    data.insert("refused".into(), json!({ "at": at, "until": until, "window": window }));
    true
}

/// The refusal that still holds at `now`, for the summary; `newest`: when the provider was last read.
pub(super) fn holds(data: &Value, newest: f64, now: f64) -> Option<Value> {
    let refused = data.get("refused")?;
    let at = number(&refused["at"])?;
    let until = number(&refused["until"]);
    let holds = match until {
        // Its window may have been renewed early (a reset credit): a later reading then shows its next reset.
        Some(until) => {
            let row = &data["windows"][refused["window"].as_str().unwrap_or_default()];
            let renewed = number(&row["at"]).is_some_and(|read| read > at)
                && number(&row["reset"]).is_some_and(|reset| reset > until + RESET_JUMP_SECONDS);
            until > now && !renewed
        }
        None => newest <= at,
    };
    holds.then(|| json!({ "at": at, "until": until }))
}
