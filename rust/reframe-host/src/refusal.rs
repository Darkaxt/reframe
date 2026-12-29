//! A provider that refuses a thread for its limit, in its own words: kept in the profile's quota.json, where the quota's
//! readers take it as used up (reframe_services::usage). It says so before a reading does: readings are minutes old,
//! and a provider refuses with a fraction of a percent left.
//!
//! What each client tells (real cases up to 29 December 2026):
//! - Claude: a line of the transcript with `quotaLimits` (`status: "rejected"`, `rateLimitType`, `resetsAt`), beside
//!   "You've hit your weekly limit · resets 9am (Europe/Madrid)".
//! - ChatGPT: the same line without `quotaLimits` and without a time, as the client keeps only the message of the
//!   proxy's answer: "The usage limit has been reached", or "All credentials for model … are cooling down". No real case
//!   was found: this is what the client writes when a server of our own answers so.
//! - Gemini: the error of agy's Stop hook, "Individual quota reached. Please upgrade your subscription to increase your
//!   limits. Resets in 34m42s."

use std::path::Path;

use memchr::memmem;
use reframe_services::usage;
use reframe_transcripts::overview::parse_timestamp;
use serde_json::Value;

use crate::audit::{field, read_threads};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Refusal {
    /// The quota's name for the provider, where the refusal shows it; else the thread's.
    provider: Option<&'static str>,
    at: f64,
    until: Option<f64>,
    /// The window's length in minutes, when it is named.
    window: Option<i64>,
}

/// From a line of a Claude Code transcript.
pub(crate) fn in_transcript(line: &[u8]) -> Option<Refusal> {
    memmem::find(line, b"\"isApiErrorMessage\"")?;
    let row: Value = serde_json::from_slice(line).ok()?;
    if row["isApiErrorMessage"] != true || row["error"] != "rate_limit" {
        return None;
    }
    let at = row["timestamp"].as_str().and_then(parse_timestamp)? as f64 / 1_000.0;
    let limits = &row["quotaLimits"];
    if limits["status"] == "rejected" {
        // Another limit (one model's, say) leaves the provider's others usable.
        let window = match limits["rateLimitType"].as_str()? {
            "five_hour" => 300,
            "seven_day" => 10_080,
            _ => return None,
        };
        return Some(Refusal {
            provider: Some("claude"),
            at,
            until: limits["resetsAt"].as_f64(),
            window: Some(window),
        });
    }
    let said = row["apiErrorParams"]["server_message"]
        .as_str()
        .or_else(|| row["message"]["content"][0]["text"].as_str())?;
    let limit = row["apiErrorType"] == "usage_limit_reached" || is_limit(said);
    limit.then(|| Refusal {
        provider: None,
        at,
        until: resets_in(said).map(|seconds| at + seconds),
        window: None,
    })
}

/// From agy's Stop hook, as its relay hands it on (agyhook.rs).
pub(crate) fn by_agy(stop: &Value, at_ms: i64) -> Option<Refusal> {
    let error = stop["error"].as_str().filter(|error| is_limit(error))?;
    let at = at_ms as f64 / 1_000.0;
    Some(Refusal {
        provider: Some("antigravity"),
        at,
        until: resets_in(error).map(|seconds| at + seconds),
        window: None,
    })
}

/// Whether it is a subscription's limit, not only too many requests at once.
fn is_limit(said: &str) -> bool {
    let said = said.to_ascii_lowercase();
    [
        "quota reached",
        "quota exceeded",
        "usage limit",
        "usage_limit_reached",
        "cooling down",
        "out of ai credits",
    ]
    .iter()
    .any(|words| said.contains(words))
}

/// The seconds until the reset: "Resets in 1h34m42s", or `resets_in_seconds` or `reset_seconds` of an answer in JSON.
fn resets_in(said: &str) -> Option<f64> {
    let said = said.to_ascii_lowercase();
    for key in ["resets_in_seconds", "reset_seconds"] {
        if let Some((_, rest)) = said.split_once(key) {
            let digits = rest.trim_start_matches(['"', '\\', ':', ' ']);
            let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
            return digits[..end].parse().ok();
        }
    }
    let (_, rest) = said.split_once("resets in ")?;
    let (mut total, mut number) = (None, String::new());
    for c in rest.chars() {
        let unit = match c {
            '0'..='9' => {
                number.push(c);
                continue;
            }
            ' ' if number.is_empty() => continue,
            'd' => 86_400.0,
            'h' => 3_600.0,
            'm' => 60.0,
            's' => 1.0,
            _ => break,
        };
        let Ok(count) = number.parse::<f64>() else {
            break;
        };
        *total.get_or_insert(0.0) += count * unit;
        number.clear();
    }
    total
}

/// Keeps it for the readers of the quota. A refusal whose time is over is nothing to keep.
pub(crate) fn keep(profile: &Path, thread: &str, refusal: &Refusal, now: f64) -> Result<(), String> {
    if refusal.until.is_some_and(|until| until <= now) {
        return Ok(());
    }
    let provider = match refusal.provider {
        Some(provider) => provider,
        None => {
            let threads = read_threads(profile)?;
            let provider = threads
                .iter()
                .find(|t| field(t, "id") == thread)
                .map(|t| field(t, "provider"));
            match provider {
                Some("openai") => "codex",
                Some("claude") => "claude",
                Some("gemini") => "antigravity",
                _ => return Ok(()),
            }
        }
    };
    let file = usage::file_in(profile);
    let kept = |store: &mut Value| usage::refuse(store, provider, refusal.at, refusal.until, refusal.window);
    usage::update(&file, kept).1
}

#[cfg(test)]
mod tests;
