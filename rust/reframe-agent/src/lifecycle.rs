//! Logical-session hooks, adapted from OpenClaude src/utils/hooks.ts @ 2fb88b8.
//! Keep approved end hooks, startup status and bounded rendered maps between host turns.
use super::*;

pub struct Lifecycle {
    maps: repomap::Cache,
    language: lsp::Service,
    web: web::Cache,
    jobs: process::background::Jobs,
    transcript: Option<PathBuf>,
    lease: std::sync::Weak<fs::File>,
    writer: std::sync::Weak<()>,
    source: &'static str,
    started: Option<Result<(), String>>,
    end: Option<(process::Extensions, Value)>,
}

impl Lifecycle {
    pub fn new(resume: bool) -> Self {
        Self {
            maps: Default::default(),
            language: Default::default(),
            web: Default::default(),
            jobs: Default::default(),
            transcript: None,
            lease: Default::default(),
            writer: Default::default(),
            source: if resume { "resume" } else { "startup" },
            started: None,
            end: None,
        }
    }

    /// Only the same open instance can reuse the lock held by a running command.
    /// A weak writer token prevents two live turn writers sharing that lock.
    pub fn resume_turn(
        &mut self,
        root: &Path,
        path: &Path,
        provider: Provider,
        cancel: Arc<AtomicBool>,
    ) -> Result<Session, String> {
        let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
        if self.writer.upgrade().is_some() || self.transcript.as_ref().is_some_and(|p| p != &absolute) {
            return Err("Session writer busy or transcript changed".into());
        }
        let session = Session::open_owned(root, path, true, provider, cancel, self.lease.upgrade())?;
        self.writer = Arc::downgrade(&session.writer);
        Ok(session)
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
        if self.transcript.as_ref().is_some_and(|p| p != &session.transcript) {
            return Err("Session transcript changed".into());
        }
        self.transcript = Some(session.transcript.clone());
        self.lease = Arc::downgrade(&session.history.lease);
        self.writer = Arc::downgrade(&session.writer);
        session.jobs = self.jobs.clone();
        session.maps = self.maps.clone();
        session.language = self.language.clone();
        session.web = self.web.clone();
        self.end = session
            .extensions
            .end_hooks()
            .map(|hooks| (hooks, session.hook_payload(json!({}))));
        Ok(())
    }

    pub fn retire_language(&self) {
        self.language.close();
    }

    pub fn jobs(&self) -> process::background::Jobs {
        self.jobs.clone()
    }

    pub fn job_control(&self, prompt: &str) -> Option<Result<String, String>> {
        process::background::arguments(prompt).map(|args| self.jobs.control(args))
    }

    pub fn needs_finish(&self) -> bool {
        self.end.is_some() || self.jobs.occupied() || self.language.occupied()
    }

    pub fn finish(&mut self, reason: &str) -> Result<(), String> {
        self.jobs.close();
        self.language.close();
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
