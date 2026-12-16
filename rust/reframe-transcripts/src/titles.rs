//! Claude Code's own name for a session: the latest custom-title (from --name or /rename) or ai-title line of its
//! transcript. Claude Code appends these again and again, so the end of the file has the current one; only the end is
//! read, and only again when the file grew.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::js;

/// How much of a transcript's end is read for its title.
const TAIL_BYTES: u64 = 512 * 1024;

/// The custom titles in transcript lines, in order.
pub fn custom_titles(text: &str) -> Vec<String> {
    text.split('\n')
        .filter(|line| line.contains("\"custom-title\""))
        .filter_map(|line| {
            let entry: Value = serde_json::from_str(line).ok()?;
            if entry.get("type")?.as_str()? != "custom-title" {
                return None;
            }
            let title = js::trim(entry.get("customTitle")?.as_str()?);
            (!title.is_empty()).then(|| title.to_string())
        })
        .collect()
}

/// The latest title in transcript lines (JSONL). A custom title and an AI title count alike: the later wins.
pub fn latest_title(text: &str) -> Option<String> {
    text.split('\n').rev().find_map(|line| {
        if !line.contains("\"custom-title\"") && !line.contains("\"ai-title\"") {
            return None;
        }
        // a line cut by the tail, or one being written, is not JSON
        let entry: Value = serde_json::from_str(line).ok()?;
        let field = match entry.get("type")?.as_str()? {
            "custom-title" => "customTitle",
            "ai-title" => "aiTitle",
            _ => return None,
        };
        let title = js::trim(entry.get(field)?.as_str()?);
        (!title.is_empty()).then(|| title.to_string())
    })
}

struct Known {
    file: PathBuf,
    size: u64,
    title: Option<String>,
    custom: Option<String>,
    changed_after: u64,
}

/// A session's titles as read now.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Titles {
    pub title: Option<String>,
    /// The current custom title (`--name` or `/rename`), ignoring AI titles.
    pub custom: Option<String>,
    /// The transcript's size when read.
    pub size: u64,
    /// The current custom title was written after this offset (the start of the read that first saw it): a title
    /// written after a moment whose size was `s` has `changed_after >= s`.
    pub changed_after: u64,
}

/// Titles per Claude session id of one Claude Code folder, as TranscriptTitles keeps them.
#[derive(Default)]
pub struct TranscriptTitles {
    known: HashMap<String, Known>,
}

impl TranscriptTitles {
    /// The session's current title; what was read before if the transcript cannot be read now.
    pub fn read(&mut self, home: &Path, session_id: &str) -> Option<String> {
        match self.read_now(home, session_id) {
            Ok(titles) => titles.title,
            Err(_) => self.known.get(session_id).and_then(|k| k.title.clone()),
        }
    }

    /// The session's current custom title (`--name` or `/rename`), ignoring AI titles. None when the transcript cannot
    /// be read now: what was read before may be older than a rename made since, and the caller adopts the answer.
    pub fn read_custom(&mut self, home: &Path, session_id: &str) -> Option<String> {
        self.read_titles(home, session_id).and_then(|t| t.custom)
    }

    /// The session's titles now; None when the transcript cannot be read now (see read_custom).
    pub fn read_titles(&mut self, home: &Path, session_id: &str) -> Option<Titles> {
        self.read_now(home, session_id).ok()
    }

    fn read_now(&mut self, home: &Path, session_id: &str) -> io::Result<Titles> {
        let prior = self.known.get(session_id);
        let file = match prior
            .map(|p| p.file.clone())
            .or_else(|| find_transcript(home, session_id))
        {
            Some(file) => file,
            None => return Ok(Titles::default()),
        };
        let Ok(size) = fs::metadata(&file).map(|m| m.len()) else {
            // Gone from where it was (move_thread moves the conversation to another project folder): looked for again.
            return match self.known.remove(session_id) {
                Some(_) => self.read_now(home, session_id),
                None => Ok(Titles::default()),
            };
        };
        if let Some(prior) = prior.filter(|p| p.size == size) {
            return Ok(Titles {
                title: prior.title.clone(),
                custom: prior.custom.clone(),
                size,
                changed_after: prior.changed_after,
            });
        }
        // Grown: only what was added (a title there is newer); otherwise the end of the file.
        let grown = prior.filter(|p| size > p.size);
        let start = match grown {
            Some(prior) => prior.size.max(size.saturating_sub(TAIL_BYTES)),
            None => size.saturating_sub(TAIL_BYTES),
        };
        let mut text = read_range(&file, start, size)?;
        if start > 0 && grown.is_none() {
            text = js::after_first_line(&text).to_string();
        }
        let title = latest_title(&text).or_else(|| grown.and_then(|p| p.title.clone()));
        let (mut custom, mut changed_after) = grown.map(|p| (p.custom.clone(), p.changed_after)).unwrap_or_default();
        for next in custom_titles(&text) {
            if custom.as_deref() != Some(next.as_str()) {
                custom = Some(next);
                changed_after = start;
            }
        }
        self.known.insert(
            session_id.to_string(),
            Known {
                file,
                size,
                title: title.clone(),
                custom: custom.clone(),
                changed_after,
            },
        );
        Ok(Titles {
            title,
            custom,
            size,
            changed_after,
        })
    }
}

