// Adapted from OpenClaude's src/services/api/codexUsage.ts:
// https://github.com/Twigpine/openclaude/blob/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src/services/api/codexUsage.ts
use serde_json::{json, Value};
use std::{io::Read, time::Duration};

const ENDPOINT: &str = "https://chatgpt.com/backend-api/wham/usage";
const MAX_BODY_BYTES: usize = 256 * 1024;

/// Fetch usage with the direct-turn agent and credentials. Returned reset times
/// are Unix seconds, as used by Reframe quota consumers.
pub fn usage(agent: &ureq::Agent, key: &str, account: &str) -> Result<Value, String> {
    fetch(agent, key, account).map(|p| normalize(&p))
}

pub(crate) fn fetch(agent: &ureq::Agent, key: &str, account: &str) -> Result<Value, String> {
    if key.trim().is_empty() || account.trim().is_empty() {
        return Err("Codex usage credentials are missing".into());
    }
    let mut response = agent
        .get(ENDPOINT)
        .config()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {key}"))
        .header("chatgpt-account-id", account)
        .header("originator", "openclaude")
        .call()
        .map_err(|_| "Codex usage request failed")?;
    if !response.status().is_success() {
        return Err("Codex usage request failed".into());
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take((MAX_BODY_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read Codex usage response")?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err("Codex usage response exceeded its size limit".into());
    }
    let payload: Value = serde_json::from_slice(&bytes).map_err(|_| "Invalid Codex usage response")?;
    if !payload.is_object() && !payload.is_array() {
        return Err("Invalid Codex usage response".into());
    }
    Ok(payload)
}

fn get<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| value.get(*name).filter(|v| !v.is_null()))
}

fn number(value: &Value, names: &[&str]) -> Option<f64> {
    names
        .iter()
        .find_map(|name| value[*name].as_f64().filter(|n| n.is_finite()))
}

fn window(value: &Value) -> Option<Value> {
    let percent = number(value, &["used_percent", "usedPercent"])?;
    let mut result = json!({"usedPercent": percent.clamp(0.0, 100.0)});
    if let Some(minutes) = number(value, &["window_minutes", "windowDurationMins"])
        .or_else(|| number(value, &["limit_window_seconds"]).map(|n| (n / 60.0).round()))
        .filter(|n| *n > 0.0)
    {
        result["windowMinutes"] = json!(minutes);
    }
    if let Some(reset) =
        number(value, &["resets_at", "resetsAt", "reset_at"]).filter(|n| (0.0..=253_402_300_799.0).contains(n))
    {
        result["resetsAt"] = json!(reset);
    }
    Some(result)
}

fn credits(value: &Value) -> Option<Value> {
    let has_credits = value["has_credits"]
        .as_bool()
        .or_else(|| value["hasCredits"].as_bool())
        .unwrap_or(false);
    let unlimited = value["unlimited"].as_bool().unwrap_or(false);
    let balance = value["balance"]
        .as_str()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .or_else(|| value["balance"].as_f64())
        .filter(|n| n.is_finite() && *n >= 0.0);
    if !has_credits && !unlimited && balance.is_none() {
        return None;
    }
    let mut result = json!({"hasCredits": has_credits, "unlimited": unlimited});
    if let Some(balance) = balance {
        result["balance"] = json!(balance.to_string());
    }
    Some(result)
}

fn snapshot(value: &Value, name: &str, fallback_credits: Option<Value>) -> Option<Value> {
    let primary = window(&value["primary"]).or_else(|| window(&value["primary_window"]));
    let secondary = window(&value["secondary"]).or_else(|| window(&value["secondary_window"]));
    let credits = credits(&value["credits"]).or(fallback_credits);
    if primary.is_none() && secondary.is_none() && credits.is_none() {
        return None;
    }
    let mut result = json!({"limitName": name});
    for (key, field) in [("primary", primary), ("secondary", secondary), ("credits", credits)] {
        if let Some(field) = field {
            result[key] = field;
        }
    }
    Some(result)
}

