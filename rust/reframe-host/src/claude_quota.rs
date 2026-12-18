//! The Claude quota from status lines: each `StatusLine` hook's `rate_limits` (only Anthropic sessions post status
//! lines), dated when the host receives it, is written by a thread of its own into the profile's quota.json, which the
//! thread tools and the shell share (reframe_services::usage), so no disk or lock work runs on the host's task.

use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use reframe_services::usage;
use serde_json::{json, Value};

use crate::files::Files;

/// How often an unchanged reading is written again, so that it stays current while sessions run.
const REWRITE: Duration = Duration::from_secs(60);

/// The writer, started at the first status line; it ends with the host (its sender dropped).
#[derive(Default)]
pub struct ClaudeQuota(Option<Sender<(Value, f64)>>);

impl ClaudeQuota {
    /// A status line hook's payload, received now.
    pub fn record(&mut self, payload: &Value, files: &Files) {
        let Some(limits) = payload.get("rate_limits").filter(|l| l.is_object()) else {
            return;
        };
        let writer = self.0.get_or_insert_with(|| writer(files.quota_file(), files.clone()));
        let _ = writer.send((limits.clone(), usage::now()));
    }
}

/// Writes what waits, in the order received (each window keeps its newest reading): unless it is only the reading last
/// written, again within [`REWRITE`]. A write that fails is tried again with the next status line, and logged when its
/// reason changes.
fn writer(file: PathBuf, files: Files) -> Sender<(Value, f64)> {
    let (tx, rx) = mpsc::channel::<(Value, f64)>();
    std::thread::spawn(move || {
        let mut written: Option<(Value, Instant)> = None;
        let mut failed: Option<String> = None;
        while let Ok(first) = rx.recv() {
            let mut waiting = vec![first];
            waiting.extend(rx.try_iter());
            let unchanged = waiting.iter().all(|(limits, _)| {
                written
                    .as_ref()
                    .is_some_and(|(last, at)| last == limits && at.elapsed() < REWRITE)
            });
            if unchanged {
                continue;
            }
            let (_, saved) = usage::update(&file, |store| {
                waiting.iter().fold(false, |changed, (limits, at)| {
                    usage::ingest_claude(store, limits, *at) | changed
                })
            });
            match saved {
                Ok(()) => {
                    written = waiting.pop().map(|(limits, _)| (limits, Instant::now()));
                    failed = None;
                }
                Err(why) => {
                    if failed.as_deref() != Some(why.as_str()) {
                        files.log("quota not saved", json!({ "error": why }));
                    }
                    failed = Some(why);
                }
            }
        }
    });
    tx
}
