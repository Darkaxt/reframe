//! Bounded replay projection for history and the recovery console (T16).
//! Timeline shape adapted from OpenClaude's ReplayTimeline and replayIndexBuilder
//! (https://github.com/Twigpine/openclaude @ 2fb88b8).

mod detail;
mod index;
#[cfg(test)]
mod tests;

use super::{replay_session, HistoryScope, ReplayTranscript, WorkspaceRelation};
pub(super) use index::preview;
use index::Timeline;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io, path::Path, sync::atomic::AtomicBool};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};
use uuid::Uuid;

// Leave room for both the command wrapper and the outer history event.
const PAGE_BUDGET: usize = 60 * 1024;
const RECENT_STEPS: usize = 20;
const PAGE_STEPS: usize = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReplayView {
    #[default]
    Recent,
    All,
}

impl ReplayView {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "recent" => Ok(Self::Recent),
            "all" => Ok(Self::All),
            _ => Err("Replay view must be recent or all".into()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::All => "all",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayQuery {
    pub view: ReplayView,
    pub revision: Option<String>,
    pub cursor: Option<String>,
    pub step: Option<usize>,
}

pub fn replay_page(
    store_dir: &Path,
    current_root: &Path,
    id: Uuid,
    scope: HistoryScope,
    query: &ReplayQuery,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let replay = replay_session(store_dir, current_root, id, scope, cancel)?;
    project(&replay, query)
}

fn project(replay: &ReplayTranscript, query: &ReplayQuery) -> Result<Value, String> {
    let session = session_json(replay);
    let revision = fingerprint(&session, replay)?;
    if (query.step.is_some() || query.cursor.is_some() || query.revision.is_some())
        && query.revision.as_deref() != Some(revision.as_str())
    {
        return Err("Replay changed or revision missing; reopen the timeline".into());
    }
    let timeline = Timeline::new(&replay.messages)?;
    let start = match query.view {
        ReplayView::Recent => timeline.steps.len().saturating_sub(RECENT_STEPS),
        ReplayView::All => 0,
    };
    let mut page = json!({
        "kind": "replay", "session": session, "summary": timeline.summary(duration(replay)),
        "view": query.view.as_str(), "revision": revision, "steps": [], "detail": null,
        "nextCursor": null,
    });
    let cursor = parse_cursor(query, &revision)?;
    if let Some(number) = query.step {
        let step = number
            .checked_sub(1)
            .filter(|n| *n >= start)
            .and_then(|n| timeline.steps.get(n))
            .ok_or("Selected step is not in this replay view")?;
        let (part, offset) = cursor.unwrap_or((0, 0));
        let (detail, next) = detail::project(step, number, part, offset)?;
        page["detail"] = detail;
        if let Some((part, offset)) = next {
            page["nextCursor"] = json!(continuation(query, &revision, part, offset));
        }
    } else {
        let pos = match cursor {
            Some((pos, 0)) if (start..timeline.steps.len()).contains(&pos) => pos,
            Some(_) => return Err("Invalid replay cursor position".into()),
            None => start,
        };
        let mut bytes = json_size(&page)? + 128; // reserve continuation and separators
        for (i, step) in timeline.steps.iter().enumerate().skip(pos) {
            let item = step.row(i + 1);
            let size = json_size(&item)? + 1;
            if i - pos == PAGE_STEPS || bytes + size > PAGE_BUDGET {
                page["nextCursor"] = json!(continuation(query, &revision, i, 0));
                break;
            }
            bytes += size;
            page["steps"].as_array_mut().expect("steps array").push(item);
        }
    }
    if json_size(&page)? > PAGE_BUDGET {
        return Err("Replay page exceeds the byte budget".into());
    }
    Ok(page)
}

fn continuation(query: &ReplayQuery, revision: &str, pos: usize, offset: usize) -> String {
    format!(
        "{revision}:{}:{}:{pos}:{offset}",
        query.view.as_str(),
        query.step.unwrap_or(0)
    )
}

fn parse_cursor(query: &ReplayQuery, revision: &str) -> Result<Option<(usize, usize)>, String> {
    let Some(raw) = &query.cursor else { return Ok(None) };
    let mut parts = raw.split(':');
    if parts.next() != Some(revision) {
        return Err("Replay cursor revision does not match".into());
    }
    let view = parts.next();
    let step = parts.next().and_then(|v| v.parse::<usize>().ok());
    let pos = parts.next().and_then(|v| v.parse().ok());
    let offset = parts.next().and_then(|v| v.parse().ok());
    match (pos, offset) {
        (Some(pos), Some(offset))
            if parts.next().is_none() && view == Some(query.view.as_str()) && step == Some(query.step.unwrap_or(0)) =>
        {
            Ok(Some((pos, offset)))
        }
        _ => Err("Invalid replay cursor for this view or selection".into()),
    }
}

fn session_json(replay: &ReplayTranscript) -> Value {
    let s = &replay.summary;
    json!({
        "id": s.id.to_string(), "provider": index::preview(Some(&s.provider)), "title": index::preview(s.title.as_deref()),
        "recordedCwd": index::preview(s.recorded_cwd.to_str()),
        "relation": match s.relation {
            WorkspaceRelation::CurrentWorkspace => "current",
            WorkspaceRelation::SiblingWorktree => "sibling",
            WorkspaceRelation::OtherProject => "other",
        },
        "createdAt": index::preview(s.created_at.as_deref()), "updatedAt": index::preview(s.updated_at.as_deref()),
        "messageCount": s.message_count,
    })
}

fn duration(replay: &ReplayTranscript) -> Option<u64> {
    let first = OffsetDateTime::parse(replay.summary.created_at.as_deref()?, &Rfc3339).ok()?;
    let last = OffsetDateTime::parse(replay.summary.updated_at.as_deref()?, &Rfc3339).ok()?;
    (last >= first)
        .then(|| (last - first).whole_milliseconds().try_into().ok())
        .flatten()
}

fn fingerprint(session: &Value, replay: &ReplayTranscript) -> Result<String, String> {
    digest(&(
        session,
        &replay.summary.recorded_cwd,
        &replay.summary.title,
        &replay.summary.updated_at,
        &replay.messages,
        &replay.worktree_history,
    ))
    .map(|hash| hash.iter().map(|b| format!("{b:02x}")).collect())
}

fn digest(value: &impl serde::Serialize) -> Result<[u8; 32], String> {
    struct HashWriter(Sha256);
    impl io::Write for HashWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.update(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut hash = HashWriter(Sha256::new());
    serde_json::to_writer(&mut hash, value).map_err(|e| e.to_string())?;
    Ok(hash.0.finalize().into())
}

fn json_size(value: &Value) -> Result<usize, String> {
    serde_json::to_vec(value)
        .map(|buf| buf.len())
        .map_err(|e| e.to_string())
}
