//! Standalone recovery of an existing original stage writer; never registers one.
use reframe_agent::{Session, StageSession, Ui, WindowsIdentityObserver};
use reframe_stage::{authority::IdentityObserver, HostServices};
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::Read,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

const MAX_ROSTER: u64 = 8 * 1024 * 1024;
const RECOVER: &str = "If another console or host holds the original writer, close that session, then explicitly --resume the original history again.";
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_SHARE_READ: u32 = 1;

struct Roster;
const ROSTER: Roster = Roster;

impl HostServices for Roster {
    fn read_threads(&self, profile: &Path) -> Result<Vec<Value>, String> {
        let path = profile.join("threads.json");
        let before = WindowsIdentityObserver.observe(&path).map_err(roster_error)?;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .map_err(roster_error)?;
        let meta = file.metadata().map_err(roster_error)?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || meta.len() > MAX_ROSTER {
            return Err(roster_error("expected a bounded ordinary threads.json file"));
        }
        let mut bytes = Vec::new();
        (&file)
            .take(MAX_ROSTER + 1)
            .read_to_end(&mut bytes)
            .map_err(roster_error)?;
        if bytes.len() as u64 > MAX_ROSTER || WindowsIdentityObserver.observe(&path).map_err(roster_error)? != before {
            return Err(roster_error("threads.json changed or exceeded its limit"));
        }
        parse_roster(&bytes)
    }

    fn stage_verdict(&self, _: &Path, _: &Path) -> Option<String> {
        None
    }
    fn stage_task(&self, _: &Path, _: &str, _: &str, _: &str) -> Option<String> {
        None
    }
}

fn roster_error(reason: impl std::fmt::Display) -> String {
    format!("The authoritative Reframe thread roster is unavailable: {reason}")
}

fn parse_roster(bytes: &[u8]) -> Result<Vec<Value>, String> {
    let mut data: Value = serde_json::from_slice(bytes).map_err(roster_error)?;
    if let Some(threads) = data.get_mut("threads") {
        data = threads.take();
    }
    // Same persisted array, keyed map or threads envelope as the Reframe host. An unavailable
    // or malformed roster is not an authoritative empty roster.
    let rows = match data {
        Value::Array(rows) => rows,
        Value::Object(rows) => rows.into_values().collect(),
        _ => return Err(roster_error("unexpected thread list shape")),
    };
    if rows.iter().any(|row| row["id"].as_str().is_none_or(str::is_empty)) {
        return Err(roster_error("a thread row has no ID"));
    }
    Ok(rows)
}

#[derive(Default)]
pub(super) struct RecoveryStage {
    lease: Option<StageSession>,
    unavailable: Option<String>,
}

impl RecoveryStage {
    /// `explicit_interactive_resume` comes from initial argv/terminal admission, not a local
    /// history switch, supplied thread ID, import, generated path or redirected prompt.
    pub(super) fn initial(session: &Session, history: &Path, explicit_interactive_resume: bool) -> Self {
        if !explicit_interactive_resume {
            return Self::default();
        }
        let Some((profile, conversation)) = original_location(history) else {
            return Self::default();
        };
        let result = ROSTER.read_threads(profile).and_then(|rows| {
            let (thread, folder) = unique_thread(&rows, &conversation)?;
            if !reframe_stage::authority::has_registration_passive(profile, thread).map_err(|e| e.to_string())? {
                return Ok(None);
            }
            StageSession::reopen_recovery(profile, thread, folder, session, &ROSTER).map(Some)
        });
        match result {
            Ok(lease) => Self {
                lease,
                unavailable: None,
            },
            Err(error) => Self {
                lease: None,
                unavailable: Some(error),
            },
        }
    }

    /// Once the caller has actually committed and installed another history. Failed switches
    /// leave the old writer intact. The destination is never a recovery admission.
    pub(super) fn switched(&mut self) {
        *self = Self::default();
    }

    pub(super) fn command(
        &self,
        session: &mut Session,
        text: &str,
        explicit: Option<&Path>,
        cancel: &AtomicBool,
        ui: &mut dyn Ui,
    ) -> Option<Result<String, String>> {
        let (cmd, tail) = text.trim().split_once(char::is_whitespace).unwrap_or((text.trim(), ""));
        if cmd != "/stage" {
            return None;
        }
        let mut run = || {
            let tail = tail.trim();
            if matches!(tail, "" | "status") {
                let mut status = session.stage_status(self.lease.as_ref(), &ROSTER).or_else(|error| {
                    if self.lease.is_none() {
                        return Err(error);
                    }
                    Ok::<_, String>(format!(
                        "{}\nRecovery writer unavailable: {error}\n{RECOVER}",
                        session.stage_status(None, &ROSTER)?
                    ))
                })?;
                if let Some(error) = &self.unavailable {
                    status.push_str(&format!("\nRecovery writer unavailable: {error}\n{RECOVER}"));
                }
                return Ok(status);
            }
            if !ui.interactive() || !ui.interviews_allowed() {
                return Err("Stage updates need an interactive explicit --resume of the registered original; nothing was run or queued".into());
            }
            Session::validate_stage_update(text)?;
            let lease = self
                .lease
                .as_ref()
                .ok_or("No recovery stage writer is held; explicitly --resume the registered original")?;
            // Refuse stale roster/history before even asking to enable executable hooks.
            lease.inspect(session, &ROSTER)?;
            if cancel.load(Ordering::Acquire) {
                return Err("Cancelled before stage setup; nothing was run or queued".into());
            }
            session.configure_stage(explicit, ui)?;
            session
                .stage_command(text, Some(lease), &ROSTER, ui)?
                .ok_or_else(|| "Invalid stage command".into())
        };
        Some(run())
    }
}

fn original_location(history: &Path) -> Option<(&Path, String)> {
    if !history.is_absolute() || history.extension()?.to_str()? != "jsonl" {
        return None;
    }
    let id = Uuid::parse_str(history.file_stem()?.to_str()?).ok()?.to_string();
    if history.file_stem()?.to_str()? != id {
        return None;
    }
    let store = history.parent()?;
    if store.file_name()?.to_str()? != "agent-sessions" {
        return None;
    }
    Some((store.parent()?, id))
}

fn unique_thread<'a>(rows: &'a [Value], conversation: &str) -> Result<(&'a str, &'a str), String> {
    let mut matches = rows
        .iter()
        .filter(|row| row["conversationId"].as_str() == Some(conversation));
    let thread = matches
        .next()
        .ok_or("This history has no original Reframe roster entry")?;
    if matches.next().is_some() {
        return Err("This conversation has ambiguous Reframe roster entries".into());
    }
    let id = thread["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("Original roster thread has no ID")?;
    if rows.iter().filter(|row| row["id"].as_str() == Some(id)).count() != 1 {
        return Err("The original Reframe thread ID is not unique".into());
    }
    let folder = thread["folder"]
        .as_str()
        .filter(|folder| Path::new(folder).is_absolute())
        .ok_or("The original roster thread has no absolute workspace")?;
    Ok((id, folder))
}

#[cfg(test)]
mod tests;
