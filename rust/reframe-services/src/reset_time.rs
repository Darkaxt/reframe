//! When an announced reset is expected, read from the announcement's text ("Reset landing tomorrow by 4pm PST"),
//! relative to when it was published. Only what the text plainly says: "in N hours" (or minutes), or a day (today,
//! tonight, tomorrow, a weekday, "December 20" or "20 Dec") and a time ("4pm", "4:30 pm", "16:00", "noon",
//! "midnight"), in a zone (PT, PST, PDT, MT, CT, ET and their S/D forms, UTC, GMT; none: US Pacific, where these
//! announcements come from). A day without a time is its end ("by tomorrow"); a time without a day is its next
//! occurrence. Anything else, or a result outside a day before to two weeks after publishing, is no answer.

/// The expected reset (unix seconds) an announcement's `text` gives, published at `published` (unix seconds).
pub fn expected_at(text: &str, published: f64) -> Option<f64> {
    let lower = text.to_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !(c.is_alphanumeric() || c == ':'))
        .filter(|t| !t.is_empty())
        .collect();
    let at = relative(&tokens, published).or_else(|| absolute(&tokens, published))?;
    (at > published - 86_400.0 && at < published + 14.0 * 86_400.0).then_some(at)
}

/// "in N hours" or "in N minutes".
fn relative(tokens: &[&str], published: f64) -> Option<f64> {
    tokens.windows(3).find_map(|w| {
        let n: f64 = w[1].parse().ok().filter(|_| w[0] == "in")?;
        let unit = match w[2] {
            "hour" | "hours" | "hr" | "hrs" | "h" => 3600.0,
            "minute" | "minutes" | "min" | "mins" => 60.0,
            _ => return None,
        };
        Some(published + n * unit)
    })
}

/// A day and a time in a zone.
fn absolute(tokens: &[&str], published: f64) -> Option<f64> {
    let zone = Zone::of(tokens);
    let published_day = local_day(published, zone);
    let day = day(tokens, published_day);
    let time = time(tokens);
    let (day, seconds) = match (day, time) {
        (None, None) => return None,
        (Some(day), Some(seconds)) => (day, seconds),
        (Some(day), None) => (day, 86_400),
        (None, Some(seconds)) => {
            let today = instant(published_day, seconds, zone);
            return Some(if today >= published {
                today
            } else {
                instant(published_day + 1, seconds, zone)
            });
        }
    };
    Some(instant(day, seconds, zone))
}

/// The day the text names, as days since 1970-01-01, from `today` (the publishing day in the zone).
fn day(tokens: &[&str], today: i64) -> Option<i64> {
    const WEEKDAYS: [&str; 7] = [
        "sunday",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
    ];
    for (i, token) in tokens.iter().enumerate() {
        match *token {
            "today" | "tonight" => return Some(today),
            "tomorrow" => return Some(today + 1),
            _ => {}
        }
        if let Some(weekday) = WEEKDAYS.iter().position(|w| w == token) {
            return Some(today + (weekday as i64 - weekday_of(today)).rem_euclid(7));
        }
        if let Some(month) = month(token) {
            // A month without a day next to it ("limits may reset") is not a date.
            let Some(date) = [tokens.get(i + 1), i.checked_sub(1).and_then(|p| tokens.get(p))]
                .into_iter()
                .flatten()
                .find_map(|t| day_of_month(t))
            else {
                continue;
            };
            let (year, _, _) = civil_from_days(today);
            let this_year = days_from_civil(year, month, date);
            return Some(if this_year < today - 180 {
                days_from_civil(year + 1, month, date)
            } else {
                this_year
            });
        }
    }
    None
}

fn month(token: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    // A whole name, or its first three or four letters ("dec", "sept").
    let index = MONTHS
        .iter()
        .position(|m| *m == token || (3..=4).contains(&token.len()) && m.starts_with(token))?;
    Some(index as u32 + 1)
}

fn day_of_month(token: &str) -> Option<u32> {
    let digits = token.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let suffix = &token[digits.len()..];
    if !matches!(suffix, "" | "st" | "nd" | "rd" | "th") {
        return None;
    }
    digits.parse().ok().filter(|d| (1..=31).contains(d))
}

/// Seconds after midnight: "4pm", "4 pm", "4:30pm", "16:00", "noon", "midnight". A bare number is not a time.
fn time(tokens: &[&str]) -> Option<u32> {
    for (i, token) in tokens.iter().enumerate() {
        match *token {
            "noon" | "midday" => return Some(12 * 3600),
            "midnight" => return Some(24 * 3600),
            _ => {}
        }
        let (clock, mut meridiem) = match token.strip_suffix("am").or_else(|| token.strip_suffix("pm")) {
            Some(clock) => (clock, Some(token.ends_with("pm"))),
            None => (*token, None),
        };
        if meridiem.is_none() {
            meridiem = match tokens.get(i + 1) {
                Some(&"am") => Some(false),
                Some(&"pm") => Some(true),
                _ => None,
            };
        }
        let parsed = match clock.split_once(':') {
            Some((h, m)) => h.parse::<u32>().ok().zip(m.parse::<u32>().ok().filter(|m| *m < 60)),
            None if meridiem.is_some() => clock.parse::<u32>().ok().map(|h| (h, 0)),
            None => None,
        };
        let Some((hours, minutes)) = parsed else {
            continue;
        };
        let hours = match meridiem {
            Some(pm) if (1..=12).contains(&hours) => hours % 12 + if pm { 12 } else { 0 },
            None if hours < 24 => hours,
            _ => continue,
        };
        return Some(hours * 3600 + minutes * 60);
    }
    None
}

