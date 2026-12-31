//! Explicit host service inputs injected into the stage engine.
//!
//! The stage crate holds no global mutable services, no hardwired host
//! dependency and no live authority. Callers supply an authoritative
//! implementation (such as `reframe-host`) for each operation.

use std::path::Path;

use serde_json::Value;

/// Host-supplied lookups required by the stage engine.
pub trait HostServices {
    /// Read the trusted local thread roster for `profile`.
    ///
    /// Called under the stage `Writer` lock. `Err(_)` means the roster is
    /// unavailable (which must never be treated as an empty roster or as
    /// authoritative thread deletion); `Ok(vec![])` means an authoritative
    /// empty roster.
    fn read_threads(&self, profile: &Path) -> Result<Vec<Value>, String>;

    /// Latest source-audit verdict for `checkout` in `profile`, formatted as
    /// `"<verdict> at <head>"` when available. Unavailable or unknown returns
    /// `None`.
    fn stage_verdict(&self, profile: &Path, checkout: &Path) -> Option<String>;

    /// Active scheduled task identifier for `thread` referencing `issue` or
    /// `url`, if one exists. Unavailable or unknown returns `None`.
    fn stage_task(&self, profile: &Path, thread: &str, issue: &str, url: &str) -> Option<String>;
}
