//! The folder ledger's record: which thread made a folder directly under a Temp root or under one the user added
//! (Settings, "Folders to keep a ledger of"), for which project, and when. The guard hands on the paths it has read
//! from a tool call anyway, so recording costs a thread nothing. The Disk tab reads it (Reframe.Shell.Core's
//! FolderLedger); the guard refuses no delete because of it.
//!
//! Only a folder that does not exist yet is recorded, for the thread whose call names it: a folder that was there
//! before has no known maker, and none is guessed. Naming is not making (`ls new`), so the last thread to name it
//! before it exists is the one recorded.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::{json, Value};

use super::{has_glob, plausible_name, Roots, NEVER_CLAIMED};
use crate::files::{iso, now_ms};

/// Written by the shell from its setting: `{"roots": ["D:\\Projects"]}`.
const ROOTS: &str = "ledger-roots.json";
const STORE: &str = "folder-ledger.json";
/// A record whose folder never came to be is dropped after this long.
const UNMADE_MS: u64 = 7 * 86_400_000;

/// How long a thread's record of a folder that is not there stands before it is written again.
const SAME_CALLER_MS: u64 = 3_600_000;

pub(super) struct Ledger {
    /// The host's folder; the profile, with threads.json, is above it.
    dir: PathBuf,
    /// The added roots, as read when their file had this write time.
    added: Mutex<(Option<SystemTime>, Vec<String>)>,
    writing: Mutex<()>,
}

impl Ledger {
    pub(super) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            added: Mutex::new((None, Vec::new())),
            writing: Mutex::new(()),
        }
    }

    /// The roots the user added, normalised; read again when their file changed.
    fn added(&self) -> Vec<String> {
        let file = self.dir.join(ROOTS);
        let at = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        let Ok(mut held) = self.added.lock() else {
            return Vec::new();
        };
        if held.0 != at {
            let list: Vec<String> = read(&file)
                .and_then(|v| serde_json::from_value(v.get("roots")?.clone()).ok())
                .unwrap_or_default();
            *held = (at, Roots::new(&[], &list).temp);
        }
        held.1.clone()
    }

    /// Records `session` as the maker of the Temp folders it just claimed, and of each folder under an added root that
    /// `made` (paths written to or created) or `named` (paths a command mentions) lead into and that does not exist.
    pub(super) fn record(&self, session: &str, claimed: &[String], made: &[String], named: &[String]) {
        let mut keys = claimed.to_vec();
        let roots = self.added();
        if !roots.is_empty() {
            let child = |path: &String| {
                let root = roots
                    .iter()
                    .find(|r| path.strip_prefix(r.as_str()).is_some_and(|rest| rest.starts_with('/')))?;
                let name = path[root.len() + 1..].split('/').next().filter(|n| !n.is_empty())?;
                Some(format!("{root}/{name}"))
            };
            let name = |key: &str| key.rsplit('/').next().unwrap_or("").to_string();
            keys.extend(made.iter().filter_map(child));
            // As for a Temp folder: a sentence in a command is not a folder.
            keys.extend(
                named
                    .iter()
                    .filter_map(child)
                    .filter(|k| !name(k).contains(char::is_whitespace)),
            );
            keys.retain(|k| {
                let n = name(k);
                !n.starts_with(NEVER_CLAIMED) && !has_glob(&n) && plausible_name(&n)
            });
        }
        keys.sort();
        keys.dedup();
        keys.retain(|k| claimed.contains(k) || !Path::new(k).exists());
        if !keys.is_empty() {
            self.write(session, &keys);
        }
    }

    fn write(&self, session: &str, keys: &[String]) {
        let Ok(_one) = self.writing.lock() else { return };
        let store = self.dir.join(STORE);
        // Read each time: another host of this profile may have written since.
        let mut folders: BTreeMap<String, Value> = read(&store)
            .and_then(|v| serde_json::from_value(v.get("folders")?.clone()).ok())
            .unwrap_or_default();
        let now = now_ms();
        // The folder is not there yet: the last call before it is made counts, so a later one by the same thread is
        // recorded too, though not each one of a busy hour.
        let lately = iso(now.saturating_sub(SAME_CALLER_MS));
        // Its folder now: a thread moved to another project since makes it for that one.
        let project = self.project(session);
        let fresh: Vec<&String> = keys
            .iter()
            .filter(|k| {
                !folders.get(*k).is_some_and(|f| {
                    f["thread"].as_str() == Some(session)
                        && f["project"].as_str() == project.as_deref()
                        && f["at"].as_str().is_some_and(|at| at > lately.as_str())
                })
            })
            .collect();
        if fresh.is_empty() {
            return;
        }
        for key in fresh {
            folders.insert(
                key.clone(),
                json!({ "thread": session, "project": project, "at": iso(now) }),
            );
        }
        let old = iso(now.saturating_sub(UNMADE_MS));
        folders.retain(|key, f| {
            f["at"].as_str().is_some_and(|at| at > old.as_str())
                || Path::new(key).exists()
                // Its drive is not there now: nothing is known about it.
                || !Path::new(key).parent().is_some_and(Path::exists)
        });
        let temp = store.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&temp, json!({ "folders": folders }).to_string()).is_ok() {
            let _ = std::fs::rename(&temp, &store);
        }
    }

    /// The folder the thread works in, from Reframe's list of threads.
    fn project(&self, session: &str) -> Option<String> {
        let list = read(&self.dir.parent()?.join("threads.json"))?;
        let thread = list["threads"].as_array()?.iter().find(|t| t["id"] == session)?;
        thread["folder"].as_str().map(str::to_string)
    }
}

