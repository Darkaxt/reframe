//! Worktree callbacks from the Rust program that embeds this crate.
//! Adapted from OpenClaude src/utils/hooks.ts (registered callbacks) @ 2fb88b8.
use super::{WorktreeCallback, WorktreeCallbackFn};
use crate::Session;
use serde_json::Value;
use std::sync::{atomic::AtomicBool, Arc};
use std::time::{Duration, Instant};

impl Session {
    /// Register a `WorktreeCreate` or `WorktreeRemove` callback of the embedding program.
    ///
    /// Only for trusted Rust code; settings, tools, prompts and IPC cannot reach it. Call it after
    /// `configure`. The callback belongs to this open session: it follows a change of directory,
    /// but is never saved, so register it again after opening, resuming or forking.
    ///
    /// Callbacks run after configured hooks, in registration order, and only once the user approved
    /// the worktree change. `plugin` is the root of the plugin it comes from, if any; a policy that
    /// allows only managed hooks then skips it. `timeout` is 1 to 60 seconds. The callback runs on
    /// the session's thread, so it must stop by itself at the deadline or when the flag is set; an
    /// answer after that is discarded.
    ///
    /// Input is the hook payload. `WorktreeCreate` reports the absolute path of the directory it
    /// made; `WorktreeRemove` deletes `worktree_path` and may return `{}`.
    ///
    /// ```no_run
    /// use serde_json::{json, Value};
    /// use std::{sync::atomic::AtomicBool, time::{Duration, Instant}};
    ///
    /// fn install(session: &mut reframe_agent::Session) -> Result<(), String> {
    ///     session.register_worktree_callback(
    ///         "WorktreeCreate",
    ///         None,
    ///         Duration::from_secs(30),
    ///         |input: &Value, _deadline: Instant, _cancel: &AtomicBool| {
    ///             let name = input["name"].as_str().ok_or("missing name")?;
    ///             let path = std::path::Path::new("D:/checkouts").join(name);
    ///             std::fs::create_dir(&path).map_err(|e| e.to_string())?;
    ///             Ok(json!({"hookSpecificOutput":{"hookEventName":"WorktreeCreate","worktreePath":path}}))
    ///         },
    ///     )
    /// }
    /// ```
    pub fn register_worktree_callback(
        &mut self,
        event: &str,
        plugin: Option<&str>,
        timeout: Duration,
        callback: impl Fn(&Value, Instant, &AtomicBool) -> Result<Value, String> + Send + Sync + 'static,
    ) -> Result<(), String> {
        // Configuring replaces the hook set and decides the managed-only policy.
        if !self.configured {
            return Err("Configure the session before registering worktree callbacks".into());
        }
        let handler: WorktreeCallbackFn = Arc::new(callback);
        self.extensions.register_worktree_callback(WorktreeCallback {
            event: event.to_owned(),
            plugin_root: plugin.map(str::to_owned),
            timeout,
            handler,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{settings::Snapshot, Provider, Session, Ui};
    use serde_json::{json, Value};
    use std::{
        fs,
        path::Path,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        thread,
        time::{Duration, Instant, SystemTime},
    };

    const LIMIT: Duration = Duration::from_secs(30);

    struct Console(bool);
    impl Ui for Console {
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            self.0
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn open(root: &Path, transcript: &Path, resume: bool) -> Session {
        let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
        Session::open(root, transcript, resume, provider, Arc::default()).unwrap()
    }
    fn configure(session: &mut Session, config: Value) {
        let sources = vec![];
        session
            .apply_snapshot(Snapshot { sources, config }, &mut Console(true))
            .unwrap();
    }

    fn create_checkout(path: &Path, deadline: Instant, cancel: &AtomicBool) -> Result<(), String> {
        // EnterWorktree captures its start before invoking us. Require a real birth time
        // strictly newer than this later sample; a Windows filesystem timestamp can lag it.
        let entered = SystemTime::now();
        let parent = path.parent().ok_or("missing checkout parent")?;
        while Instant::now() < deadline && !cancel.load(Ordering::Relaxed) {
            // Fresh names avoid reusing a deleted name's creation time (NTFS tunneling).
            let candidate = tempfile::tempdir_in(parent).map_err(|e| e.to_string())?;
            let created = fs::symlink_metadata(candidate.path())
                .and_then(|metadata| metadata.created())
                .map_err(|e| e.to_string())?;
            if entered < created && created <= SystemTime::now() {
                // Rename within the same parent preserves the directory's creation time.
                fs::rename(candidate.path(), path).map_err(|e| e.to_string())?;
                let _ = candidate.keep();
                return Ok(());
            }
            candidate.close().map_err(|e| e.to_string())?;
            thread::yield_now();
        }
        Err("checkout creation timestamp did not advance before the hook stopped".into())
    }

    #[test]
    fn callbacks_follow_a_move_but_never_a_reopened_conversation() {
        let temp = tempfile::tempdir().unwrap();
        let _store = crate::worktree::set_test_store(temp.path().join("worktree-store"));
        let (root, made) = (temp.path().join("workspace"), temp.path().join("made"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&made).unwrap();
        let transcript = temp.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let log = Arc::new(Mutex::new(Vec::<String>::new()));

        let mut session = open(&root, &transcript, false);
        let early = session.register_worktree_callback("WorktreeCreate", None, LIMIT, |_, _, _| Ok(json!({})));
        assert!(early.unwrap_err().contains("Configure"));
        // No hooks in the settings: the policy has to reach callbacks all the same.
        configure(&mut session, json!({"allowManagedHooksOnly":true}));

        for (event, limit) in [("PreToolUse", LIMIT), ("WorktreeCreate", Duration::from_secs(61))] {
            assert!(session
                .register_worktree_callback(event, None, limit, |_, _, _| Ok(json!({})))
                .is_err());
        }
        let seen = log.clone();
        session
            .register_worktree_callback("WorktreeCreate", Some("D:/plugins/wt"), LIMIT, move |_, _, _| {
                seen.lock().unwrap().push("plugin".into());
                Err("must be filtered".into())
            })
            .unwrap();
        assert!(!session.extensions.has_worktree_create());
        for label in ["first", "second"] {
            let (seen, made) = (log.clone(), made.clone());
            session
                .register_worktree_callback("WorktreeCreate", None, LIMIT, move |input, deadline, cancel| {
                    let name = input["name"].as_str().ok_or("missing name")?;
                    seen.lock().unwrap().push(format!("{label} create {name}"));
                    if label == "first" {
                        return Ok(json!({}));
                    }
                    let path = made.join(name);
                    create_checkout(&path, deadline, cancel)?;
                    Ok(json!({"hookSpecificOutput":{"hookEventName":"WorktreeCreate","worktreePath":path}}))
                })
                .unwrap();
        }
        let seen = log.clone();
        session
            .register_worktree_callback("WorktreeRemove", None, LIMIT, move |input, _, _| {
                let path = input["worktree_path"].as_str().ok_or("missing path")?;
                fs::remove_dir_all(path).map_err(|e| e.to_string())?;
                seen.lock().unwrap().push("remove".into());
                Ok(json!({}))
            })
            .unwrap();

        let enter = |session: &mut Session, name: &str, allow: bool| {
            session.call(
                "EnterWorktree",
                &json!({"name":name}),
                "enter",
                &mut Console(allow),
                false,
            )
        };
        assert!(enter(&mut session, "one", false).is_err());
        assert!(log.lock().unwrap().is_empty(), "nothing runs before approval");

        enter(&mut session, "one", true).unwrap();
        assert_eq!(
            session.root.canonicalize().unwrap(),
            made.join("one").canonicalize().unwrap()
        );
        let input = json!({"action":"remove","discard_changes":true});
        session
            .call("ExitWorktree", &input, "exit", &mut Console(true), false)
            .unwrap();
        assert!(!made.join("one").exists());
        enter(&mut session, "two", true).unwrap();
        let expected = [
            "first create one",
            "second create one",
            "remove",
            "first create two",
            "second create two",
        ];
        assert_eq!(*log.lock().unwrap(), expected);
        drop(session);

        let mut session = open(&root, &transcript, true);
        configure(&mut session, json!({}));
        assert!(!session.extensions.has_worktree_create() && !session.extensions.has_worktree_remove());
        assert_eq!(log.lock().unwrap().len(), expected.len());
    }
}
