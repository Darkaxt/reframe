//! Shared subscription quota reading for both `request_worker` and `request_audit`: parses `usage quota`'s
//! `providers` into one provider+bucket's figures (weekly window, short windows, reset credits, used-up state) and
//! evaluates auditor seats (Astra first, then Fable; floors apply to the auditor only, and are lifted in the last 32
//! hours before a weekly reset; a used-up window always blocks).

use reframe_services::usage;
use serde_json::Value;

use crate::tasks::Tasks;

/// Auditor floors: under 25% weekly or under 10% on a short window blocks an auditor seat, except within
/// [`NO_FLOOR_HOURS`] of the weekly reset or when the seat holds reset credits.
pub const WEEKLY_FLOOR: f64 = 25.0;
pub const SHORT_FLOOR: f64 = 10.0;
pub const NO_FLOOR_HOURS: f64 = 32.0;
const WEEKLY_MINUTES: f64 = 10_080.0;
/// A window with less than this percent left is used up: providers refuse before nothing at all is left.
const USED_UP_BELOW: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    pub remaining: f64,
    pub resets_at: Option<f64>,
}

/// One quota provider + bucket's current figures.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub weekly: Option<Window>,
    pub shorts: Vec<Window>,
    pub credits: u64,
    /// Whether any current window (weekly or short) has less than one percent left, or the provider itself refused for
    /// its limit and that still holds (reframe_services::usage).
    pub used_up: bool,
    /// Whether the provider's own refusal says so.
    pub refused: bool,
    /// Whether its sign-in is lost (sign_in.rs), which counts as used up without a reset.
    pub signed_out: bool,
    /// When the used-up windows will all have reset (seconds since the epoch), when known.
    pub used_up_until: Option<f64>,
}

impl Reading {
    pub fn has_reading(&self) -> bool {
        self.weekly.is_some() || !self.shorts.is_empty()
    }

    /// Whether anything tells how it stands: its figures, or its own refusal.
    pub fn is_known(&self) -> bool {
        self.has_reading() || self.used_up
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SeatStatus {
    pub eligible: bool,
    pub weekly: Option<f64>,
    /// When it becomes eligible (seconds since the epoch), when known.
    pub eligible_at: Option<f64>,
    pub note: String,
    /// Eligible only through reset credits (below a floor): a seat that is not wins over it.
    pub credited: bool,
}

fn seconds(value: &Value) -> Option<f64> {
    let n = value.as_f64().filter(|n| n.is_finite())?;
    Some(if n > 1e12 { n / 1000.0 } else { n })
}

/// The `providers` list of a `usage quota` answer (either top-level or under `quota`).
pub fn providers(reading: &Value) -> &[Value] {
    let root = if reading.get("quota").is_some() {
        &reading["quota"]
    } else {
        reading
    };
    root["providers"].as_array().map(Vec::as_slice).unwrap_or(&[])
}

/// The reading as it is now, from the profile's quota.json; a failed Codex read is an error, not low quota, unless ChatGPT is
/// known to be signed out ([`usable`]).
pub fn live(tasks: &Tasks) -> Result<Value, String> {
    let profile = tasks.dir.parent().unwrap_or(&tasks.dir);
    let answer = usage::quota(
        &usage::file_in(profile),
        Some(std::path::Path::new(usage::COORDINATOR_INBOX)),
        &usage::now,
        || usage::read_codex(usage::CODEX_TIMEOUT),
    );
    usable(profile, answer)
}

/// A reading with its providers' lost sign-ins marked. A Codex read that failed while ChatGPT is signed out says nothing
/// new: that seat is out, and the others keep their figures. Any other failure, and a store that cannot be used, is an error.
fn usable(profile: &std::path::Path, answer: Value) -> Result<Value, String> {
    let answer = crate::sign_in::marked(profile, answer);
    let signed_out = find_provider(providers(&answer), "codex").is_some_and(|codex| codex["signedOut"] == true);
    if signed_out && answer["storeError"].is_null() {
        return Ok(answer);
    }
    usage::require_codex(answer)
}

/// Finds a provider object by its `id` in `providers`.
pub fn find_provider<'a>(providers: &'a [Value], id: &str) -> Option<&'a Value> {
    providers.iter().find(|p| p["id"] == id)
}

