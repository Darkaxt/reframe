//! When an announced reset is expected, read from the announcement's text ("Reset landing tomorrow by 4pm PST"),
//! relative to when it was published. Only what the text plainly says: "in N hours" (or minutes), or a day (today,
//! tonight, tomorrow, a weekday, "December 20", "20 Dec", "Dec 24 2027") and a clock time ("4pm", "4 pm", "4:30pm",
//! "16:00", "noon", "midnight"), in a zone (PT, PST, PDT, MT, CT, ET and their S/D forms, UTC, GMT; none: US Pacific,
//! where these announcements come from). A day without a time is its end ("by tomorrow"); a time without a day is its
//! next occurrence after publishing. Links, versions ("GPT-6.3"), percentages and other numbers are not read; an
//! invalid date, or a result outside a day before to two weeks after publishing, is no answer.

/// The expected reset (unix seconds) an announcement's `text` gives, published at `published` (unix seconds).
pub fn expected_at(text: &str, published: f64) -> Option<f64> {
    let words = words(text);
    let at = relative(&words, published).or_else(|| absolute(&words, published))?;
    (at >= published - 86_400.0 && at <= published + 14.0 * 86_400.0).then_some(at)
}

/// A limits boost an announcement gives: its multiplier ("up to 2x", "2×", "1.5x", "double", "triple") and, when the
/// text says, when it ends ("until Jan 3, 4pm PT", "through Sunday": after the word, read as [`expected_at`] reads a
/// day and time within that word's sentence, at most 90 days after publishing). Only in a text about limits or usage,
/// and a multiplier above 1 and at most 10 that is not a plan's name ("Max 5x", "5x subscribers") or a speed or a cost
/// ("2x faster", "counts 2x against").
pub fn boost(text: &str, published: f64) -> Option<(f64, Option<f64>)> {
    let words = words(text);
    let about_limits = words.iter().any(|w| {
        matches!(
            w.as_str(),
            "limit" | "limits" | "usage" | "allowance" | "allowances" | "quota" | "quotas" | "rate"
        )
    });
    if !about_limits {
        return None;
    }
    let factor = (0..words.len()).find_map(|i| {
        let after = words.get(i + 1).map(String::as_str);
        let named_or_cost = i.checked_sub(1).is_some_and(|b| words[b] == "max")
            || matches!(
                after,
                Some(
                    "plan"
                        | "plans"
                        | "tier"
                        | "tiers"
                        | "users"
                        | "subscribers"
                        | "subscription"
                        | "subscriptions"
                        | "faster"
                        | "slower"
                        | "against"
                        | "toward"
                        | "towards"
                        | "credits"
                        | "cost"
                        | "costs"
                )
            );
        if named_or_cost {
            None
        } else {
            multiplier(&words[i])
        }
    })?;
    let until = sentences(text)
        .into_iter()
        .find_map(|sentence| {
            let words = self::words(sentence);
            let i = words
                .iter()
                .position(|w| matches!(w.as_str(), "until" | "till" | "through" | "thru"))?;
            Some(absolute(&words[i + 1..], published))
        })
        .flatten()
        .filter(|at| *at > published && *at <= published + 90.0 * 86_400.0);
    Some((factor, until))
}

/// The text's sentences: a '.', '!' or '?' then a space and a capital ends one ("Jan. 3" does not).
fn sentences(text: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = Vec::new();
    let mut start = 0;
    for (k, &(i, c)) in chars.iter().enumerate() {
        let ends = matches!(c, '.' | '!' | '?')
            && chars.get(k + 1).is_some_and(|(_, n)| n.is_whitespace())
            && chars.get(k + 2).is_some_and(|(_, n)| n.is_uppercase())
            && !["a.m", "p.m"].iter().any(|m| text[..i].to_lowercase().ends_with(m));
        if ends {
            out.push(&text[start..i + c.len_utf8()]);
            start = i + c.len_utf8();
        }
    }
    out.push(&text[start..]);
    out
}

/// "2x", "2×", "1.5x", "double(d)", "twice", "triple(d)": the factor, above 1 and at most 10.
fn multiplier(word: &str) -> Option<f64> {
    let factor = match word {
        "double" | "doubled" | "doubling" | "twice" => 2.0,
        "triple" | "tripled" | "tripling" => 3.0,
        _ => {
            let n = word.strip_suffix('x').or_else(|| word.strip_suffix('×'))?;
            if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                return None;
            }
            n.parse().ok()?
        }
    };
    (factor > 1.0 && factor <= 10.0).then_some(factor)
}