fn collection(out: &mut Vec<Value>, value: &Value, prefix: &str) {
    // Never echo server-controlled names or collection keys into the client.
    let mut add = |index, entry: &Value, known_name: Option<&str>| {
        let fallback = if index == 0 {
            prefix.to_owned()
        } else {
            format!("{prefix}-{}", index + 1)
        };
        out.extend(snapshot(entry, known_name.unwrap_or(&fallback), None));
    };
    if let Some(items) = value.as_array() {
        for (index, entry) in items.iter().enumerate() {
            add(index, entry, None);
        }
    } else if let Some(items) = value.as_object() {
        for (index, (key, entry)) in items.iter().enumerate() {
            let known_name = match key.as_str() {
                "codex" => Some("codex"),
                "code_review" | "code review" => Some("code review"),
                _ => None,
            };
            add(index, entry, known_name);
        }
    }
}

fn normalize(payload: &Value) -> Value {
    let mut snapshots = Vec::new();
    if payload.is_array() {
        collection(&mut snapshots, payload, "codex");
    } else if [
        "rate_limit",
        "code_review_rate_limit",
        "additional_rate_limits",
        "additionalRateLimits",
    ]
    .iter()
    .any(|key| payload.get(*key).is_some())
    {
        snapshots.extend(snapshot(&payload["rate_limit"], "codex", credits(&payload["credits"])));
        snapshots.extend(snapshot(&payload["code_review_rate_limit"], "code review", None));
        if let Some(extra) = get(payload, &["additional_rate_limits", "additionalRateLimits"]) {
            collection(&mut snapshots, extra, "additional");
        }
    } else if let Some(items) = get(
        payload,
        &[
            "rate_limits",
            "rateLimits",
            "rate_limits_by_limit_id",
            "rateLimitsByLimitId",
        ],
    ) {
        snapshots.extend(snapshot(&Value::Null, "codex", credits(&payload["credits"])));
        collection(&mut snapshots, items, "codex");
    } else {
        snapshots.extend(snapshot(payload, "codex", None));
    }
    let mut result = json!({"snapshots": snapshots});
    for key in ["plan_type", "planType"] {
        let plan = match payload[key].as_str().map(str::trim) {
            Some("free") => "free",
            Some("go") => "go",
            Some("plus") => "plus",
            Some("pro") => "pro",
            Some("team") => "team",
            Some("team_max") => "team_max",
            Some("business") => "business",
            Some("enterprise") => "enterprise",
            Some("edu") => "edu",
            _ => continue,
        };
        result["planType"] = json!(plan);
        break;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_windows_and_credit_fallback() {
        let result = normalize(&json!({
            "plan_type": "plus",
            "rate_limit": { "primary_window": {"used_percent": 38, "limit_window_seconds": 18000, "reset_at": 1775154358} },
            "code_review_rate_limit": { "secondary_window": {"usedPercent": 0, "windowDurationMins": 10080} },
            "credits": {"has_credits": true, "balance": "25.20"},
            "additionalRateLimits": [{"primary": {"usedPercent": 17}}]
        }));
        assert_eq!(
            result,
            json!({"planType": "plus", "snapshots": [
                {"limitName": "codex", "primary": {"usedPercent": 38.0, "windowMinutes": 300.0, "resetsAt": 1775154358.0},
                    "credits": {"hasCredits": true, "unlimited": false, "balance": "25.2"}},
                {"limitName": "code review", "secondary": {"usedPercent": 0.0, "windowMinutes": 10080.0}},
                {"limitName": "additional", "primary": {"usedPercent": 17.0}}
            ]})
        );
    }

    #[test]
    fn collection_drops_identity_and_malformed_fields() {
        let result = normalize(&json!({
            "planType": "private-plan",
            "email": "private-email",
            "rateLimitsByLimitId": {
                "private-key": {"limitName": "private-name", "primary": {"used_percent": 12, "resets_at": "private-reset"},
                    "secondary": {"usedPercent": "private-percent"}, "credits": {"balance": "private-balance"}}
            }
        }));
        assert_eq!(
            result,
            json!({"snapshots": [{"limitName": "codex", "primary": {"usedPercent": 12.0}}]})
        );
    }

    #[test]
    fn accepts_array_direct_and_credits_only_shapes() {
        let window = json!({"primary": {"used_percent": 12, "resets_at": 1700000000}});
        let direct = normalize(&window);
        assert_eq!(normalize(&json!([window])), direct);
        assert_eq!(direct["snapshots"][0]["primary"]["resetsAt"], json!(1700000000.0));
        assert_eq!(
            normalize(&json!({"credits": {"unlimited": true}}))["snapshots"][0]["credits"]["unlimited"],
            true
        );
        assert_eq!(normalize(&Value::Null), json!({"snapshots": []}));
    }
}
