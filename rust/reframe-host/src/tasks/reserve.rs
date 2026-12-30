//! Writing the tasks' files. Every host and Reframe's shell (its TasksLock.cs) change the folder at the same time: whoever
//! changes or deletes a task, or takes an id for a new one, holds the lock from its reading to its writing.

use std::fs::File;
use std::io::{ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{write, Field, Fields, FILE};

const PATIENCE: Duration = Duration::from_secs(5);
const AGAIN: Duration = Duration::from_millis(20);
/// Another handle has it open (ERROR_SHARING_VIOLATION).
const TAKEN: i32 = 32;

/// `tasks.lock` beside the folder `tasks`, where the shell's watcher of that folder does not see it.
fn lock_file(dir: &Path) -> PathBuf {
    let mut name = dir.file_name().unwrap_or_default().to_owned();
    name.push(".lock");
    dir.with_file_name(name)
}

/// Holds the lock of the tasks folder `dir` until it is dropped; the system frees it when the process dies, and the file
/// stays. Only for a few file operations, and never twice in one call chain: the second would wait for the first.
pub(super) fn hold(dir: &Path) -> Result<File> {
    let file = lock_file(dir);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let until = Instant::now() + PATIENCE;
    loop {
        match options.open(&file) {
            Err(e) if e.raw_os_error() == Some(TAKEN) && Instant::now() < until => std::thread::sleep(AGAIN),
            held => return held,
        }
    }
}

fn temp_file(folder: &Path) -> PathBuf {
    folder.join(format!("{FILE}.tmp"))
}

/// Under the lock.
pub(super) fn save(folder: &Path, fields: &Fields) -> Result<()> {
    std::fs::create_dir_all(folder)?;
    let temp = temp_file(folder);
    std::fs::write(&temp, write(fields))?;
    std::fs::rename(&temp, folder.join(FILE))
}

/// The folder name for a task called `name`, before a number is added to it.
fn slug_of(name: &str) -> String {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 60 {
            break;
        }
    }
    match slug.trim_end_matches('-') {
        "" => "task".to_owned(),
        slug => slug.to_owned(),
    }
}

/// Saves a new task under the first id that is free.
pub(super) fn save_new(dir: &Path, name: &str, fields: Fields) -> Result<String> {
    let _held = hold(dir)?;
    add(dir, name, fields)
}

/// The same under the lock.
pub(super) fn add(dir: &Path, name: &str, mut fields: Fields) -> Result<String> {
    std::fs::create_dir_all(dir)?;
    let slug = slug_of(name);
    let mut n = 1;
    let id = loop {
        let id = if n == 1 { slug.clone() } else { format!("{slug}-{n}") };
        match std::fs::create_dir(dir.join(&id)) {
            Ok(()) => break id,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    };
    fields.insert("id".into(), Field::Text(id.clone()));
    save_or_clear(&dir.join(&id), &fields)?;
    Ok(id)
}

/// What a failed save made goes again, and nothing else: the folder only when it is empty then.
fn save_or_clear(folder: &Path, fields: &Fields) -> Result<()> {
    save(folder, fields).inspect_err(|_| {
        let _ = std::fs::remove_file(temp_file(folder));
        let _ = std::fs::remove_dir(folder);
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::{load, Tasks};
    use super::*;

    fn temp(name: &str) -> Tasks {
        let dir = std::env::temp_dir().join(format!("reframe-reserve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Tasks {
            dir: dir.join("tasks"),
            session_id: "s1".into(),
        }
    }

    fn clear(tasks: &Tasks) {
        let _ = std::fs::remove_dir_all(tasks.dir.parent().unwrap());
    }

    fn named(name: &str) -> Fields {
        Fields::from([("name".into(), Field::Text(name.into()))])
    }

    #[test]
    fn a_new_task_waits_for_the_one_being_made() {
        let tasks = temp("waits");
        let held = hold(&tasks.dir).unwrap();
        std::thread::scope(|scope| {
            let made = scope.spawn(|| save_new(&tasks.dir, "Report", named("later")));
            // As the shell does it, between its choice of an id and its save.
            let folder = tasks.dir.join("report");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(temp_file(&folder), write(&named("first"))).unwrap();
            std::fs::rename(temp_file(&folder), folder.join(FILE)).unwrap();
            drop(held);
            assert_eq!(made.join().unwrap().unwrap(), "report-2");
        });
        assert_eq!(load(&tasks.dir.join("report")), Some(named("first")));
        clear(&tasks);
    }

    #[test]
    fn nothing_changes_while_the_lock_stays_taken() {
        let tasks = temp("taken");
        let new = json!({ "name": "Report", "prompt": "Write it", "rrule": "FREQ=DAILY" });
        tasks.call("schedule_task", &new).unwrap();
        let before = load(&tasks.dir.join("report"));
        let held = hold(&tasks.dir).unwrap();
        std::thread::scope(|scope| {
            let calls = [
                ("schedule_task", new.clone()),
                ("update_task", json!({ "id": "report", "status": "PAUSED" })),
                ("delete_task", json!({ "id": "report" })),
            ]
            .map(|(tool, arguments)| {
                let tasks = &tasks;
                scope.spawn(move || tasks.call(tool, &arguments))
            });
            for call in calls {
                assert!(call.join().unwrap().is_err());
            }
        });
        assert_eq!(load(&tasks.dir.join("report")), before);
        assert_eq!(std::fs::read_dir(&tasks.dir).unwrap().count(), 1);
        drop(held);
        tasks.call("delete_task", &json!({ "id": "report" })).unwrap();
        clear(&tasks);
    }

    #[test]
    fn a_failed_save_leaves_what_another_one_wrote() {
        let tasks = temp("failed");
        let folder = tasks.dir.join("report");
        save(&folder, &named("theirs")).unwrap();
        // The file cannot be replaced while it is open for its reader only.
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1);
        }
        let reader = options.open(folder.join(FILE)).unwrap();
        assert!(save_or_clear(&folder, &named("mine")).is_err());
        drop(reader);
        assert_eq!(load(&folder), Some(named("theirs")));
        assert!(!temp_file(&folder).exists());
        clear(&tasks);
    }
}