/// A US zone (its standard offset, and whether the text fixed standard or daylight time) or UTC.
#[derive(Clone, Copy)]
struct Zone {
    standard: i64,
    daylight: Option<bool>,
}

impl Zone {
    fn of(tokens: &[&str]) -> Zone {
        for token in tokens {
            let (standard, daylight) = match *token {
                "utc" | "gmt" => {
                    return Zone {
                        standard: 0,
                        daylight: Some(false),
                    }
                }
                "pt" | "pacific" => (-8, None),
                "pst" => (-8, Some(false)),
                "pdt" => (-8, Some(true)),
                "mt" | "mountain" => (-7, None),
                "mst" => (-7, Some(false)),
                "mdt" => (-7, Some(true)),
                "ct" | "central" => (-6, None),
                "cst" => (-6, Some(false)),
                "cdt" => (-6, Some(true)),
                "et" | "eastern" => (-5, None),
                "est" => (-5, Some(false)),
                "edt" => (-5, Some(true)),
                _ => continue,
            };
            return Zone { standard, daylight };
        }
        Zone {
            standard: -8,
            daylight: None,
        }
    }

    /// The offset in seconds on a local day.
    fn offset(self, day: i64) -> i64 {
        let daylight = self.daylight.unwrap_or_else(|| self.standard != 0 && us_daylight(day));
        (self.standard + i64::from(daylight)) * 3600
    }
}

/// US daylight saving time: from the second Sunday of March to the first Sunday of November (by day).
fn us_daylight(day: i64) -> bool {
    let (year, _, _) = civil_from_days(day);
    let sunday_from = |date: i64| date + (7 - weekday_of(date)).rem_euclid(7);
    let start = sunday_from(days_from_civil(year, 3, 1)) + 7;
    let end = sunday_from(days_from_civil(year, 11, 1));
    (start..end).contains(&day)
}

fn local_day(at: f64, zone: Zone) -> i64 {
    let standard = (at as i64 + zone.standard * 3600).div_euclid(86_400);
    (at as i64 + zone.offset(standard)).div_euclid(86_400)
}

fn instant(day: i64, seconds: u32, zone: Zone) -> f64 {
    (day * 86_400 + i64::from(seconds) - zone.offset(day)) as f64
}

/// 0 for Sunday.
fn weekday_of(day: i64) -> i64 {
    (day + 4).rem_euclid(7)
}

/// Days since 1970-01-01 (Howard Hinnant's days_from_civil).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcements_give_their_reset_time() {
        // 2026-12-19 04:41:43 UTC, 18 December 20:41 in Pacific time: tomorrow 4pm PST is 20 December 00:00 UTC.
        let published = 1_797_655_303.0;
        let said = "OK fine. Reset landing tomorrow by 4pm PST. Merry GPT-6.3 Astra.";
        assert_eq!(expected_at(said, published), Some(1_797_724_800.0));
        assert_eq!(
            expected_at("Limits reset in 3 hours.", published),
            Some(published + 10_800.0)
        );
        assert_eq!(expected_at("Back by tomorrow.", published), Some(1_797_753_600.0));
        // Friday 18 December 17:00 UTC: Monday 9am ET.
        assert_eq!(
            expected_at("Resetting Monday at 9 am ET", 1_797_613_200.0),
            Some(1_797_861_600.0)
        );
        assert_eq!(
            expected_at("Reset on Dec 24th at noon UTC", published),
            Some(1_798_113_600.0)
        );
        // Summer: Pacific time is PDT. 1 July 15:00 UTC: 2 July 10:00 PT.
        assert_eq!(expected_at("July 2, 10:00 PT", 1_782_918_000.0), Some(1_783_011_600.0));
    }

    #[test]
    fn other_text_gives_nothing() {
        let published = 1_797_655_303.0;
        for text in [
            "Merry GPT-6.3 Astra.",
            "Turning on video won't use up your allowance any faster.",
            "Back to 100%. What will you do this weekend?",
            "Reset on 3 March 2027 at 4pm",
            "Limits may reset soon.",
            "See https://resets.pro for the team's notes.",
        ] {
            assert_eq!(expected_at(text, published), None, "{text}");
        }
    }

    #[test]
    fn civil_days_round_trip() {
        for days in [-1, 0, 59, 365, 20_000, 20_806] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(weekday_of(days_from_civil(2026, 12, 18)), 5);
    }
}