fn find_transcript(home: &Path, session_id: &str) -> Option<PathBuf> {
    let projects = home.join("projects");
    fs::read_dir(&projects)
        .ok()?
        .filter_map(Result::ok)
        .map(|dir| projects.join(dir.file_name()).join(format!("{session_id}.jsonl")))
        .find(|file| fs::metadata(file).is_ok())
}

fn read_range(file: &Path, start: u64, end: u64) -> io::Result<String> {
    let mut handle = File::open(file)?;
    handle.seek(SeekFrom::Start(start))?;
    let mut buffer = Vec::with_capacity((end - start) as usize);
    handle.take(end - start).read_to_end(&mut buffer)?;
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;
    use std::io::Write;

    #[test]
    fn claude_transcript_fixture_reads_the_custom_title() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/formats/claude/transcript.jsonl");
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(latest_title(&text).as_deref(), Some("Sample inventory"));
    }

    #[test]
    fn the_later_of_custom_and_ai_titles_wins() {
        let custom = r#"{"type":"custom-title","customTitle":" Mine "}"#;
        let ai = r#"{"type":"ai-title","aiTitle":"AI's"}"#;
        assert_eq!(latest_title(&format!("{custom}\n{ai}\n")).as_deref(), Some("AI's"));
        assert_eq!(latest_title(&format!("{ai}\n{custom}\n")).as_deref(), Some("Mine"));
        assert_eq!(
            latest_title(&format!("{ai}\n{{\"type\":\"custom-title\",\"customTi")).as_deref(),
            Some("AI's")
        );
        assert_eq!(latest_title(r#"{"type":"user","message":"\"ai-title\""}"#), None);
    }

    #[test]
    fn reads_the_end_and_then_only_what_was_added() {
        let dir = TestDir::new();
        let file = dir.write("projects/p/s.jsonl", "{\"type\":\"ai-title\",\"aiTitle\":\"first\"}\n");
        let mut titles = TranscriptTitles::default();
        assert_eq!(titles.read(dir.path(), "s").as_deref(), Some("first"));
        let mut handle = File::options().append(true).open(&file).unwrap();
        writeln!(handle, "{{\"type\":\"user\"}}").unwrap();
        assert_eq!(titles.read(dir.path(), "s").as_deref(), Some("first"));
        writeln!(handle, "{{\"type\":\"custom-title\",\"customTitle\":\"renamed\"}}").unwrap();
        assert_eq!(titles.read(dir.path(), "s").as_deref(), Some("renamed"));
        writeln!(handle, "{{\"type\":\"ai-title\",\"aiTitle\":\"later\"}}").unwrap();
        assert_eq!(titles.read(dir.path(), "s").as_deref(), Some("later"));
        assert_eq!(titles.read_custom(dir.path(), "s").as_deref(), Some("renamed"));
        // A repeated title is not a change; renamed to B and back after a moment: written after it.
        writeln!(handle, "{{\"type\":\"custom-title\",\"customTitle\":\"renamed\"}}").unwrap();
        let moment = titles.read_titles(dir.path(), "s").unwrap();
        assert!(moment.changed_after < moment.size);
        writeln!(handle, "{{\"type\":\"custom-title\",\"customTitle\":\"B\"}}").unwrap();
        writeln!(handle, "{{\"type\":\"custom-title\",\"customTitle\":\"renamed\"}}").unwrap();
        let read = titles.read_titles(dir.path(), "s").unwrap();
        assert_eq!(read.custom.as_deref(), Some("renamed"));
        assert!(read.changed_after >= moment.size);
        assert_eq!(titles.read(dir.path(), "missing"), None);
        // Moved to another project folder (move_thread), then renamed: found again in the same call.
        drop(handle);
        let moved = dir.path().join("projects/q/s.jsonl");
        fs::create_dir_all(moved.parent().unwrap()).unwrap();
        fs::rename(&file, &moved).unwrap();
        let mut handle = File::options().append(true).open(&moved).unwrap();
        writeln!(handle, "{{\"type\":\"custom-title\",\"customTitle\":\"moved\"}}").unwrap();
        assert_eq!(titles.read_custom(dir.path(), "s").as_deref(), Some("moved"));
        fs::rename(&moved, &file).unwrap();
        drop(handle);
        fs::remove_file(&file).unwrap();
        assert_eq!(titles.read(dir.path(), "s"), None);
    }
}
