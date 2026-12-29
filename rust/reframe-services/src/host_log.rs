//! The host's log (`host.log` in the profile's host folder, one JSON object per line), as the host and the page gate
//! write it.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

/// Appends a line to the log in `dir`; there is nowhere to say it if that fails.
pub fn append(dir: &Path, pid: u32, message: &str, details: Value) {
    let mut entry = Map::new();
    entry.insert("at".into(), Value::String(iso_now()));
    entry.insert("pid".into(), json!(pid));
    entry.insert("message".into(), Value::String(message.into()));
    if let Value::Object(details) = details {
        entry.extend(details);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(dir.join("host.log")) {
        let _ = writeln!(file, "{}", Value::Object(entry));
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `Date.prototype.toISOString` of now.
pub fn iso_now() -> String {
    iso(now_ms())
}

pub fn iso(ms: u64) -> String {
    let (days, rest) = ((ms / 86_400_000) as i64, ms % 86_400_000);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_dates() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_788_998_400_123), "2026-09-10T00:00:00.123Z");
        assert_eq!(iso(951_782_400_000 + 3_723_004), "2000-02-29T01:02:03.004Z");
    }
}
