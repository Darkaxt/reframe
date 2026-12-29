//! Which thread's command made a commit: the commands that run, and the logs of the checkouts they ran in or named.
//!
//! One thread of the host does it all, in the order the hooks came, so no hook waits for a file or for git. A checkout's log
//! is read when a command ends and when its thread is heard of while it goes on. A commit is a command's when the command
//! ran in its second and has the checkout in its folder or text. An ended command has seen its checkouts' logs, so a later
//! line there is not its own.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use super::log::{self, Made};
use super::measure::{measure, Measured};
use super::places::{checkouts, plain, split, Checkout};
use super::record::{self, Author, Entry, Operation};
use super::{note, Notes};
use crate::audit::{self, field};
use crate::thread_facts::resolve_role;

/// A command its client never told the end of is forgotten after this long.
const LONGEST_MS: i64 = 86_400_000;
/// An inner agent's commands get no word from their thread's stop: the client ends one that runs this long.
const INNER_MS: i64 = 3_600_000;
/// The thread list may still say `ended` this long after a thread was resumed.
const LIST_LAG_MS: i64 = 60_000;

#[derive(Debug)]
pub(super) struct Started {
    /// The client's id of the call; agy gives none.
    pub call: Option<String>,
    pub inner: bool,
    pub command: String,
    pub cwd: String,
    pub background: bool,
    /// agy: how long the call waits before the command goes on in the background.
    pub wait_ms: Option<i64>,
}

#[derive(Debug)]
pub(super) enum What {
    Started(Started),
    /// The call is over; its command goes on when it has a background task.
    Ended {
        call: String,
        task: Option<String>,
    },
    /// agy asks its model: every call that waited for its command is over.
    ModelCall,
    /// The background tasks that go on, as the client tells them; agy's: whether there are none.
    Stopped {
        tasks: Option<String>,
        idle: bool,
    },
    /// A new client process: nothing of the one before runs.
    Began,
    #[cfg(test)]
    Sync(std::sync::mpsc::Sender<()>),
}

#[derive(Debug)]
pub(super) struct Event {
    pub thread: String,
    pub at_ms: i64,
    pub what: What,
}

struct Run {
    thread: String,
    start_ms: i64,
    end_ms: Option<i64>,
    started: Started,
    /// Its background task's id.
    task: Option<String>,
    /// Its text has a squash merge whose commit was not seen yet.
    squash: bool,
    checkouts: Vec<String>,
}

impl Run {
    /// Git's times are whole seconds.
    fn covers(&self, second: i64) -> bool {
        self.start_ms / 1_000 <= second && self.end_ms.is_none_or(|end| second <= end / 1_000)
    }
}

pub(super) struct Tracker {
    profile: PathBuf,
    notes: Arc<Notes>,
    runs: Vec<Run>,
    /// The checkouts of the runs, with the branch each was last seen on: kept when one is removed.
    places: HashMap<String, (Checkout, Option<String>)>,
    seen: HashSet<String>,
    /// Checkouts with a squash merge that is not committed yet.
    squashed: HashSet<String>,
}

impl Tracker {
    pub(super) fn new(profile: PathBuf, notes: Arc<Notes>) -> Self {
        Self {
            profile,
            notes,
            runs: Vec::new(),
            places: HashMap::new(),
            seen: HashSet::new(),
            squashed: HashSet::new(),
        }
    }

    pub(super) fn follow(mut self, events: &Receiver<Event>) {
        for event in events {
            self.take(event);
        }
    }

