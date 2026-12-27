//! One reminder when a thread stops with commits its stage does not know.

use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::record::{self, Record, Reminded};
use super::{facts, Recall};

/// How long after a commit command was started its commit may be made: the longest a client lets a command run.
const COMMAND_SECONDS: i64 = 600;
/// Claude Code moves a command that runs this long to the background.
const BACKGROUND_SECONDS: i64 = 100;
/// What git may take while the thread waits to stop. A busy build machine needs longer to start it.
const GIT_TIME: Duration = Duration::from_millis(if cfg!(test) { 10_000 } else { 500 });
/// Commands are kept this long, as another thread's stop may ask who made a commit.
const KEPT_SECONDS: i64 = 86_400;

/// A command that commits. Its commit is made before the thread runs its next command or stops.
#[derive(Clone, Debug)]
pub(super) struct Run {
    start: i64,
    end: Option<i64>,
    /// Goes on beside the thread's next commands.
    background: bool,
    /// Looked at by a stop of its thread: it never causes a reminder again.
    spent: bool,
    /// The folder it ran in and its text, as [`plain`] writes them; None when the folder is not known.
    place: Option<(String, String)>,
}

impl Run {
    fn covers(&self, made: i64) -> bool {
        let last = self.start + COMMAND_SECONDS;
        (self.start..=self.end.map_or(last, |end| end.min(last))).contains(&made)
    }

    /// Whether the commit may be this command's although another thread claims it.
    fn may_have_made(&self, made: i64) -> bool {
        let on = self.background || self.end.is_some_and(|end| end - self.start >= BACKGROUND_SECONDS);
        self.covers(made) || on && (self.start..=self.start + COMMAND_SECONDS).contains(&made)
    }

    /// Whether it may have run in the checkout: its folder or its text names it, or a folder in it.
    fn may_be_in(&self, checkout: &Path) -> bool {
        let Some((cwd, text)) = &self.place else {
            return true;
        };
        let checkout = plain(&checkout.to_string_lossy());
        let checkout = checkout.trim_end_matches('/');
        let named = |folder: &str| {
            cwd.strip_prefix(folder)
                .is_some_and(|below| below.is_empty() || below.starts_with('/'))
                || names(text, folder)
        };
        // Git Bash writes `E:/` as `/e/`.
        let unix = checkout
            .split_once(":/")
            .map(|(drive, rest)| format!("/{drive}/{rest}"));
        named(checkout) || unix.is_some_and(|folder| named(&folder))
    }
}

/// Whether the text has the folder in it, not only one whose name begins the same.
fn names(text: &str, folder: &str) -> bool {
    text.match_indices(folder).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + folder.len()..].chars().next();
        let apart = |c: Option<char>| c.is_none_or(|c| c.is_whitespace() || "/'\"`=;&|(){}<>,".contains(c));
        match before {
            // Within quotes a name goes on after a space.
            Some('\'' | '"') => after.is_none() || after == before || after == Some('/'),
            _ => apart(before) && apart(after),
        }
    })
}

impl Recall {
    /// Notes when the thread runs a command that commits, so another thread's commits in its checkout do not count.
    pub(crate) fn note_command(&self, id: &str, payload: &Value) {
        self.note_command_at(id, payload, now());
    }

    fn note_command_at(&self, id: &str, payload: &Value, now: i64) {
        let commits = matches!(payload["tool_name"].as_str(), Some("Bash" | "PowerShell"))
            && payload["tool_input"]["command"].as_str().is_some_and(commits);
        let Ok(mut commands) = self.commands.lock() else {
            return;
        };
        for run in commands.get_mut(id).into_iter().flatten() {
            run.end.get_or_insert(now);
        }
        if commits {
            commands.retain(|_, runs| {
                runs.retain(|run| run.start > now - KEPT_SECONDS);
                !runs.is_empty()
            });
            commands.entry(id.to_owned()).or_default().push(Run {
                start: now,
                end: None,
                // agy may let any command go on in the background.
                background: payload["reframe_agy"] == true || payload["tool_input"]["run_in_background"] == true,
                spent: false,
                place: payload["cwd"].as_str().filter(|cwd| !cwd.is_empty()).map(|cwd| {
                    let command = payload["tool_input"]["command"].as_str().unwrap_or_default();
                    (plain(cwd), plain(command))
                }),
            });
        }
    }

    /// Whether a stop of the thread has anything to look at.
    pub(crate) fn may_remind(&self, id: &str) -> bool {
        self.commands
            .lock()
            .is_ok_and(|commands| commands.get(id).is_some_and(|runs| runs.iter().any(|run| !run.spent)))
    }