/// Reads one provider's figures for `bucket` (e.g. `"codex"`, `"claude"`, `"gemini"`). A provider whose `state` is
/// `stale` still counts when its windows have `status: "current"`. Windows longer than a week (e.g. monthly) are
/// ignored.
pub fn read(provider: Option<&Value>, bucket: &str) -> Reading {
    let empty = Reading {
        weekly: None,
        shorts: Vec::new(),
        credits: 0,
        used_up: false,
        refused: false,
        signed_out: false,
        used_up_until: None,
    };
    let Some(provider) = provider else {
        return empty;
    };
    let mut weekly = None;
    let mut shorts = Vec::new();
    let refusal = provider.get("refused").filter(|refused| refused.is_object());
    let mut used_up_resets: Vec<Option<f64>> = refusal.iter().map(|refused| seconds(&refused["until"])).collect();
    for window in provider["windows"].as_array().into_iter().flatten() {
        if window["status"] != "current" || window["bucket"].as_str().is_some_and(|b| b != bucket) {
            continue;
        }
        // A window without a figure is no reading: neither full nor used up.
        let Some(remaining) = window["remainingPercent"].as_f64() else {
            continue;
        };
        let resets_at = seconds(&window["resetsAt"]);
        let minutes = window["windowMinutes"].as_f64().unwrap_or(0.0);
        if minutes > WEEKLY_MINUTES {
            continue;
        }
        let w = Window { remaining, resets_at };
        if remaining < USED_UP_BELOW {
            used_up_resets.push(resets_at);
        }
        if minutes == WEEKLY_MINUTES {
            weekly = Some(w);
        } else {
            shorts.push(w);
        }
    }
    let credits = provider["resetCredits"].as_u64().unwrap_or(0);
    let signed_out = provider["signedOut"] == true;
    let used_up = signed_out || !used_up_resets.is_empty();
    let used_up_until = used_up_resets.into_iter().flatten().reduce(f64::max);
    Reading {
        weekly,
        shorts,
        credits,
        used_up,
        refused: refusal.is_some(),
        signed_out,
        // Nothing ends that by itself.
        used_up_until: used_up_until.filter(|_| !signed_out),
    }
}

/// Why nothing can be given to a provider now: `spent`, or that nothing is known of it. None when something can.
pub fn out(reading: &Reading, now: f64) -> Option<String> {
    if reading.used_up {
        return Some(spent(reading, now));
    }
    (!reading.has_reading()).then(|| "no current quota reading".to_owned())
}

/// Why a used-up provider is left out, and until when: "refused for its limit, resets in 35 m".
pub fn spent(reading: &Reading, now: f64) -> String {
    if reading.signed_out {
        return "signed out: the owner has to sign in".into();
    }
    let why = if reading.refused {
        "refused for its limit"
    } else {
        "used up"
    };
    match reading.used_up_until {
        Some(at) => format!("{why}, resets in {}", format_duration(at - now)),
        None => format!("{why}, no reset time known"),
    }
}

/// Whether an auditor seat may audit now, and if not, from when.
pub fn seat_status(provider: Option<&Value>, bucket: &str, now: f64) -> SeatStatus {
    let unknown = |note: &str| SeatStatus {
        eligible: false,
        weekly: None,
        eligible_at: None,
        note: note.into(),
        credited: false,
    };
    if provider.is_none() {
        return unknown("no current quota reading");
    }
    let reading = read(provider, bucket);
    // A used-up window always blocks, even within 32 hours of a reset, and so does a refusal, also without any figure.
    if reading.used_up {
        return SeatStatus {
            eligible: false,
            weekly: reading.weekly.map(|weekly| weekly.remaining),
            eligible_at: reading.used_up_until,
            note: spent(&reading, now),
            credited: false,
        };
    }
    let Some(weekly) = reading.weekly else {
        return unknown("weekly window not reported");
    };
    let no_floor = weekly
        .resets_at
        .is_some_and(|r| r > now && r - now <= NO_FLOOR_HOURS * 3600.0);
    let mut blocked: Vec<Option<f64>> = Vec::new();
    if !no_floor {
        if weekly.remaining < WEEKLY_FLOOR {
            blocked.push(weekly.resets_at);
        }
        for short in &reading.shorts {
            if short.remaining < SHORT_FLOOR {
                blocked.push(short.resets_at);
            }
        }
    }
    if !blocked.is_empty() && reading.credits > 0 {
        return SeatStatus {
            eligible: true,
            weekly: Some(weekly.remaining),
            eligible_at: Some(now),
            note: format!(
                "below the floor, but {} reset credit{} held: the owner can reset its limits when they run out",
                reading.credits,
                if reading.credits == 1 { "" } else { "s" }
            ),
            credited: true,
        };
    }
    if !blocked.is_empty() {
        let at = blocked.iter().flatten().copied().reduce(f64::max);
        return SeatStatus {
            eligible: false,
            weekly: Some(weekly.remaining),
            eligible_at: at,
            note: "below the floor".into(),
            credited: false,
        };
    }
    let note =
        if no_floor && (weekly.remaining < WEEKLY_FLOOR || reading.shorts.iter().any(|s| s.remaining < SHORT_FLOOR)) {
            "resets within 32 h"
        } else {
            "ok"
        };
    SeatStatus {
        eligible: true,
        weekly: Some(weekly.remaining),
        eligible_at: Some(now),
        note: note.into(),
        credited: false,
    }
}

