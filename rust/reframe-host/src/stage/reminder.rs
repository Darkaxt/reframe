//! One reminder when a thread stops with commits its stage does not know.

use std::time::Duration;

use serde_json::{json, Value};

use super::record::{self, Writer};
use super::{facts, Recall};

/// How long after a commit command was started its commit may be made: the longest a client lets a command run.
const COMMAND_SECONDS: i64 = 600;
const KEPT: usize = 50;

impl Recall {
    /// Notes when the thread runs a command that commits, so another thread's commits in its checkout do not count.
    pub(crate) fn note_command(&self, id: &str, payload: &Value) {
        self.note_command_at(id, payload, crate::tasks::now_ms() / 1_000);
    }

    fn note_command_at(&self, id: &str, payload: &Value, now: i64) {
        if !matches!(payload["tool_name"].as_str(), Some("Bash" | "PowerShell"))
            || !payload["tool_input"]["command"].as_str().is_some_and(commits)
        {
            return;
        }
        if let Ok(mut commands) = self.commands.lock() {
            let times = commands.entry(id.to_owned()).or_default();
            times.push(now);
            if times.len() > KEPT {
                times.remove(0);
            }
        }
    }

    /// The text that has a thread go on once and update its stage; None lets it stop.
    pub(super) fn remind(&self, id: &str, payload: &Value) -> Option<String> {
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
        let commands = self.commands.lock().ok()?.get(id)?.clone();
        let dir = record::dir(&self.profile);
        let due = |entry: &record::Record| {
            entry.open && entry.owner_epoch != 0 && !entry.reminded && entry.pending.is_empty()
        };
        let seen = record::read(&dir, id).ok().filter(due)?;
        let own = facts::newer_commit_times(&seen, Duration::from_millis(500))
            .into_iter()
            .any(|made| {
                commands
                    .iter()
                    .any(|&run| (run..=run + COMMAND_SECONDS).contains(&made))
            });
        if !own {
            return None;
        }
        // Written down before it is given: without that it could be given at every stop.
        let writer = Writer::open(&dir).ok()?;
        let mut entry = record::read(&dir, id).ok().filter(due)?;
        if entry.commit != seen.commit {
            return None;
        }
        entry.reminded = true;
        writer.save(id, &entry).ok()?;
        Some(format!(
            "You committed to {} after the last update of your stage {}. Call update_stage once now with what changed \
             (next, remaining, done, met with its evidence), then stop. Do not repeat your last answer. Reframe asks \
             this once.",
            entry.branch, entry.url
        ))
    }

    pub(super) fn has_commit_commands(&self, id: &str) -> bool {
        self.commands.lock().is_ok_and(|commands| commands.contains_key(id))
    }
}

pub(super) fn answer(text: &str) -> Value {
    json!({"hookSpecificOutput":{"hookEventName":"Stop","additionalContext":text}})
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
    use std::path::Path;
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
        recall
            .handles(id, "Stop", &payload)
            .then(|| recall.answer(id, "Stop", &payload))
            .flatten()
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
        let profile = Profile::new();
        let repo = profile.0.join("roadmap-repo");
        init_git_repo(&repo, "https://github.com/example/roadmap.git");
        let gh = ScriptedGh::default();
        let recall = Recall::new(profile.0.clone());
        let ran = json!({"tool_name":"Bash","tool_input":{"command":"git commit -m next"}});
        let now = crate::tasks::now_ms() / 1_000;
        let update = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"next":"Go on"});
        handle(&profile.0, "first", &update, &gh).unwrap();

        recall.note_command("first", &ran);
        assert_eq!(stop(&recall, "first", json!({})), None, "no newer commit");
        commit(&repo, &[]);
        for ended_otherwise in [
            json!({"stop_hook_active":true}),
            json!({"background":true}),
            json!({"error":"refused"}),
            json!({"termination":"USER_CANCELED"}),
        ] {
            assert_eq!(stop(&recall, "first", ended_otherwise), None);
        }
        let asked = stop(&recall, "first", json!({"termination":"completed"})).unwrap();
        let text = asked["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
        assert!(text.contains(URL) && text.contains("main") && text.contains("update_stage"));
        assert_eq!(asked["hookSpecificOutput"]["hookEventName"], "Stop");
        assert_eq!(stop(&recall, "first", json!({})), None, "asked once");
        commit(&repo, &[]);
        assert_eq!(stop(&recall, "first", json!({})), None, "not before an update");

        handle(&profile.0, "first", &json!({"next":"Later"}), &gh).unwrap();
        assert_eq!(stop(&recall, "first", json!({})), None, "nothing new");
        commit(&repo, &[]);
        assert!(
            stop(&recall, "first", json!({})).is_some(),
            "updated and committed again"
        );

        // The rewritten commit is not newer than the one of the update.
        handle(&profile.0, "first", &json!({"next":"Later still"}), &gh).unwrap();
        commit(&repo, &["--amend"]);
        assert_eq!(stop(&recall, "first", json!({})), None, "a rewritten branch");

        // Another thread's commit: this one ran no commit command, or long before.
        handle(&profile.0, "first", &json!({"next":"Wait"}), &gh).unwrap();
        commit(&repo, &[]);
        let restarted = Recall::new(profile.0.clone());
        assert_eq!(stop(&restarted, "first", json!({})), None);
        restarted.note_command("second", &ran);
        assert_eq!(stop(&restarted, "first", json!({})), None);
        restarted.note_command_at("first", &ran, now - 2 * COMMAND_SECONDS);
        assert_eq!(stop(&restarted, "first", json!({})), None);
        assert_eq!(stop(&restarted, "second", json!({})), None, "no stage");
    }

    #[tokio::test]
    async fn an_answered_stop_is_not_passed_on_as_one() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let profile = Profile::new();
        let repo = profile.0.join("roadmap-repo");
        init_git_repo(&repo, "https://github.com/example/roadmap.git");
        let update = json!({"issue":ISSUE,"repository":repo.to_string_lossy(),"next":"Go on"});
        handle(&profile.0, "first", &update, &ScriptedGh::default()).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let attached = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let port = crate::hooks::start("tok".into(), tx, attached, None, profile.0.clone())
            .await
            .unwrap();
        let post = |event: &'static str, body: Value| async move {
            let body = body.to_string();
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let request = format!(
                "POST /hook/first/{event} HTTP/1.1\r\nX-Reframe-Token: tok\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            answer
        };
        let ran = json!({"tool_name":"Bash","tool_input":{"command":"git commit -m next"}});
        // Answered, never passed on.
        post("PreToolUse", ran).await;
        commit(&repo, &[]);
        assert!(post("Stop", json!({})).await.contains("update_stage"));
        let wait = std::time::Duration::from_secs(10);
        let passed_on = tokio::time::timeout(wait, rx.recv()).await.unwrap().unwrap();
        assert_eq!(passed_on.event, crate::hooks::STAGE_REMINDER_EVENT);
        assert!(post("Stop", json!({"stop_hook_active":true})).await.ends_with("{}"));
        let passed_on = tokio::time::timeout(wait, rx.recv()).await.unwrap().unwrap();
        assert_eq!(passed_on.event, "Stop");
    }
}