    fn take(&mut self, event: Event) {
        let Event { thread, at_ms, what } = event;
        let mine = |run: &Run| run.thread == thread;
        match what {
            What::Started(started) => {
                self.runs.retain(|run| run.start_ms > at_ms - LONGEST_MS);
                let mut run = Run {
                    squash: squashes(&started.command),
                    thread,
                    start_ms: at_ms,
                    end_ms: None,
                    started,
                    task: None,
                    checkouts: Vec::new(),
                };
                Self::locate(&mut self.places, &mut run);
                self.runs.push(run);
                self.places
                    .retain(|key, _| self.runs.iter().any(|run| run.checkouts.contains(key)));
            }
            What::Ended { call, task } => {
                let this = |run: &Run| mine(run) && run.started.call.as_deref() == Some(&call);
                if let Some(run) = self.runs.iter_mut().find(|run| this(run)) {
                    run.started.background |= task.is_some();
                    run.task = task;
                }
                self.look(at_ms, this, |run| !run.started.background);
            }
            What::ModelCall => self.look(at_ms, mine, |run| {
                let waited = run.started.wait_ms.is_some_and(|wait| at_ms - run.start_ms < wait);
                waited && !run.started.inner && !run.started.background
            }),
            What::Stopped { tasks, idle } => self.look(at_ms, mine, |run| {
                if idle {
                    return true;
                }
                if run.started.wait_ms.is_some() {
                    return false;
                }
                if run.started.inner {
                    return at_ms - run.start_ms > INNER_MS;
                }
                !run.started.background
                    || tasks.as_ref().is_some_and(|tasks| match &run.task {
                        Some(id) => !tasks.contains(id.as_str()),
                        None => tasks == "[]",
                    })
            }),
            What::Began => self.look(at_ms, mine, |_| true),
            #[cfg(test)]
            What::Sync(done) => {
                let _ = done.send(());
            }
        }
    }

    /// Finds the checkouts of a run, also those made since it started.
    fn locate(places: &mut HashMap<String, (Checkout, Option<String>)>, run: &mut Run) {
        for checkout in checkouts(&run.started.command, &run.started.cwd) {
            let key = checkout.key();
            let branch = checkout.branch();
            places.insert(key.clone(), (checkout, branch));
            if !run.checkouts.contains(&key) {
                run.checkouts.push(key);
            }
        }
    }

    /// Writes down the new commits in the checkouts of the runs `which`, then forgets those of them that are over.
    fn look(&mut self, now_ms: i64, which: impl Fn(&Run) -> bool, over: impl Fn(&Run) -> bool) {
        let mut keys = Vec::new();
        for run in &mut self.runs {
            Self::locate(&mut self.places, run);
            if which(run) {
                if over(run) {
                    run.end_ms = Some(now_ms);
                }
                keys.extend(run.checkouts.iter().cloned());
            }
        }
        keys.sort();
        keys.dedup();
        let mut gone = HashSet::new();
        for key in keys {
            self.read(&key, now_ms, &mut gone);
        }
        self.runs
            .retain(|run| run.end_ms.is_none() && !(gone.contains(&run.thread) && run.start_ms < now_ms - LIST_LAG_MS));
    }

    fn read(&mut self, key: &str, now_ms: i64, gone: &mut HashSet<String>) {
        let Some((checkout, branch)) = self.places.get(key).cloned() else {
            return;
        };
        let here = self.runs.iter().filter(|run| run.checkouts.iter().any(|c| c == key));
        let Some(since) = here.map(|run| run.start_ms / 1_000).min() else {
            return;
        };
        let made = log::made_since(&checkout, branch.as_deref(), since);
        let new: Vec<Made> = made.into_iter().filter(|m| !self.seen.contains(&m.commit)).collect();
        let mut known = None;
        for mut made in new {
            let mut runs: Vec<&mut Run> = self
                .runs
                .iter_mut()
                .filter(|run| run.checkouts.iter().any(|c| c == key) && run.covers(made.time))
                .collect();
            if runs.is_empty() {
                continue;
            }
            if made.operation == Operation::Commit {
                let said = runs.iter_mut().find(|run| run.squash).map(|run| run.squash = false);
                if self.squashed.remove(key) || said.is_some() {
                    made.operation = Operation::Squash;
                }
            }
            let mut by: Vec<(String, bool)> = Vec::new();
            for run in &runs {
                match by.iter_mut().find(|(thread, _)| *thread == run.thread) {
                    Some((_, inner)) => *inner &= run.started.inner,
                    None => by.push((run.thread.clone(), run.started.inner)),
                }
            }
            self.seen.insert(made.commit.clone());
            let known = known.get_or_insert_with(|| record::read(&self.profile).unwrap_or_default());
            self.write(&checkout, made, &by, known, now_ms, gone);
        }
        if checkout.git.join("SQUASH_MSG").exists() {
            self.squashed.insert(key.to_owned());
        }
    }

