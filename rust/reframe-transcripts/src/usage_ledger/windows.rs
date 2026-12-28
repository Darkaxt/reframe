//! Weekly quota window reconstruction and reset detection from recorded quota readings (U7, U9, U10).

/// Weekly window length in seconds (10080 minutes = 7 days).
pub const WEEKLY_WINDOW_SECS: i64 = 10_080 * 60;
/// A reset time moving forward by more than this counts as a new window (U7).
const RESET_JUMP_SECS: f64 = 3600.0;

/// One recorded quota reading for a weekly window (mirrors `reframe_services::usage::QuotaSample`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuotaReading {
    pub at: f64,
    pub used: f64,
    pub reset: f64,
}

/// One reconstructed weekly quota window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowSegment {
    pub start: i64,
    pub reset: i64,
    pub used: f64,
    pub at: i64,
}

/// All reconstructed windows for one provider, its reset timestamps and its active window at `now_sec`.
#[derive(Debug, Clone, Default)]
pub struct ProviderWindows {
    pub segments: Vec<WindowSegment>,
    pub resets: Vec<i64>,
    pub current: Option<WindowSegment>,
}

/// Reconstructs window segments and reset timestamps from `readings` (which need not be pre-sorted).
/// A window's start is `reset - window_secs`, unless a reset came early (use fell before the previous reset),
/// in which case it starts at the reading where the use fell.
pub fn build_windows(readings: &[QuotaReading], window_secs: i64, now_sec: i64) -> ProviderWindows {
    if readings.is_empty() {
        return ProviderWindows::default();
    }
    let mut sorted = readings.to_vec();
    sorted.sort_by(|a, b| a.at.total_cmp(&b.at));

    let mut segments: Vec<WindowSegment> = Vec::new();
    let mut resets: Vec<i64> = Vec::new();

    let first = sorted[0];
    let first_reset = first.reset.round() as i64;
    let first_start = first_reset - window_secs;
    segments.push(WindowSegment {
        start: first_start,
        reset: first_reset,
        used: first.used.clamp(0.0, 100.0),
        at: first.at.round() as i64,
    });
    resets.push(first_start);

    for pair in sorted.windows(2) {
        let (prev, next) = (pair[0], pair[1]);
        let fell = next.used < prev.used - 1e-6;
        let jumped = next.reset - prev.reset > RESET_JUMP_SECS;
        let next_reset = next.reset.round() as i64;
        let next_at = next.at.round() as i64;
        if fell || jumped {
            let scheduled_start = next_reset - window_secs;
            // Early reset (e.g. reset credit): the scheduled start predates the previous reading, so the new
            // window starts at the reading where the use fell.
            let new_start = if fell && scheduled_start <= prev.at.round() as i64 {
                next_at
            } else {
                scheduled_start
            };
            if let Some(last) = segments.last_mut() {
                if last.reset > new_start {
                    last.reset = new_start;
                }
            }
            resets.push(new_start);
            segments.push(WindowSegment {
                start: new_start,
                reset: next_reset,
                used: next.used.clamp(0.0, 100.0),
                at: next_at,
            });
        } else if let Some(last) = segments.last_mut() {
            last.reset = next_reset;
            last.used = next.used.clamp(0.0, 100.0);
            last.at = next_at;
        }
    }

    resets.sort_unstable();
    resets.dedup();

    // Without a reading whose window still covers `now_sec`, there is no current window (U10).
    let current = segments.last().copied().filter(|seg| seg.reset > now_sec);
    ProviderWindows {
        segments,
        resets,
        current,
    }
}

/// Finds the window segment covering `ts_sec` (`start <= ts_sec < reset`), preferring the latest segment on overlap.
pub fn segment_for(segments: &[WindowSegment], ts_sec: i64) -> Option<usize> {
    segments
        .iter()
        .rposition(|seg| seg.start <= ts_sec && ts_sec < seg.reset)
}
