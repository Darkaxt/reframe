//! Purely passive local stage inspection.
//!
//! Separate from `handle` and `flush`: never acquires the `Writer` lock,
//! never queues or drains updates, never consumes `last_error` notices,
//! never contacts GitHub, never invokes `git` and never changes selection.

use std::io;
use std::path::Path;

use crate::recall;
use crate::record::{self, Record};

/// Read-only wrapper around a thread's locally cached stage `Record`.
#[derive(Clone, Debug)]
pub struct StageSnapshot(pub Record);

impl StageSnapshot {
    /// Borrow the underlying cached `Record`.
    pub fn record(&self) -> &Record {
        &self.0
    }

    /// Render the cached-only recall note for this snapshot without mutating
    /// any state or invoking `git`.
    pub fn render_cached_recall(&self) -> String {
        recall::render(&self.0, false)
    }
}

/// Passively inspect one thread's local stage record without locking, draining,
/// consuming notices, contacting GitHub or changing selection.
///
/// Returns `Ok(None)` when no local record exists for `thread`.
pub fn inspect(profile: &Path, thread: &str) -> io::Result<Option<StageSnapshot>> {
    let dir = record::dir(profile);
    match record::read(&dir, thread) {
        Ok(entry) => Ok(Some(StageSnapshot(entry))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Passively inspect all local stage records under `profile` without locking,
/// draining, consuming notices, contacting GitHub or changing selection.
pub fn inspect_all(profile: &Path) -> io::Result<Vec<(String, StageSnapshot)>> {
    let dir = record::dir(profile);
    let records = record::all(&dir)?;
    Ok(records
        .into_iter()
        .map(|(thread, entry)| (thread, StageSnapshot(entry)))
        .collect())
}
