//! Writing the tasks' files. Every host and Reframe's shell (its TasksLock.cs) change the folder at the same time: whoever
//! changes or deletes a task, or takes an id for a new one, holds the lock from its reading to its writing.

use std::fs::File;
use std::io::{ErrorKind, Read, Result, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{now_ms, write, Field, Fields, FILE};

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

/// What the id of a task called `name` begins with: at most 60 characters, so that an id stays under the 80 of `valid_id`.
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

fn base36(mut n: u64) -> String {
    let mut digits = Vec::new();
    while n > 0 {
        digits.extend(char::from_digit((n % 36) as u32, 36));
        n /= 36;
    }
    digits.iter().rev().collect()
}

/// The number in a new task's id: `now`, but always higher than the one before it, by whichever program, also when the
/// clock was set back; so it is no time to go by (#1107). The last one is the text of the lock's file (the shell's
/// TasksLock.cs has the same).
fn next(mut held: &File, now: i64) -> Result<i64> {
    let mut text = Vec::new();
    held.rewind()?;
    held.read_to_end(&mut text)?;
    let last = std::str::from_utf8(&text)
        .ok()
        .and_then(|text| text.trim().parse::<i64>().ok())
        .and_then(|last| last.checked_add(1));
    let next = now.max(last.unwrap_or(0));
    let text = next.to_string();
    held.rewind()?;
    held.write_all(text.as_bytes())?;
    held.set_len(text.len() as u64)?;
    Ok(next)
}

/// Makes the folder of a new task called `name` and returns its id: the name, then its `number` (`next`), so that no
/// task gets the id of one that was deleted, and "-2", "-3"... behind it when it is taken (as the shell's
/// ScheduledTasks.cs).
fn new_folder(dir: &Path, name: &str, number: i64) -> Result<String> {
    let stem = format!("{}-{}", slug_of(name), base36(number.unsigned_abs()));
    let mut n = 1;
    loop {
        let id = if n == 1 { stem.clone() } else { format!("{stem}-{n}") };
        match std::fs::create_dir(dir.join(&id)) {
            Ok(()) => return Ok(id),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Saves a new task under an id of its own.
pub(super) fn save_new(dir: &Path, name: &str, fields: Fields) -> Result<String> {
    let held = hold(dir)?;
    add(&held, dir, name, fields, now_ms())
}

/// The same under the lock `held`, for a task made at `now`.
pub(super) fn add(held: &File, dir: &Path, name: &str, mut fields: Fields, now: i64) -> Result<String> {
    std::fs::create_dir_all(dir)?;
    let id = new_folder(dir, name, next(held, now)?)?;
    fields.insert("id".into(), Field::Text(id.clone()));
    fields.insert("created_at".into(), Field::Int(now));
    fields.insert("updated_at".into(), Field::Int(now));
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

/// The id in the answer of schedule_task.
#[cfg(test)]
pub(super) fn id_in(answer: &str) -> &str {
    answer.split("(id ").nth(1).unwrap().split(',').next().unwrap()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::{load, valid_id, Tasks};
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
            assert!(made.join().unwrap().unwrap().starts_with("report-"));
        });
        assert_eq!(load(&tasks.dir.join("report")), Some(named("first")));
        clear(&tasks);
    }

    #[test]
    fn a_new_task_never_gets_the_id_of_a_deleted_one() {
        let tasks = temp("anew");
        let name = "Watch the releases of a project, ".repeat(4);
        let new = json!({ "name": name, "prompt": "Look", "rrule": "FREQ=DAILY" });
        // The same moments give the same ids as in the shell's tests: made anew in the same millisecond, and after the clock
        // was set back (at last by an hour). It was made when the clock says so. A text that is no number counts as none.
        let at = 1_798_653_600_000;
        std::fs::write(lock_file(&tasks.dir), "no time").unwrap();
        for (now, number, id) in [
            (at, at, "report-myafww00"),
            (at, at + 1, "report-myafww01"),
            (at - 5000, at + 2, "report-myafww02"),
            (at + 3_600_000, at + 3_600_000, "report-myai21s0"),
            (at, at + 3_600_001, "report-myai21s1"),
        ] {
            let held = hold(&tasks.dir).unwrap();
            assert_eq!(add(&held, &tasks.dir, "Report!", named("Report!"), now).unwrap(), id);
            drop(held);
            let fields = load(&tasks.dir.join(id)).unwrap();
            assert_eq!(fields["created_at"], Field::Int(now));
            assert_eq!(fields["updated_at"], Field::Int(now));
            assert_eq!(
                std::fs::read_to_string(lock_file(&tasks.dir)).unwrap(),
                number.to_string()
            );
            std::fs::remove_dir_all(tasks.dir.join(id)).unwrap();
        }
        // The tool goes by it too. An old host made a folder of that very id: a number comes behind it.
        let made = tasks.call("schedule_task", &new).unwrap();
        let id = id_in(&made);
        assert!(valid_id(id) && load(&tasks.dir.join(id)).is_some(), "{id}");
        assert_eq!(new_folder(&tasks.dir, "Report!", at).unwrap(), "report-myafww00");
        assert_eq!(new_folder(&tasks.dir, "Report!", at).unwrap(), "report-myafww00-2");
        clear(&tasks);
    }

    #[test]
    fn nothing_changes_while_the_lock_stays_taken() {
        let tasks = temp("taken");
        let new = json!({ "name": "Report", "prompt": "Write it", "rrule": "FREQ=DAILY" });
        let made = tasks.call("schedule_task", &new).unwrap();
        let id = id_in(&made);
        let before = load(&tasks.dir.join(id));
        assert!(before.is_some());
        let held = hold(&tasks.dir).unwrap();
        std::thread::scope(|scope| {
            let calls = [
                ("schedule_task", new.clone()),
                ("update_task", json!({ "id": id, "status": "PAUSED" })),
                ("delete_task", json!({ "id": id })),
            ]
            .map(|(tool, arguments)| {
                let tasks = &tasks;
                scope.spawn(move || tasks.call(tool, &arguments))
            });
            for call in calls {
                assert!(call.join().unwrap().is_err());
            }
        });
        assert_eq!(load(&tasks.dir.join(id)), before);
        assert_eq!(std::fs::read_dir(&tasks.dir).unwrap().count(), 1);
        drop(held);
        tasks.call("delete_task", &json!({ "id": id })).unwrap();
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