/// The words, lower case, without the punctuation around them ("5%" and "GPT-6.3" stay as they are); links are left
/// out.
fn words(text: &str) -> Vec<String> {
    const AROUND: &[char] = &[
        '.', ',', ';', ':', '!', '?', '(', ')', '[', ']', '"', '\'', '“', '”', '‘', '’', '…',
    ];
    text.split_whitespace()
        .filter(|w| !w.contains('/') && !w.to_lowercase().starts_with("www."))
        .map(|w| w.trim_matches(AROUND).to_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

/// A plain number of at most five digits.
fn number(word: &str) -> Option<u32> {
    if word.is_empty() || word.len() > 5 || !word.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    word.parse().ok()
}

/// "in N hours" or "in N minutes".
fn relative(words: &[String], published: f64) -> Option<f64> {
    words.windows(3).find_map(|w| {
        let n = number(&w[1]).filter(|_| w[0] == "in")?;
        let unit = match w[2].as_str() {
            "hour" | "hours" | "hr" | "hrs" => 3600.0,
            "minute" | "minutes" | "min" | "mins" => 60.0,
            _ => return None,
        };
        Some(published + f64::from(n) * unit)
    })
}

/// A day and a time in a zone.
fn absolute(words: &[String], published: f64) -> Option<f64> {
    let zone = Zone::of(words);
    let today = zone.local(published).div_euclid(86_400);
    let mut used = vec![false; words.len()];
    let time = time(words, &mut used);
    let day = match day(words, &used, today) {
        Day::Named(day) => Some(day),
        Day::None => None,
        Day::Invalid => return None,
    };
    Some(match (day, time) {
        (None, None) => return None,
        (Some(day), Some(seconds)) => zone.instant(day, seconds),
        (Some(day), None) => zone.instant(day, 86_400),
        // The first time that clock shows after publishing (around a change of daylight time, an hour may come
        // twice or not at all).
        (None, Some(seconds)) => (today..today + 3)
            .flat_map(|day| zone.candidates(day, seconds))
            .filter(|at| *at > published)
            .min_by(f64::total_cmp)?,
    })
}

/// Seconds after midnight of the first clock time ("4pm", "4 pm", "4:30pm", "16:00", "noon", "midnight"); the words it
/// takes are marked in `used`. A bare number is not a time.
fn time(words: &[String], used: &mut [bool]) -> Option<u32> {
    let meridiem_of = |w: &str| match w {
        "am" | "a.m" => Some(false),
        "pm" | "p.m" => Some(true),
        _ => None,
    };
    for (i, word) in words.iter().enumerate() {
        match word.as_str() {
            "noon" | "midday" => {
                used[i] = true;
                return Some(12 * 3600);
            }
            "midnight" => {
                used[i] = true;
                return Some(24 * 3600);
            }
            _ => {}
        }
        let (clock, meridiem, takes_next) = match word.strip_suffix("am").or_else(|| word.strip_suffix("pm")) {
            Some(clock) => (clock, Some(word.ends_with("pm")), false),
            None => match words.get(i + 1).and_then(|w| meridiem_of(w)) {
                Some(pm) => (word.as_str(), Some(pm), true),
                None => (word.as_str(), None, false),
            },
        };
        let parsed = match clock.split_once(':') {
            Some((h, m)) if (1..=2).contains(&h.len()) && m.len() == 2 => number(h).zip(number(m).filter(|m| *m < 60)),
            Some(_) => None,
            None if meridiem.is_some() && clock.len() <= 2 => number(clock).map(|h| (h, 0)),
            None => None,
        };
        let hours = match (parsed, meridiem) {
            (Some((h, _)), Some(pm)) if (1..=12).contains(&h) => h % 12 + if pm { 12 } else { 0 },
            (Some((h, _)), None) if h < 24 => h,
            _ => continue,
        };
        let minutes = parsed.map_or(0, |(_, m)| m);
        used[i] = true;
        if takes_next {
            used[i + 1] = true;
        }
        return Some(hours * 3600 + minutes * 60);
    }
    None
}

enum Day {
    None,
    Named(i64),
    Invalid,
}

/// The day the text names, as days since 1970-01-01, from `today` (the publishing day in the zone); words in `used`
/// (the clock time) are not read as a date.
fn day(words: &[String], used: &[bool], today: i64) -> Day {
    const WEEKDAYS: [&str; 7] = [
        "sunday",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
    ];
    let free = |i: usize| words.get(i).filter(|_| !used[i]).map(String::as_str);
    // A date first ("Monday, December 28": the weekday only names it).
    for (i, word) in words.iter().enumerate() {
        let Some(month) = month(word) else { continue };
        // The day of the month next to it ("Dec 24", "24 Dec"), then perhaps a year ("Dec 24 2027", "24 Dec 2027").
        // A month without one ("limits may reset") is not a date, nor is "5 may" unless a time, a year or nothing
        // follows (may_ends_a_date).
        let after = free(i + 1).and_then(day_of_month);
        let before = i
            .checked_sub(1)
            .and_then(free)
            .and_then(day_of_month)
            .filter(|_| word != "may" || may_ends_a_date(words, used, i + 1));
        let (date, year_at) = match (after, before) {
            (Some(date), _) => (date, i + 2),
            (None, Some(date)) => (date, i + 1),
            (None, None) => continue,
        };
        let (this_year, _, _) = civil_from_days(today);
        let year = match free(year_at).filter(|w| w.len() == 4).and_then(number) {
            Some(year) => i64::from(year),
            // Late in the year, an early month is next year's.
            None if days_from_civil(this_year, month, 1) + 31 < today - 150 => this_year + 1,
            None => this_year,
        };
        if date == 0 || date > days_in_month(year, month) {
            return Day::Invalid;
        }
        return Day::Named(days_from_civil(year, month, date));
    }
    for word in words {
        match word.as_str() {
            "today" | "tonight" => return Day::Named(today),
            "tomorrow" => return Day::Named(today + 1),
            _ => {}
        }
        if let Some(weekday) = WEEKDAYS.iter().position(|w| w == word) {
            return Day::Named(today + (weekday as i64 - weekday_of(today)).rem_euclid(7));
        }
    }
    Day::None
}

/// Whether "5 may" is a date by what follows it: nothing, "at"/"by"/"on", the clock time or a year ("5 May at noon",
/// "5 May 2027"); "tier 5 may get" is not.
fn may_ends_a_date(words: &[String], used: &[bool], next: usize) -> bool {
    match words.get(next) {
        None => true,
        Some(word) => {
            used[next] || matches!(word.as_str(), "at" | "by" | "on") || word.len() == 4 && number(word).is_some()
        }
    }
}

fn month(word: &str) -> Option<u32> {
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
    // A whole name, its first three letters ("dec"), or "sept".
    let index = MONTHS
        .iter()
        .position(|m| *m == word || word.len() == 3 && m.starts_with(word) || word == "sept" && *m == "september")?;
    Some(index as u32 + 1)
}

fn day_of_month(word: &str) -> Option<u32> {
    let digits = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    if digits.len() > 2 || !matches!(&word[digits.len()..], "" | "st" | "nd" | "rd" | "th") {
        return None;
    }
    number(digits)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// A US zone (its standard offset in hours, and whether the text fixed standard or daylight time) or UTC.
#[derive(Clone, Copy)]
struct Zone {
    standard: i64,
    daylight: Option<bool>,
}

impl Zone {
    fn of(words: &[String]) -> Zone {
        for word in words {
            let (standard, daylight) = match word.as_str() {
                "utc" | "gmt" => (0, Some(false)),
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

    /// US daylight time in a year, as local (wall clock) seconds since 1970: from 2:00 on the second Sunday of March
    /// to 2:00 (daylight time) on the first Sunday of November.
    fn daylight_span(year: i64) -> (i64, i64) {
        let sunday_from = |date: i64| date + (7 - weekday_of(date)).rem_euclid(7);
        let start = sunday_from(days_from_civil(year, 3, 1)) + 7;
        let end = sunday_from(days_from_civil(year, 11, 1));
        (start * 86_400 + 2 * 3600, end * 86_400 + 2 * 3600)
    }

    /// The local (wall clock) seconds of an instant.
    fn local(self, at: f64) -> i64 {
        let at = at.floor() as i64;
        let daylight = self.daylight.unwrap_or_else(|| {
            let (year, _, _) = civil_from_days((at + self.standard * 3600).div_euclid(86_400));
            let (start, end) = Self::daylight_span(year);
            // As instants: the start is 2:00 standard time, the end 2:00 daylight time.
            (start - self.standard * 3600..end - (self.standard + 1) * 3600).contains(&at)
        });
        at + (self.standard + i64::from(daylight)) * 3600
    }

    /// The instants a local day and time can be: one, two in the repeated hour of November, none in the hour skipped in
    /// March (a zone with daylight time fixed by the text has exactly one).
    fn candidates(self, day: i64, seconds: u32) -> Vec<f64> {
        if self.daylight.is_some() || self.standard == 0 {
            return vec![self.instant(day, seconds)];
        }
        let local = day * 86_400 + i64::from(seconds);
        [0, 1]
            .into_iter()
            .map(|daylight| (local - (self.standard + daylight) * 3600) as f64)
            .filter(|at| self.local(*at) == local)
            .collect()
    }

    /// The instant of a local day and time; the repeated hour in November counts as daylight time.
    fn instant(self, day: i64, seconds: u32) -> f64 {
        let local = day * 86_400 + i64::from(seconds);
        let daylight = self.daylight.unwrap_or_else(|| {
            let (year, _, _) = civil_from_days(day);
            let (start, end) = Self::daylight_span(year);
            (start..end).contains(&local)
        });
        (local - (self.standard + i64::from(daylight)) * 3600) as f64
    }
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

    /// Unix seconds of a UTC date and time.
    fn utc(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> f64 {
        (days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60) as f64
    }

    #[test]
    fn announcements_give_their_reset_time() {
        // 2026-12-19 04:41:43 UTC, 18 December 20:41 in Pacific time: tomorrow 4pm PST is 20 December 00:00 UTC.
        let published = 1_797_655_303.0;
        assert_eq!(published, utc(2026, 12, 19, 4, 41) + 43.0);
        let said = "OK fine. Reset landing tomorrow by 4pm PST. Merry GPT-6.3 Astra.";
        assert_eq!(expected_at(said, published), Some(utc(2026, 12, 20, 0, 0)));
        assert_eq!(
            expected_at("Limits reset in 3 hours.", published),
            Some(published + 10_800.0)
        );
        // The end of 19 December in Pacific time.
        assert_eq!(
            expected_at("Back by tomorrow.", published),
            Some(utc(2026, 12, 20, 8, 0))
        );
        assert_eq!(
            expected_at("tomorrow: 4pm UTC", published),
            Some(utc(2026, 12, 20, 16, 0))
        );
        assert_eq!(
            expected_at("Reset on 20 Dec 4 pm UTC", published),
            Some(utc(2026, 12, 20, 16, 0))
        );
        assert_eq!(
            expected_at("Reset on Dec 24th at noon UTC", published),
            Some(utc(2026, 12, 24, 12, 0))
        );
        assert_eq!(
            expected_at("Dec 24 2026, 16:00 UTC", published),
            Some(utc(2026, 12, 24, 16, 0))
        );
        // Friday 18 December 17:00 UTC: Monday 9am ET.
        assert_eq!(
            expected_at("Resetting Monday at 9 am ET", utc(2026, 12, 18, 17, 0)),
            Some(utc(2026, 12, 21, 14, 0))
        );
        // Summer: Pacific time is PDT.
        assert_eq!(
            expected_at("July 2, 10:00 PT", utc(2026, 7, 1, 15, 0)),
            Some(utc(2026, 7, 2, 17, 0))
        );
        // Late December names January of the next year.
        assert_eq!(
            expected_at("Jan 2 at noon UTC", utc(2026, 12, 28, 0, 0)),
            Some(utc(2027, 1, 2, 12, 0))
        );
        // A time without a day: its next occurrence, strictly after publishing.
        assert_eq!(
            expected_at("at 4pm UTC", utc(2026, 12, 19, 16, 0)),
            Some(utc(2026, 12, 20, 16, 0))
        );
        // The horizon's ends count.
        assert_eq!(
            expected_at("in 20160 minutes", published),
            Some(published + 14.0 * 86_400.0)
        );
        assert_eq!(
            expected_at("in 10080 minutes", published),
            Some(published + 7.0 * 86_400.0)
        );
        // A weekday next to a date only names it.
        assert_eq!(
            expected_at("Monday, December 28 at noon UTC", published),
            Some(utc(2026, 12, 28, 12, 0))
        );
        assert_eq!(
            expected_at("May 5 at noon UTC", utc(2026, 5, 2, 12, 0)),
            Some(utc(2026, 5, 5, 12, 0))
        );
        assert_eq!(
            expected_at("Reset on 5 May at noon UTC", utc(2026, 5, 2, 12, 0)),
            Some(utc(2026, 5, 5, 12, 0))
        );
        assert_eq!(
            expected_at("Reset on 5 May.", utc(2026, 5, 2, 12, 0)),
            Some(utc(2026, 5, 6, 7, 0))
        );
        assert_eq!(
            expected_at("in 336 hours", published),
            Some(published + 14.0 * 86_400.0)
        );
    }

    #[test]
    fn daylight_time_changes_at_two_in_the_morning() {
        // 8 March 2026: 01:00 is still PST (09:00 UTC), 03:00 already PDT (10:00 UTC).
        let published = utc(2026, 3, 7, 12, 0);
        assert_eq!(expected_at("tomorrow 1am PT", published), Some(utc(2026, 3, 8, 9, 0)));
        assert_eq!(expected_at("tomorrow 3am PT", published), Some(utc(2026, 3, 8, 10, 0)));
        // 1 November 2026: 00:30 is still PDT (07:30 UTC), 03:00 PST (11:00 UTC).
        let published = utc(2026, 10, 31, 12, 0);
        assert_eq!(
            expected_at("tomorrow 00:30 PT", published),
            Some(utc(2026, 11, 1, 7, 30))
        );
        assert_eq!(expected_at("tomorrow 3am PT", published), Some(utc(2026, 11, 1, 11, 0)));
        // A clock without a day: 1 November 09:15 UTC is 01:15 PST, so 1:30 comes again in 15 minutes; 2:30 does not
        // exist on 8 March, so it is the next day's.
        assert_eq!(
            expected_at("1:30 PT", utc(2026, 11, 1, 9, 15)),
            Some(utc(2026, 11, 1, 9, 30))
        );
        assert_eq!(
            expected_at("2:30 PT", utc(2026, 3, 8, 8, 15)),
            Some(utc(2026, 3, 9, 9, 30))
        );
        // Published 8 March 2026 09:30 UTC, 01:30 PST: "today" is 8 March, and 5pm there is PDT.
        assert_eq!(
            expected_at("today 5pm PT", utc(2026, 3, 8, 9, 30)),
            Some(utc(2026, 3, 9, 0, 0))
        );
    }

    #[test]
    fn boosts_give_their_factor_and_end() {
        // Published 2026-12-21 19:59 UTC.
        let published = 1_797_883_176.0;
        let text =
            "One last thing: for the holidays, we\u{2019}re increasing usage limits up to 2x on eligible paid plans \
                    until Jan 3, 4pm PT. Details and terms below.";
        // Jan 3 2027, 16:00 PST = 24:00 UTC.
        assert_eq!(boost(text, published), Some((2.0, Some(utc(2027, 1, 4, 0, 0)))));
        assert_eq!(
            boost("Usage limits are doubled through Sunday", published),
            Some((2.0, Some(utc(2026, 12, 28, 8, 0))))
        );
        assert_eq!(
            boost("1.5× rate limits for Pro, for a while", published),
            Some((1.5, None))
        );
        // Not about limits, not a boost, or an end long past or far away.
        assert_eq!(boost("Image generation is now 10x faster", published), None);
        assert_eq!(boost("Usage limits changed for Plus users", published), None);
        assert_eq!(boost("Usage 1x for everyone", published), None);
        assert_eq!(boost("2x usage limits until Dec 1", published), Some((2.0, None)));
        assert_eq!(
            boost("2x usage limits until further notice", published),
            Some((2.0, None))
        );
        // A plan's name, a speed, a cost; an end only in the until-word's sentence.
        let plans = "Higher weekly limits for Max 5x and Max 20x subscribers through Sunday.";
        assert_eq!(boost(plans, published), None);
        assert_eq!(
            boost(
                "For a limited time, image generation is 2x faster, until Jan 3.",
                published
            ),
            None
        );
        assert_eq!(
            boost(
                "Until Jan 10, fast mode counts 2x against your usage limits.",
                published
            ),
            None
        );
        let next = "Usage limits are doubled through the holidays. The next weekly reset is Monday 9am PT.";
        assert_eq!(boost(next, published), Some((2.0, None)));
        assert_eq!(
            sentences("Until Jan. 3 only. Then back."),
            ["Until Jan. 3 only.", " Then back."]
        );
        // "4 p.m. ET" keeps its zone.
        assert_eq!(
            boost("Usage limits 2x until Jan 3, 4 p.m. ET. Enjoy.", published),
            Some((2.0, Some(utc(2027, 1, 3, 21, 0))))
        );
    }

    #[test]
    fn other_text_gives_nothing() {
        let published = utc(2026, 5, 2, 12, 0);
        for text in [
            "Merry GPT-6.3 Astra.",
            "GPT-6.3 may get higher limits",
            "Only 5% may qualify",
            "A 2:1 ratio for video.",
            "See https://resets.pro/tomorrow/4pm for the team's notes.",
            "Turning on video won't use up your allowance any faster.",
            "Back to 100%. What will you do this weekend?",
            "Reset on 3 March 2027 at 4pm",
            "Dec 24 2027 at noon UTC",
            "Feb 30 at noon UTC",
            "Users on tier 5 may get higher limits",
            "May 32 at noon UTC",
            "May 4 1999 at noon UTC",
            "in 337 hours",
            "Limits may reset soon.",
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
