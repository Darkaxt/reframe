//! Stage lookups backed by the host's roster, audit ledger and scheduled tasks.

use std::path::Path;

use reframe_stage::HostServices;
use serde_json::Value;

pub(crate) struct StageServices;

impl HostServices for StageServices {
    fn read_threads(&self, profile: &Path) -> Result<Vec<Value>, String> {
        crate::audit::stage_threads(profile)
    }

    fn stage_verdict(&self, profile: &Path, checkout: &Path) -> Option<String> {
        crate::audit::stage_verdict(profile, checkout)
    }

    fn stage_task(&self, profile: &Path, thread: &str, issue: &str, url: &str) -> Option<String> {
        crate::tasks::stage_task(&profile.join("tasks"), thread, issue, url)
    }
}

#[cfg(test)]
mod tests;
