//! When a thread's transcript is looked at, and what of it is read.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::refusal::{self, Refusal};

use super::claude::Calls;
use super::tasks::Tasks;
use super::{agy, claude, of, Lists, Told};

/// The client writes its lines a moment after its hooks: the transcript is looked at this often …
const SOON: Duration = Duration::from_millis(500);
/// … for this long after the last hook or status line.
const SETTLES: Duration = Duration::from_secs(3);
/// While something runs, its end can come without a hook: the transcript's length is asked for this often.
const WHILE_RUNNING: Duration = Duration::from_secs(2);
/// … and this often while no window shows it: the thread's status still follows.
const UNSEEN: Duration = Duration::from_secs(20);
/// So many bytes before the place read to tell whether the transcript is still the same one.
const MARK: usize = 64;

pub(super) struct Saw {
    pub thread: String,
    /// Its number (`Running::saw`).
    pub heard: u64,
    pub at_ms: i64,
    pub agy: bool,
    /// A new client process, and the transcript's length as it began.
    pub began: Option<u64>,
    pub file: Option<PathBuf>,
    /// The client's list at the end of a turn.
    pub listed: Option<Vec<Value>>,
    pub refused: Option<Refusal>,
}

type OnRefused = Box<dyn Fn(&str, Refusal) + Send>;

/// Who gets what was found.
pub(super) struct Tellers {
    pub told: Box<dyn Fn(Value) + Send>,
    pub refused: OnRefused,
}

pub(super) enum Tell {
    /// The client starts, with this temporary folder.
    Starts(String, PathBuf),
    Saw(Saw),
    Gone(String, i64),
}

#[derive(Default)]
struct Thread {
    agy: bool,
    heard: u64,
    /// Where the client makes its temporary files; the host's own place when its start did not say.
    temp: Option<PathBuf>,
    file: Option<PathBuf>,
    /// Read up to here, and the bytes before it.
    offset: u64,
    mark: Vec<u8>,
    calls: Calls,
    tasks: Tasks,
    /// Its provider's last refusal, not handed on yet.
    refused: Option<Refusal>,
    /// Its client told something: an empty list means that nothing runs.
    told: bool,
    next: Option<Instant>,
    looked: Option<Instant>,
    settles: Option<Instant>,
}

pub(super) struct Follower {
    attached: Arc<AtomicBool>,
    lists: Lists,
    tellers: Tellers,
    started_ms: i64,
    threads: HashMap<String, Thread>,
}

impl Follower {
    pub fn new(attached: Arc<AtomicBool>, lists: Lists, tellers: Tellers, started_ms: i64) -> Self {
        Self {
            attached,
            lists,
            tellers,
            started_ms,
            threads: HashMap::new(),
        }
    }

    pub fn follow(mut self, tells: &Receiver<Tell>) {
        loop {
            let tell = match self.threads.values().filter_map(|thread| thread.next).min() {
                None => match tells.recv() {
                    Ok(tell) => Some(tell),
                    Err(_) => return,
                },
                Some(next) => match tells.recv_timeout(next.saturating_duration_since(Instant::now())) {
                    Ok(tell) => Some(tell),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
            };
            match tell {
                Some(Tell::Starts(id, temp)) => self.thread(&id).temp = Some(temp),
                Some(Tell::Saw(saw)) => self.saw(saw),
                Some(Tell::Gone(id, at_ms)) => self.gone(&id, at_ms),
                None => {}
            }
            self.look_at_due();
        }
    }

    fn thread(&mut self, id: &str) -> &mut Thread {
        let started_ms = self.started_ms;
        self.threads.entry(id.to_owned()).or_insert_with(|| {
            let mut thread = Thread::default();
            // Sessions end with their host: what an older line tells of is gone.
            thread.tasks.since_ms = started_ms;
            thread
        })
    }

    fn saw(&mut self, saw: Saw) {
        let thread = self.thread(&saw.thread);
        thread.heard = thread.heard.max(saw.heard);
        thread.refused = saw.refused.or(thread.refused.take());
        thread.agy = saw.agy;
        if saw.file.is_some() && saw.file != thread.file {
            thread.file = saw.file;
            thread.tasks.forget_folder();
            thread.restart();
        }
        if let Some(length) = saw.began {
            thread.tasks.clear(saw.at_ms);
            thread.skip(length);
            thread.told = true;
        }
        let now = Instant::now();
        thread.settles = Some(now + SETTLES);
        thread.next = Some(thread.next.map_or(now + SOON, |next| next.min(now + SOON)));
        if let Some(list) = saw.listed {
            // What was written before the turn ended comes before the list.
            thread.look();
            thread.tasks.listed(&list, saw.at_ms);
            thread.told = true;
        }
        self.publish(&saw.thread);
    }

    fn gone(&mut self, id: &str, at_ms: i64) {
        if let Some(thread) = self.threads.get_mut(id) {
            // Its last lines can tell of a refusal.
            thread.look();
            thread.tasks.clear(at_ms);
            thread.file = None;
            thread.restart();
            thread.next = None;
            self.publish(id);
        }
        if let Some(thread) = self.threads.get_mut(id) {
            thread.told = false;
        }
        if let Ok(mut lists) = self.lists.lock() {
            lists.remove(id);
        }
    }

    fn look_at_due(&mut self) {
        let now = Instant::now();
        let attached = self.attached.load(Ordering::SeqCst);
        let due = |thread: &Thread| thread.next.is_some_and(|next| next <= now);
        let ids: Vec<String> = self
            .threads
            .iter()
            .filter(|(_, t)| due(t))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(thread) = self.threads.get_mut(&id) else {
                continue;
            };
            let settling = thread.settles.is_some_and(|until| now < until);
            if attached || settling || thread.looked.is_none_or(|at| now.duration_since(at) >= UNSEEN) {
                thread.look();
                thread.tasks.expire(crate::tasks::now_ms());
            }
            thread.next = if settling {
                Some(now + SOON)
            } else {
                thread.tasks.any().then_some(now + WHILE_RUNNING)
            };
            self.publish(&id);
        }
    }

