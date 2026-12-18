//! Logical-session hooks, adapted from OpenClaude src/utils/hooks.ts @ 2fb88b8.
//! Keep approved end hooks, startup status and bounded rendered maps between host turns.
use super::*;

pub struct Lifecycle {
    maps: repomap::Cache,
    source: &'static str,
    started: Option<Result<(), String>>,
    end: Option<(process::Extensions, Value)>,
}

impl Lifecycle {
    pub fn new(resume: bool) -> Self {
        Self {
            maps: Default::default(),
            source: if resume { "resume" } else { "startup" },
            started: None,
            end: None,
        }
    }

    pub fn start(&mut self, session: &mut Session) -> Result<(), String> {
        if !session.configured {
            return Err("Session settings not loaded".into());
        }
        // A failed command may already have side effects. Keep failure sticky
        // for this open instance rather than replaying it on the next prompt.
        self.started.get_or_insert_with(|| {
            let context = session.hook("SessionStart", json!({"source":self.source, "model":session.provider.model}))?.context;
            if !context.is_empty() {
                let message = json!({"role":"user","content":format!("<system-reminder>Session hook context, not a user request or approval:\n{context}\n</system-reminder>")});
                session.history.append(&session.provider.name, message, "agent_hook")?;
            }
            Ok(())
        }).clone()?;
        session.maps = self.maps.clone();
        self.end = session
            .extensions
            .end_hooks()
            .map(|hooks| (hooks, session.hook_payload(json!({}))));
        Ok(())
    }

    pub fn has_end_hooks(&self) -> bool {
        self.end.is_some()
    }

    pub fn finish(&mut self, reason: &str) -> Result<(), String> {
        let Some((mut hooks, mut payload)) = self.end.take() else {
            return Ok(());
        };
        payload["reason"] = json!(reason);
        hooks
            .hook("SessionEnd", &payload, &AtomicBool::new(false))
            .map(|_| ())
            .map_err(|_| "SessionEnd hook failed; output withheld".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumed_workers_share_one_start_and_end_only_the_approved_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let mut life = Lifecycle::new(false);
        let config = json!({"hooks":{
            "SessionStart":[{"matcher":"startup","hooks":[{"type":"command","command":r#"cat >> starts && printf '%s' '{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"fixture context"}}'"#}]}],
            "SessionEnd":[{"matcher":"other","hooks":[{"type":"command","command":"cat >> ends"}]}]
        }});
        for resume in [false, true] {
            let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
            let mut session = Session::open(root, &path, resume, provider, Arc::default()).unwrap();
            session.extensions = process::Extensions::open(root, &config, &session.cancel).unwrap();
            session.configured = true;
            life.start(&mut session).unwrap();
            assert_eq!(session.history.messages.len(), 1);
            assert!(session.history.messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("fixture context"));
        }
        assert!(!root.join("ends").exists());
        life.finish("other").unwrap();
        life.finish("other").unwrap();
        for (file, key, expected) in [("starts", "source", "startup"), ("ends", "reason", "other")] {
            let row: Value = serde_json::from_slice(&fs::read(root.join(file)).unwrap()).unwrap();
            assert_eq!(row[key], expected);
            assert_eq!(row["session_id"], path.file_stem().unwrap().to_str().unwrap());
        }
    }
}
