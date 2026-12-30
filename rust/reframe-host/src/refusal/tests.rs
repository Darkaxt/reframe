use serde_json::json;

use super::*;
use crate::quota;

const NOON: f64 = 1_798_545_600.0;

fn line(error: Value) -> Vec<u8> {
    let mut row = json!({ "type": "assistant", "timestamp": "2026-12-29T12:00:00.000Z", "isApiErrorMessage": true,
        "error": "rate_limit", "apiErrorStatus": 429, "message": { "model": "<synthetic>", "content": [] } });
    row.as_object_mut().unwrap().extend(error.as_object().unwrap().clone());
    serde_json::to_vec(&row).unwrap()
}

#[test]
fn claude_names_the_window_and_its_reset() {
    let limits = |kind: &str| json!({ "quotaLimits": { "status": "rejected", "resetsAt": NOON + 600.0, "rateLimitType": kind } });
    let refusal = in_transcript(&line(limits("seven_day"))).unwrap();
    assert_eq!(
        (refusal.provider, refusal.at, refusal.until, refusal.window),
        (Some("claude"), NOON, Some(NOON + 600.0), Some(10_080))
    );
    assert_eq!(in_transcript(&line(limits("five_hour"))).unwrap().window, Some(300));
    assert_eq!(
        in_transcript(&line(limits("seven_day_opus"))),
        None,
        "one model's limit"
    );
}

#[test]
fn chatgpts_client_drops_the_time_unless_the_message_has_it() {
    let said = |kind: Value, message: &str| {
        let error = json!({ "apiErrorType": kind, "apiErrorParams": { "server_message": message } });
        in_transcript(&line(error)).map(|refusal| (refusal.provider, refusal.until))
    };
    let usage = json!("usage_limit_reached");
    assert_eq!(said(usage, "The usage limit has been reached"), Some((None, None)));
    let cooling = "All credentials for model gpt-6.2-sol are cooling down";
    assert_eq!(said(Value::Null, cooling), Some((None, None)));
    let whole = r#"{"error": {"type": "usage_limit_reached", "resets_in_seconds": 3723}}"#;
    assert_eq!(
        said(json!("rate_limit_error"), whole),
        Some((None, Some(NOON + 3_723.0)))
    );
    // Too many requests at once is no limit used up, and a line that only quotes a refusal is none.
    assert_eq!(said(json!("rate_limit_error"), "Too many requests, slow down"), None);
    assert_eq!(
        in_transcript(br#"{"type":"user","message":"\"isApiErrorMessage\" usage limit"}"#),
        None
    );
}

#[test]
fn gemini_says_in_how_long() {
    let said = |error: &str| by_agy(&json!({ "error": error }), NOON as i64 * 1_000).map(|refusal| refusal.until);
    let refused = "RESOURCE_EXHAUSTED (code 429): Individual quota reached. Please upgrade your subscription to increase your limits.";
    assert_eq!(
        said(&format!("{refused} Resets in 34m42s.")),
        Some(Some(NOON + 2_082.0))
    );
    assert_eq!(said(&format!("{refused} Resets in 1d2h.")), Some(Some(NOON + 93_600.0)));
    assert_eq!(said(refused), Some(None));
    assert_eq!(said("NOT_FOUND (code 404): model not found"), None);
}

#[test]
fn a_kept_refusal_is_read_as_used_up_by_whoever_starts_later() {
    let profile = std::env::temp_dir().join(format!("reframe-refusal-{}", crate::files::random_hex(8)));
    std::fs::create_dir_all(&profile).unwrap();
    let threads = json!({ "threads": [{ "id": "t", "provider": "openai" }] });
    std::fs::write(profile.join("threads.json"), threads.to_string()).unwrap();
    let limits = json!({ "seven_day": { "used_percentage": 40.0, "resets_at": NOON + 90_000.0 } });
    let file = usage::file_in(&profile);
    let _ = usage::update(&file, |store| usage::ingest_claude(store, &limits, NOON - 60.0));
    let stop = json!({ "error": "Individual quota reached. Resets in 10m0s." });
    keep(&profile, "g", &by_agy(&stop, NOON as i64 * 1_000).unwrap(), NOON).unwrap();
    let claude =
        json!({ "quotaLimits": { "status": "rejected", "resetsAt": NOON + 90_000.0, "rateLimitType": "seven_day" } });
    keep(&profile, "c", &in_transcript(&line(claude)).unwrap(), NOON).unwrap();
    let gpt = json!({ "apiErrorType": "usage_limit_reached", "apiErrorParams": { "server_message": "x" } });
    keep(&profile, "t", &in_transcript(&line(gpt)).unwrap(), NOON).unwrap();
    // From the file alone, as after a restart of the host.
    let at = |now: f64| {
        let summary = usage::summary(&usage::read_store(&file).unwrap(), now);
        let used = |id: &str, bucket: &str| {
            let reading = quota::read(quota::find_provider(quota::providers(&summary), id), bucket);
            (reading.used_up, reading.used_up_until)
        };
        [
            used("antigravity", "gemini"),
            used("claude", "claude"),
            used("codex", "codex"),
        ]
    };
    let weekly = (true, Some(NOON + 90_000.0));
    assert_eq!(at(NOON + 1.0), [(true, Some(NOON + 600.0)), weekly, (true, None)]);
    assert_eq!(at(NOON + 601.0)[..2], [(false, None), weekly]);
    let _ = std::fs::remove_dir_all(&profile);
}