fn read(file: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{bash, fixture};
    use super::*;

    fn folders(dir: &Path) -> Value {
        read(&dir.join(STORE)).map_or(Value::Null, |v| v["folders"].clone())
    }

    #[test]
    fn records_who_makes_a_folder_under_an_added_root_and_refuses_no_delete_there() {
        let f = fixture("ledger");
        // The fixture's store sits in the host's folder; the profile is above it.
        let host = f.dir.join("host");
        let projects = f.dir.join("Projects");
        std::fs::create_dir_all(&host).unwrap();
        std::fs::create_dir_all(projects.join("old")).unwrap();
        std::fs::write(
            f.dir.join("threads.json"),
            json!({ "threads": [{ "id": "s1", "folder": "C:\\work" }] }).to_string(),
        )
        .unwrap();
        let guard = super::super::Guard::new(
            Roots::new(&[], std::slice::from_ref(&f.dtemp)),
            Default::default(),
            Some(host.join(super::super::STORE)),
            None,
        );
        let root = projects.to_string_lossy().replace('\\', "/");
        let key = |name: &str| format!("{root}/{name}").to_lowercase();
        // Nothing is recorded there before the user adds the root.
        guard.decide("s1", &bash(&format!("mkdir {root}/early"), "C:/work"));
        assert_eq!(folders(&host), Value::Null);

        std::fs::write(host.join(ROOTS), json!({ "roots": [projects] }).to_string()).unwrap();
        for command in [
            format!("ls {root}/new"),
            format!("cd {root}/old && touch notes.md"),
            format!("rm -rf {root}/old/* {root}/x*"),
            format!("mkdir {}/scratch", f.dtemp),
        ] {
            assert_eq!(guard.decide("s2", &bash(&command, "C:/work")), None, "{command}");
        }
        // Named by s2, made by s1: the last to name it before it exists.
        assert_eq!(
            guard.decide("s1", &bash(&format!("git clone u {root}/new"), "C:/work")),
            None
        );
        std::fs::create_dir_all(projects.join("new")).unwrap();
        // It exists now: another thread that works in it does not become its maker, and may delete in it.
        let other = format!("cd {root}/new && echo x > {root}/new/a && rm -rf {root}/new");
        assert_eq!(guard.decide("s3", &bash(&other, "C:/work")), None);
        let made = folders(&host);
        assert_eq!(made[key("new")]["thread"], "s1");
        assert_eq!(made[key("new")]["project"], "C:\\work");
        assert_eq!(made[format!("{}/scratch", f.dtemp.to_lowercase())]["thread"], "s2");
        assert!(
            made.get(key("old")).is_none(),
            "a folder that was there has no known maker"
        );
        assert!(made.get(key("x*")).is_none());
        assert_eq!(guard.owner(&key("new")), None, "an added root's folder is not scratch");

        // A root taken away again is no longer recorded.
        std::fs::remove_file(host.join(ROOTS)).unwrap();
        guard.decide("s1", &bash(&format!("mkdir {root}/late"), "C:/work"));
        assert!(folders(&host).get(key("late")).is_none());
    }

    #[test]
    fn a_later_call_by_the_same_thread_is_the_one_that_counts() {
        let f = fixture("ledger-again");
        let host = f.dir.join("host");
        std::fs::create_dir_all(&host).unwrap();
        let works_in = |folder: &str| {
            let list = json!({ "threads": [{ "id": "s1", "folder": folder }] });
            std::fs::write(f.dir.join("threads.json"), list.to_string()).unwrap();
        };
        works_in("C:\\work");
        let ledger = Ledger::new(&host);
        let path = format!("{}/again", f.dtemp);
        let at = |ms: u64| {
            let list = json!({ &path: { "thread": "s1", "project": "C:\\work", "at": iso(ms) } });
            std::fs::write(host.join(STORE), json!({ "folders": list }).to_string()).unwrap();
            ledger.record("s1", std::slice::from_ref(&path), &[], &[]);
            folders(&host)[&path]["at"].as_str().unwrap().to_string()
        };
        let (now, day) = (now_ms(), 24 * SAME_CALLER_MS);
        assert!(at(now - 2 * day) > iso(now - day));
        let just = now - SAME_CALLER_MS / 2;
        assert_eq!(at(just), iso(just));
        // Moved to another project before the folder was made.
        works_in("C:\\next");
        assert!(at(just) > iso(just));
        assert_eq!(folders(&host)[&path]["project"], "C:\\next");
    }

    #[test]
    fn drops_records_of_folders_that_never_came_to_be() {
        let f = fixture("ledger-prune");
        let ledger = Ledger::new(&f.dir);
        let there = format!("{}/there", f.dtemp);
        std::fs::create_dir_all(&there).unwrap();
        let old = |path: &str| {
            (
                path.to_string(),
                json!({ "thread": "s", "at": "2020-01-01T00:00:00.000Z" }),
            )
        };
        let gone = format!("{}/gone", f.dtemp);
        let away = "q:/away/folder";
        let list: serde_json::Map<String, Value> = [old(&there), old(&gone), old(away)].into_iter().collect();
        std::fs::write(f.dir.join(STORE), json!({ "folders": list }).to_string()).unwrap();
        ledger.record("s1", &[format!("{}/next", f.dtemp)], &[], &[]);
        let left = folders(&f.dir);
        assert!(left.get(&there).is_some() && left.get(away).is_some());
        assert!(left.get(&gone).is_none());
        assert_eq!(left[format!("{}/next", f.dtemp)]["thread"], "s1");
    }
}