    fn write(
        &self,
        checkout: &Checkout,
        made: Made,
        by: &[(String, bool)],
        known: &mut Vec<Entry>,
        now_ms: i64,
        gone: &mut HashSet<String>,
    ) {
        let threads = audit::read_threads(&self.profile).unwrap_or_default();
        gone.extend(
            threads
                .iter()
                .filter(|t| field(t, "status") == "ended")
                .map(|t| field(t, "id").to_owned()),
        );
        let measured = measure(&checkout.common, &made.commit, made.operation, &made.before);
        let lines = measured.as_ref().ok().map(|m| m.lines);
        let Measured {
            parents, patch, code, ..
        } = measured.unwrap_or_default();
        let mut entry = Entry {
            time: made.time,
            repository: checkout.repository(),
            checkout: plain(&checkout.root),
            branch: made.branch,
            commit: made.commit,
            parents,
            operation: made.operation,
            replaces: (made.operation == Operation::Amend).then_some(made.before),
            source: None,
            patch,
            threads: by
                .iter()
                .map(|(thread, inner)| self.author(&threads, thread, *inner))
                .collect(),
            lines,
        };
        if entry.operation.is_copy() {
            // Whoever ran the command copied it: the work stays its source's.
            let source = entry.patch.as_ref().and_then(|patch| {
                let same = |e: &&Entry| e.patch.as_ref() == Some(patch) && e.commit != entry.commit;
                known.iter().rev().find(same)
            });
            entry.threads = source.map(|e| e.threads.clone()).unwrap_or_default();
            entry.source = source.map(|e| e.commit.clone());
        }
        // Another host of the profile may have it for the same thread.
        let there = known.iter().find(|e| e.commit == entry.commit).is_some_and(|e| {
            let has = |a: &Author| e.threads.iter().any(|b| a.thread == b.thread);
            entry.threads.iter().all(has)
        });
        if there || record::append(&self.profile, &entry, now_ms / 1_000).is_err() {
            return;
        }
        if let Some((thread, text)) = note::due(known, &entry, &code) {
            self.notes.add(thread, text);
        }
        known.push(entry);
    }

    fn author(&self, threads: &[serde_json::Value], id: &str, inner: bool) -> Author {
        let who = resolve_role(&self.profile, threads, id);
        let me = threads.iter().find(|t| field(t, "id") == id);
        let get = |key: &str| me.map(|t| field(t, key)).unwrap_or_default().to_owned();
        Author {
            thread: id.to_owned(),
            name: get("name"),
            role: who.role.label().to_owned(),
            opener: get("openedBy"),
            manager: me
                .map(|t| audit::root_manager(threads, t))
                .filter(|t| audit::is_manager(t))
                .map(|t| field(t, "id").to_owned())
                .unwrap_or_default(),
            provider: who.provider,
            conversation: who.conversation_id.unwrap_or_default(),
            inner,
        }
    }
}

/// Whether the command has a `git merge --squash`: git's log calls its commit an ordinary one.
fn squashes(command: &str) -> bool {
    if !command.contains("--squash") {
        return false;
    }
    let mut words = Vec::new();
    split(command, &mut words, true);
    let (mut git, mut merge) = (false, false);
    words.iter().any(|word| {
        match word.rsplit(['/', '\\']).next().unwrap_or_default() {
            "git" | "git.exe" => (git, merge) = (true, false),
            "gh" | "gh.exe" => (git, merge) = (false, false),
            "merge" => merge = git,
            "--squash" => return merge,
            _ => {}
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_squash_merge_is_seen_in_the_command() {
        for (command, expected) in [
            ("git merge --squash topic && git commit -m x", true),
            ("cd a && git -C b merge topic --squash", true),
            ("gh pr merge 5 --squash", false),
            ("git status; gh pr merge 5 --squash", false),
            ("git merge topic", false),
        ] {
            assert_eq!(squashes(command), expected, "{command}");
        }
    }
}
