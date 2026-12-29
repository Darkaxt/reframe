//! Host glue for `overview.usage`: wires `winsqlite3` (U3), `<profile>/threads.json`, `<profile>/quota.json` (U7)
//! and `UsageLedger` together without adding unsafe code or blocking the host task.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use reframe_conpty::sqlite::{read_agy_db, SqliteError};
use reframe_services::usage;
use reframe_transcripts::overview::{parse_timestamp, Home};
use reframe_transcripts::usage_ledger::gemini::{GeminiDbError, GeminiDbReader};
use reframe_transcripts::usage_ledger::windows::QuotaReading;
use reframe_transcripts::usage_ledger::{
    ProviderQuotaReadings, ThreadMetaInput, ThreadsSnapshot, UsageLedger, LEDGER_FILE,
};
use serde_json::Value;

#[cfg(test)]
mod tests;

struct ConptyGeminiReader;

impl GeminiDbReader for ConptyGeminiReader {
    fn read_db(
        &self,
        path: &Path,
        on_step: &mut dyn FnMut(i64, &[u8]) -> bool,
        need_gen_meta: &mut dyn FnMut() -> bool,
        on_gen_meta: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), GeminiDbError> {
        read_agy_db(path, on_step, need_gen_meta, on_gen_meta).map_err(|e| match e {
            SqliteError::Busy => GeminiDbError::Busy,
            SqliteError::Unavailable => GeminiDbError::Other("winsqlite3.dll unavailable".into()),
            SqliteError::Other(msg) => GeminiDbError::Other(msg),
        })
    }
}

/// Builds a `UsageLedger` bound to `<profile>/quota-usage.json`, backed by `winsqlite3.dll`,
/// `<profile>/threads.json`, `<profile>/quota.json` and background thread priority (#899).
pub fn new_ledger(profile_dir: PathBuf, quota_file: PathBuf) -> UsageLedger {
    let ledger_file = profile_dir.join(LEDGER_FILE);
    UsageLedger::new(
        ledger_file,
        Arc::new(ConptyGeminiReader),
        Arc::new(move || load_threads(&profile_dir)),
        Arc::new(move || load_quota_readings(&quota_file)),
        || {
            reframe_conpty::background_thread();
        },
    )
    .with_file_identity(reframe_conpty::file_identity)
}

/// Parses `overview.usage { hours }` (1..=840, default 24).
pub fn parse_hours(params: &Value) -> Result<u32, String> {
    match params.get("hours") {
        None | Some(Value::Null) => Ok(24),
        Some(v) => v
            .as_u64()
            .filter(|&n| (1..=840).contains(&n))
            .map(|n| n as u32)
            .ok_or_else(|| "hours must be a number between 1 and 840".into()),
    }
}

/// Resolves agy's home folder: an explicit `"gemini"` home from `overview.configure`, else `ANTIGRAVITY_CLI_HOME`,
/// else `<USERPROFILE>/.gemini/antigravity-cli`.
pub fn resolve_agy_home(homes: &[Home]) -> Option<PathBuf> {
    if let Some(home) = homes.iter().find(|h| h.provider.eq_ignore_ascii_case("gemini")) {
        return Some(home.home.clone());
    }
    if let Some(env_home) = std::env::var_os("ANTIGRAVITY_CLI_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(env_home));
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join(".gemini").join("antigravity-cli"))
}

/// Loads `<profile>/threads.json` into a lookup keyed by `conversationId`, noting if any thread runs in WSL.
pub fn load_threads(profile_dir: &Path) -> ThreadsSnapshot {
    let mut snapshot = ThreadsSnapshot::default();
    let Ok(bytes) = std::fs::read(profile_dir.join("threads.json")) else {
        return snapshot;
    };
    let Ok(root) = serde_json::from_slice::<Value>(&bytes) else {
        return snapshot;
    };
    snapshot.updated_ms = root["updated"].as_str().and_then(parse_timestamp);
    for row in root["threads"].as_array().into_iter().flatten() {
        let folder = row["folder"].as_str().unwrap_or("");
        let is_wsl = is_wsl_folder(folder);
        if is_wsl {
            snapshot.has_wsl = true;
        }
        let Some(cid) = row["conversationId"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let name = row["name"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let provider = row["provider"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        snapshot
            .threads
            .insert(cid.to_owned(), ThreadMetaInput { name, provider, is_wsl });
    }
    snapshot
}

fn is_wsl_folder(folder: &str) -> bool {
    let lower = folder.to_ascii_lowercase();
    lower.starts_with(r"\\wsl.localhost\")
        || lower.starts_with(r"\\wsl$\")
        || lower.starts_with("//wsl.localhost/")
        || lower.starts_with("//wsl$/")
}

/// Reads the weekly quota reading history for all three providers from `<profile>/quota.json` (U7).
pub fn load_quota_readings(quota_file: &Path) -> ProviderQuotaReadings {
    let Ok(store) = usage::read_store(quota_file) else {
        return ProviderQuotaReadings::default();
    };
    let convert = |prov: &str, key: &str| -> Vec<QuotaReading> {
        usage::window_history(&store, prov, key)
            .into_iter()
            .map(|s| QuotaReading {
                at: s.at,
                used: s.used,
                reset: s.reset,
            })
            .collect()
    };
    ProviderQuotaReadings {
        openai: convert("codex", "codex:10080"),
        claude: convert("claude", "claude:10080"),
        gemini: convert("antigravity", "gemini:10080"),
    }
}