/// The seat that audits: seats in order of preference (Astra first, then Fable), a seat above its floors before one
/// eligible only through reset credits.
pub fn choose_seat(statuses: &[SeatStatus]) -> Option<usize> {
    statuses
        .iter()
        .position(|s| s.eligible && !s.credited)
        .or_else(|| statuses.iter().position(|s| s.eligible))
}

/// A percentage for a quota reason: a fraction left is not shown as nothing.
pub fn format_left(percent: f64) -> String {
    if percent > 0.0 && percent < 1.0 {
        "under 1%".into()
    } else {
        format!("{percent:.0}%")
    }
}

/// Formats a positive duration in seconds concisely for quota reasons (e.g. `"45 m"`, `"19 h"`, `"3 d"`).
pub fn format_duration(seconds: f64) -> String {
    let secs = seconds.max(0.0);
    if secs < 3600.0 {
        format!("{} m", ((secs / 60.0).round() as i64).max(1))
    } else if secs <= 48.0 * 3600.0 {
        format!("{} h", (secs / 3600.0).round() as i64)
    } else {
        format!("{} d", (secs / 86_400.0).round() as i64)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::audit;

    struct Folder(std::path::PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// What `usage::quota` answers when the Codex read failed and Claude has a figure.
    fn failed_read() -> Value {
        json!({ "codexError": "not signed in", "providers": [
            { "id": "codex", "state": "unavailable", "windows": [] },
            { "id": "claude", "state": "available", "windows": [{ "bucket": "claude", "status": "current",
                "windowMinutes": 10_080, "remainingPercent": 56.0, "resetsAt": 200_000.0 }] },
        ] })
    }

    // #976
    #[test]
    fn a_signed_out_chatgpt_leaves_the_other_seat_for_a_request_and_for_wait() {
        let folder = Folder(std::env::temp_dir().join(format!("reframe-quota-{}", crate::files::random_hex(8))));
        std::fs::create_dir_all(folder.0.join("tasks")).unwrap();
        let threads = |signed_out: Value, auditor: Value| {
            let list = json!({ "signedOut": signed_out, "threads": [
                { "id": "m1", "name": "Reframe", "provider": "claude", "openedBy": null }, auditor] });
            std::fs::write(folder.0.join("threads.json"), list.to_string()).unwrap();
        };
        let mut auditor = json!({ "id": "a1", "name": "Reframe Auditor", "provider": "openai", "openedBy": "m1",
            "model": "gpt-6.3-astra", "effort": "high" });
        let manager = Tasks {
            dir: folder.0.join("tasks"),
            session_id: "m1".into(),
        };
        let brief = folder.0.join("brief.md");
        std::fs::write(&brief, "Audit it.").unwrap();
        let ask = json!({ "project": "Reframe", "head": "abc1234", "base": "0001111", "brief_file": brief,
            "request": "Fix it", "reference": "none" });
        let mut sent: Vec<Value> = Vec::new();
        let mut post = |body: &[u8]| {
            sent.push(serde_json::from_slice(body).unwrap());
            true
        };

        // The audit runs on ChatGPT when its sign-in is lost.
        threads(json!([]), auditor.clone());
        let mut works = || {
            let mut reading = failed_read();
            reading["codexError"].take();
            reading["providers"][0] = json!({ "id": "codex", "state": "available", "windows": [{ "bucket": "codex",
                "status": "current", "windowMinutes": 10_080, "remainingPercent": 90.0, "resetsAt": 200_000.0 }] });
            usable(&folder.0, reading)
        };
        let first = audit::request(&manager, &ask, None, &mut works, &mut post, 1_000).unwrap();
        assert!(first.starts_with("wake"), "{first}");
        auditor["turnError"] = json!({ "text": "Not authenticated", "signIn": true, "at": 1_100 });
        let mut reads = || usable(&folder.0, failed_read());

        // Not known to be signed out: a failed read stays an error, and nothing is sent.
        threads(json!([]), auditor.clone());
        let mut none = |_: &[u8]| -> bool { panic!("sent") };
        let why = audit::request(&manager, &ask, None, &mut reads, &mut none, 2_000).unwrap_err();
        assert!(why.contains("not signed in"), "{why}");

        threads(json!(["openai"]), auditor);
        let status = json!({ "project": "Reframe", "status": true, "wait": true });
        let (answer, _) = audit::wait_status(&manager, &status, &|| false, &mut reads, 2_000).unwrap();
        assert!(answer.contains("can take the audit (56% weekly left)"), "{answer}");
        let second = audit::request(&manager, &ask, None, &mut reads, &mut post, 2_000).unwrap();
        assert!(
            second.starts_with("launch") && second.contains("signed out"),
            "{second}"
        );
        assert_eq!(sent.last().unwrap()["provider"], "claude");

        let mut unusable = failed_read();
        unusable["storeError"] = json!("the store could not be read");
        assert!(usable(&folder.0, unusable).is_err());
    }
}