    fn publish(&mut self, id: &str) {
        if let Some(refused) = self.threads.get_mut(id).and_then(|thread| thread.refused.take()) {
            (self.tellers.refused)(id, refused);
        }
        let Some(thread) = self.threads.get_mut(id).filter(|thread| thread.told) else {
            return;
        };
        if let Some(file) = thread.file.as_deref().filter(|_| !thread.agy) {
            let temp = thread.temp.clone().unwrap_or_else(std::env::temp_dir);
            thread.tasks.find_folder(file, &temp);
        }
        let work = thread.tasks.to_json();
        let mut lists = self.lists.lock().unwrap_or_else(|e| e.into_inner());
        let before = lists.insert(
            id.to_owned(),
            Told {
                work: work.clone(),
                heard: thread.heard,
            },
        );
        drop(lists);
        if before.is_none_or(|before| before.work != work) {
            (self.tellers.told)(of(id, &work));
        }
    }
}

impl Thread {
    fn restart(&mut self) {
        self.offset = 0;
        self.mark.clear();
        self.calls = Calls::default();
    }

    /// Goes on from where the transcript ended as the client began: what is before belongs to an earlier process. By now
    /// the client may have written more.
    fn skip(&mut self, length: u64) {
        self.restart();
        let Some(mut file) = self.file.as_ref().and_then(|file| File::open(file).ok()) else {
            return;
        };
        let length = file.metadata().map_or(0, |m| m.len()).min(length);
        let from = length.saturating_sub(MARK as u64);
        let found = file.seek(SeekFrom::Start(from)).is_ok();
        if found && file.take(length - from).read_to_end(&mut self.mark).is_ok() {
            self.offset = from + self.mark.len() as u64;
        }
    }

    /// Reads what was added. A transcript that cannot be read now is read the next time.
    fn look(&mut self) {
        self.looked = Some(Instant::now());
        if self.read().is_ok() {
            self.told = true;
        }
    }

    fn read(&mut self) -> io::Result<()> {
        let Some(path) = &self.file else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        if length == self.offset {
            return Ok(());
        }
        // Reframe moves the part before a compaction out of it: then it is read anew, and what ended stays ended.
        if length < self.offset || !self.is_same(&mut file)? {
            self.restart();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::with_capacity(1 << 16, file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            // The rest of a line comes with the next look.
            if line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.offset += read as u64;
            self.mark.clear();
            self.mark.extend_from_slice(&line[line.len().saturating_sub(MARK)..]);
            if self.agy {
                agy::line(&mut self.tasks, &line);
            } else {
                claude::line(&mut self.tasks, &mut self.calls, &line);
                self.refused = refusal::in_transcript(&line).or(self.refused.take());
            }
        }
    }

    fn is_same(&self, file: &mut File) -> io::Result<bool> {
        let mut there = vec![0; self.mark.len()];
        file.seek(SeekFrom::Start(self.offset - self.mark.len() as u64))?;
        file.read_exact(&mut there)?;
        Ok(there == self.mark)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn while_no_window_is_there_what_runs_is_looked_at_less() {
        let folder = std::env::temp_dir().join(format!("reframe-follow-{}", crate::files::random_hex(8)));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("s.jsonl");
        std::fs::write(&file, "").unwrap();
        let tellers = Tellers {
            told: Box::new(|_| {}),
            refused: Box::new(|_, _| {}),
        };
        let mut follower = Follower::new(Arc::default(), Lists::default(), tellers, 0);
        follower.saw(Saw {
            thread: "t".into(),
            heard: 1,
            at_ms: 1,
            agy: false,
            began: None,
            file: Some(file.clone()),
            listed: Some(vec![json!({ "id": "b1", "type": "shell" })]),
            refused: None,
        });
        let notice = "<task-notification><task-id>b1</task-id><status>completed</status></task-notification>";
        let row = json!({ "type": "queue-operation", "operation": "enqueue", "content": notice,
            "timestamp": "2026-12-29T10:00:00Z" });
        std::fs::write(&file, format!("{row}\n")).unwrap();
        let mut look = |looked: Instant| {
            let thread = follower.threads.get_mut("t").unwrap();
            thread.looked = Some(looked);
            (thread.settles, thread.next) = (None, Some(Instant::now()));
            follower.look_at_due();
            let thread = &follower.threads["t"];
            (thread.tasks.any(), thread.next.is_some())
        };
        let now = Instant::now();
        assert_eq!(look(now), (true, true));
        // Its end is read, and with nothing left the looking ends.
        assert_eq!(look(now.checked_sub(UNSEEN).unwrap()), (false, false));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