    /// The answer that has a thread go on once and update its stage; None lets it stop. Nothing is given after `until`.
    pub(crate) fn remind(&self, id: &str, payload: &Value, until: Instant) -> Option<Value> {
        let (mut own, mut others) = (Vec::new(), Vec::new());
        {
            let mut commands = self.commands.lock().ok()?;
            for run in commands.get_mut(id)? {
                run.end.get_or_insert_with(now);
            }
            for (thread, runs) in commands.iter() {
                if thread == id {
                    own.extend(runs.iter().filter(|run| !run.spent).cloned());
                } else {
                    others.extend(runs.iter().cloned());
                }
            }
        }
        // agy tells why a turn ended: one that was cancelled, failed or cut off is left alone.
        let cut_off = payload["termination"].as_str().is_some_and(|why| {
            let why = why.to_ascii_lowercase();
            ["cancel", "error", "max_"].iter().any(|part| why.contains(part))
        });
        if payload["stop_hook_active"] == true
            || payload["background"] == true
            || !payload["error"].is_null()
            || cut_off
        {
            return None;
        }
        let dir = record::dir(&self.profile);
        let seen = match record::read(&dir, id) {
            Ok(entry) => entry,
            Err(error) => {
                // A thread without a stage costs nothing at its next stops.
                if error.kind() == ErrorKind::NotFound {
                    self.spend(id);
                }
                return None;
            }
        };
        if !seen.pending.is_empty() {
            return None;
        }
        let checkout = facts::root(&seen.checkout).unwrap_or(&seen.checkout);
        others.retain(|run| run.may_be_in(checkout));
        let mut reminded = Reminded::read(&dir, id).ok()?;
        // One that another thread may have made as well is nobody's.
        let made_one = due(&seen, &reminded)
            && facts::newer_commit_times(&seen, GIT_TIME)
                .into_iter()
                .any(|made| {
                    own.iter()
                        .any(|run| run.covers(made) && run.start * 1_000 + 999 >= seen.updated_ms)
                        && !others.iter().any(|run| run.may_have_made(made))
                });
        if !made_one {
            self.spend(id);
            return None;
        }
        // Another thread may have taken the stage over meanwhile.
        let entry = record::read(&dir, id).ok()?;
        if !due(&entry, &reminded)
            || !entry.pending.is_empty()
            || entry.issue != seen.issue
            || entry.commit != seen.commit
            || Instant::now() >= until
        {
            return None;
        }
        // Written down before it is given: without that it could be given at every stop.
        reminded.commits.insert(entry.issue.clone(), entry.commit.clone());
        reminded.ms = crate::tasks::now_ms();
        reminded.save(&dir, id).ok()?;
        self.spend(id);
        let text = format!(
            "You committed to {} after the last update of your stage {}. Call update_stage once now with what changed \
             (next, remaining, done, met with its evidence), then stop. Do not repeat your last answer. Reframe asks \
             this once.",
            entry.branch, entry.url
        );
        Some(json!({"hookSpecificOutput":{"hookEventName":"Stop","additionalContext":text}}))
    }

    fn spend(&self, id: &str) {
        if let Ok(mut commands) = self.commands.lock() {
            for run in commands.get_mut(id).into_iter().flatten() {
                run.spent = true;
            }
        }
    }
}

fn plain(path: &str) -> String {
    path.replace('\\', "/")
        .replace("//?/", "")
        .replace("//", "/")
        .to_lowercase()
}

fn now() -> i64 {
    crate::tasks::now_ms() / 1_000
}

/// One reminder is given for each update of a stage.
fn due(entry: &Record, reminded: &Reminded) -> bool {
    entry.open && entry.owner_epoch != 0 && reminded.commits.get(&entry.issue) != Some(&entry.commit)
}

