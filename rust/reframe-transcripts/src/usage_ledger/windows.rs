//! Weekly quota window reconstruction and reset detection from recorded quota readings (U7, U9, U10).
//! Shares the single reset and earlier-window rules in `reframe_services::usage`.

pub use reframe_services::usage::QuotaSample as QuotaReading;
use reframe_services::usage::{is_earlier_window, is_reset};

/// Weekly window length in seconds (10080 minutes = 7 days).
pub const WEEKLY_WINDOW_SECS: i64 = 10_080 * 60;

/// One reconstructed weekly quota window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowSegment {
    pub start: i64,
    pub reset: i64,
    pub used: f64,
    pub at: i64,
}

/// All reconstructed windows for one provider, its visible reset timestamps (starts only), all accounting
/// boundaries (starts and ends, #883), and its active window at `now_sec`.
#[derive(Debug, Clone, Default)]
pub struct ProviderWindows {
    pub segments: Vec<WindowSegment>,
    pub resets: Vec<i64>,
    pub boundaries: Vec<i64>,
    pub current: Option<WindowSegment>,
}

/// Reconstructs window segments and reset timestamps from `readings` (which need not be pre-sorted).
/// Uses `reframe_services::usage::{is_reset, is_earlier_window}` as the single rule:
/// - A reading whose reset is more than an hour before the known window's reset is passed over.
/// - Within a window, the highest reading counts (`used` never decreases without a reset).
/// - A window starts at `reset - window_secs`, unless a reset came early (use fell before the scheduled reset),
///   in which case it starts at the reading where the use fell.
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

    for &next in &sorted[1..] {
        let last = segments.last().expect("non-empty");
        if is_earlier_window(last.reset as f64, next.reset) {
            continue;
        }
        let prev_sample = QuotaReading {
            at: last.at as f64,
            used: last.used,
            reset: last.reset as f64,
        };
        let next_reset = next.reset.round() as i64;
        let next_at = next.at.round() as i64;
        let next_used = next.used.clamp(0.0, 100.0);

        if is_reset(&prev_sample, &next) {
            let scheduled_start = next_reset - window_secs;
            // Early reset (e.g. reset credit): reset time did not jump forward or its scheduled start predates the
            // previous reading, so the new window starts at the reading where the use fell.
            let same_reset = next.reset - prev_sample.reset <= 3600.0;
            let new_start = if same_reset || scheduled_start <= last.at {
                next_at
            } else {
                scheduled_start
            };
            if let Some(last_mut) = segments.last_mut() {
                if last_mut.reset > new_start {
                    last_mut.reset = new_start;
                }
            }
            resets.push(new_start);
            segments.push(WindowSegment {
                start: new_start,
                reset: next_reset,
                used: next_used,
                at: next_at,
            });
        } else if let Some(last_mut) = segments.last_mut() {
            // While an open window is unused (0%), a rolling reset moves the window instead of starting a new one.
            if last_mut.used == 0.0 && next_reset > last_mut.reset {
                let moved_start = next_reset - window_secs;
                last_mut.start = moved_start;
                if let Some(r) = resets.last_mut() {
                    *r = moved_start;
                }
            }
            // Within a window, the highest reading counts (U7).
            last_mut.used = last_mut.used.max(next_used);
            last_mut.reset = next_reset;
            last_mut.at = next_at;
        }
    }

    resets.sort_unstable();
    resets.dedup();

    // Accounting boundaries include both window starts AND window ends so usage after a mid-hour expiry
    // (before the next window starts, or with no next window) is split apart and gets `percent: null` (#883).
    let mut boundaries: Vec<i64> = Vec::with_capacity(segments.len() * 2);
    for seg in &segments {
        boundaries.push(seg.start);
        boundaries.push(seg.reset);
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    // Without a reading whose window still covers `now_sec`, there is no current window (U10).
    let current = segments.last().copied().filter(|seg| seg.reset > now_sec);
    ProviderWindows {
        segments,
        resets,
        boundaries,
        current,
    }
}

/// Finds the window segment covering `ts_sec` (`start <= ts_sec < reset`), preferring the latest segment on overlap.
pub fn segment_for(segments: &[WindowSegment], ts_sec: i64) -> Option<usize> {
    segments
        .iter()
        .rposition(|seg| seg.start <= ts_sec && ts_sec < seg.reset)
}