/// Whether a shell command makes commits. A false hit costs nothing: a commit must be there too.
fn commits(command: &str) -> bool {
    command.split(['\n', ';', '&', '|']).any(|part| {
        let mut words = part.split_whitespace().map(|word| {
            word.trim_matches(['"', '\'', '(', ')', '$', '{', '}', '`'])
                .to_ascii_lowercase()
        });
        words.any(|word| matches!(word.rsplit(['/', '\\', '(', '`', '=']).next(), Some("git" | "git.exe")))
            && words.any(|word| matches!(word.as_str(), "commit" | "merge" | "cherry-pick" | "revert" | "am"))
    })
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::super::audit_tests::{init_git_repo, ScriptedGh};
    use super::super::handle;
    use super::super::tests::{Profile, ISSUE, URL};
    use super::*;

    fn commit(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
            ])
            .args(["-q", "--allow-empty", "-m", "next"])
            .args(args)
            .current_dir(repo)
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn stop(recall: &Recall, id: &str, payload: Value) -> Option<Value> {
        let until = Instant::now() + Duration::from_secs(30);
        recall
            .may_remind(id)
            .then(|| recall.remind(id, &payload, until))
            .flatten()
    }

    fn ran(command: &str) -> Value {
        json!({"tool_name":"Bash","tool_input":{"command":command}})
    }

    /// A profile whose thread "first" has updated its stage from the checkout.
    fn updated(gh: &ScriptedGh) -> (Profile, std::path::PathBuf, Recall) {
        let profile = Profile::new();
        let repo = profile.0.join("roadmap-repo");
        init_git_repo(&repo, "https://github.com/example/roadmap.git");
        let update = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"next":"Go on"});
        handle(&profile.0, "first", &update, gh).unwrap();
        let recall = Recall::new(profile.0.clone());
        (profile, repo, recall)
    }

    #[test]
    fn finds_commands_that_commit() {
        for command in [
            "git commit -m x",
            "cd /d/p && git -C . commit -qam 'x'",
            r#""C:/Program Files/Git/bin/git.exe" -c a=b cherry-pick abc"#,
            "x=$(git merge main)",
        ] {
            assert!(commits(command), "{command}");
        }
        for command in ["git status", "git add . ; echo commit", "digit commit", "gh pr merge 5"] {
            assert!(!commits(command), "{command}");
        }
    }

    #[test]
    fn reminds_once_after_the_threads_own_commit_until_the_next_update() {
        let gh = ScriptedGh::default();
        let (profile, repo, recall) = updated(&gh);
        let own_commit = |args: &[&str]| {
            recall.note_command("first", &ran("git commit -m next"));
            commit(&repo, args);
        };
        recall.note_command("first", &ran("git commit --dry-run"));
        assert_eq!(stop(&recall, "first", json!({})), None, "no newer commit");
        own_commit(&[]);
        for ended_otherwise in [
            json!({"stop_hook_active":true}),
            json!({"background":true}),
            json!({"error":"refused"}),
            json!({"termination":"USER_CANCELED"}),
        ] {
            assert_eq!(stop(&recall, "first", ended_otherwise), None);
        }
        assert_eq!(recall.remind("first", &json!({}), Instant::now()), None, "too late");
        let asked = stop(&recall, "first", json!({"termination":"completed"})).unwrap();
        let text = asked["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(text.contains(URL) && text.contains("main") && text.contains("update_stage"));
        assert_eq!(asked["hookSpecificOutput"]["hookEventName"], "Stop");
        assert_eq!(stop(&recall, "first", json!({})), None, "asked once");
        own_commit(&[]);
        assert_eq!(stop(&recall, "first", json!({})), None, "not before an update");

        // Handed over and back without an update: still the same reminder.
        let take = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"take_over":true});
        handle(&profile.0, "second", &take, &gh).unwrap();
        handle(&profile.0, "first", &take, &gh).unwrap();
        own_commit(&[]);
        assert_eq!(stop(&recall, "first", json!({})), None, "handed back");

        // Nor when another stage was reminded about in between.
        let dir = record::dir(&profile.0);
        let mut reminded = Reminded::read(&dir, "first").unwrap();
        reminded.commits.insert("example/roadmap#8".into(), "a".repeat(40));
        reminded.save(&dir, "first").unwrap();
        own_commit(&[]);
        assert_eq!(stop(&recall, "first", json!({})), None, "another stage since");

        handle(&profile.0, "first", &json!({"next":"Later"}), &gh).unwrap();
        own_commit(&[]);
        // Another thread's update holds the writers' lock while it talks to GitHub.
        let updating = record::Writer::wait(&dir).unwrap();
        assert!(
            stop(&recall, "first", json!({})).is_some(),
            "updated and committed again"
        );
        drop(updating);

        // The rewritten commit is not newer than the one of the update.
        handle(&profile.0, "first", &json!({"next":"Later still"}), &gh).unwrap();
        own_commit(&["--amend"]);
        assert_eq!(stop(&recall, "first", json!({})), None, "a rewritten branch");
    }

    #[test]
    fn another_threads_commit_causes_no_reminder() {
        let gh = ScriptedGh::default();
        let (profile, repo, recall) = updated(&gh);
        let mine = ran("git commit -m next");
        // Its own command failed, and it went on before the other commit was made.
        recall.note_command_at("first", &mine, now() - 60);
        recall.note_command_at("first", &ran("git status"), now() - 50);
        commit(&repo, &[]);
        assert_eq!(stop(&recall, "first", json!({})), None);
        // Both ran a commit command when it was made.
        recall.note_command("first", &mine);
        recall.note_command("second", &mine);
        commit(&repo, &[]);
        assert_eq!(stop(&recall, "first", json!({})), None);
        // The other thread's went on in the background while it ran the next command.
        let mut background = mine.clone();
        background["tool_input"]["run_in_background"] = json!(true);
        recall.note_command_at("second", &background, now() - 60);
        recall.note_command_at("second", &ran("git status"), now() - 50);
        recall.note_command("first", &mine);
        commit(&repo, &[]);
        assert_eq!(stop(&recall, "first", json!({})), None);
        // One that ran in another checkout has nothing to do with it, even if it may still go on (agy).
        let recall = Recall::new(profile.0.clone());
        let mut elsewhere = mine.clone();
        elsewhere["reframe_agy"] = json!(true);
        // Updated from a folder of the checkout: the whole checkout counts.
        std::fs::create_dir(repo.join("src")).unwrap();
        let folder = json!({"next":"Below","repository":repo.join("src").to_string_lossy()});
        handle(&profile.0, "first", &folder, &gh).unwrap();
        let path = repo.to_string_lossy().into_owned();
        for (cwd, named) in [
            (profile.0.to_string_lossy().into_owned(), false),
            (format!("{path}-fix"), false),
            (format!("{path} fixed"), false),
            (path.replace('/', "\\"), true),
            (format!("{path}/docs"), true),
        ] {
            elsewhere["cwd"] = json!(cwd);
            recall.note_command_at("second", &elsewhere, now() - 60);
            recall.note_command("first", &mine);
            commit(&repo, &[]);
            assert_eq!(stop(&recall, "first", json!({})).is_none(), named, "{cwd}");
            handle(&profile.0, "first", &json!({"next":cwd.len().to_string()}), &gh).unwrap();
        }
        elsewhere["cwd"] = json!("C:/Users/user");
        elsewhere["tool_input"]["command"] = json!(format!("cd '{}' && git commit -m next", repo.display()));
        recall.note_command_at("second", &elsewhere, now() - 60);
        recall.note_command("first", &mine);
        commit(&repo, &[]);
        assert_eq!(stop(&recall, "first", json!({})), None, "its text names the checkout");
        for (text, named) in [
            ("cd 'e:/x/app' && git commit", true),
            ("git -C e:/x/app commit", true),
            ("cd \"e:/x/app/src\" && git commit", true),
            ("cd 'e:/x/app fix' && git commit", false),
            ("cd e:/x/app-fix && git commit", false),
            ("cd e:/x/my/e:/x/apps", false),
        ] {
            assert_eq!(names(text, "e:/x/app"), named, "{text}");
        }
        // Updated through its own commit; the other one comes before its stop.
        let recall = Recall::new(profile.0.clone());
        recall.note_command_at("first", &mine, now() - 60);
        handle(&profile.0, "first", &json!({"next":"Wait"}), &gh).unwrap();
        commit(&repo, &[]);
        assert_eq!(stop(&recall, "first", json!({})), None);
    }

    #[test]
    fn a_thread_without_a_stage_is_looked_at_once() {
        let profile = Profile::new();
        let recall = Recall::new(profile.0.clone());
        recall.note_command("second", &ran("git commit -m next"));
        assert!(recall.may_remind("second"));
        assert_eq!(stop(&recall, "second", json!({})), None);
        assert!(!recall.may_remind("second"));
        recall.note_command("second", &ran("git status"));
        assert!(!recall.may_remind("second"));
    }

    #[tokio::test]
    async fn an_answered_stop_is_passed_on_as_one_only_when_the_client_is_gone() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let gh = ScriptedGh::default();
        let (profile, repo, _) = updated(&gh);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let attached = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let port = crate::hooks::start("tok".into(), tx, attached, None, profile.0.clone())
            .await
            .unwrap();
        let send = |event: &'static str, body: Value| async move {
            let body = body.to_string();
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let request = format!(
                "POST /hook/first/{event} HTTP/1.1\r\nX-Reframe-Token: tok\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            stream
        };
        let post = |event: &'static str, body: Value| async move {
            let mut answer = String::new();
            send(event, body).await.read_to_string(&mut answer).await.unwrap();
            answer
        };
        let wait = Duration::from_secs(10);

        // Answered, never passed on.
        post("PreToolUse", ran("git commit -m next")).await;
        commit(&repo, &[]);
        drop(send("Stop", json!({})).await);
        let passed_on = tokio::time::timeout(wait, rx.recv()).await.unwrap().unwrap();
        assert_eq!(passed_on.event, "Stop", "the client did not wait for the answer");

        handle(&profile.0, "first", &json!({"next":"Later"}), &gh).unwrap();
        post("PreToolUse", ran("git commit -m next")).await;
        commit(&repo, &[]);
        assert!(post("Stop", json!({})).await.contains("update_stage"));
        let passed_on = tokio::time::timeout(wait, rx.recv()).await.unwrap().unwrap();
        assert_eq!(passed_on.event, crate::hooks::STAGE_REMINDER_EVENT);
        assert!(post("Stop", json!({"stop_hook_active":true})).await.ends_with("{}"));
        let passed_on = tokio::time::timeout(wait, rx.recv()).await.unwrap().unwrap();
        assert_eq!(passed_on.event, "Stop");
    }
}
