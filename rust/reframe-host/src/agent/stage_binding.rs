//! Original conversation open, proof retention and asynchronous stage lease adoption.
use super::*;
use reframe_agent::Session;

/// The files of one conversation, as every request names them.
pub(super) struct Place {
    pub(super) path: PathBuf,
    pub(super) root: PathBuf,
    pub(super) profile: PathBuf,
}
impl Place {
    pub(super) fn of(agents: &Agents, id: &str, p: &Value) -> Result<Self, String> {
        let string = |key: &str| {
            p[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("Missing {key}"))
        };
        let conversation = string("conversation")?;
        for value in [id, conversation] {
            if value.len() != 36 || !value.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
                return Err("Invalid session identifier".into());
            }
        }
        let root = PathBuf::from(string("cwd")?);
        if !root.is_absolute() {
            return Err("Expected an absolute workspace".into());
        }
        #[cfg(test)]
        if agents.trusted_profile.is_none() {
            let profile = PathBuf::from(string("profile")?);
            let path = profile.join("agent-sessions").join(format!("{conversation}.jsonl"));
            return Ok(Self { path, root, profile });
        }
        let profile = agents.validate_supplied_profile(p, true)?;
        let path = checked_store_dir(&profile)?.join(format!("{conversation}.jsonl"));
        Ok(Self { path, root, profile })
    }
}

pub(super) enum StageCandidate {
    Fresh(reframe_agent::StageCreation),
    Reopen(reframe_agent::StageReopen),
}

pub struct StageBound {
    pub(crate) conn: u64,
    pub(crate) answer_id: Value,
    pub(super) id: String,
    pub(super) instance: u64,
    pub(super) generation: Arc<AtomicBool>,
    pub(super) result: Result<reframe_agent::StageSession, String>,
}

impl Agents {
    pub(super) fn open_request(
        &mut self,
        conn: u64,
        id: String,
        instance: u64,
        fresh: bool,
        p: &Value,
    ) -> Result<Value, String> {
        let mut generated;
        let p = if fresh {
            if p.get("conversation").is_some() || p.get("resume").is_some() || self.sessions.contains_key(&id) {
                return Err("Fresh open requires an unused thread and no supplied conversation".into());
            }
            generated = p.clone();
            generated["conversation"] = json!(uuid::Uuid::new_v4().to_string());
            &generated
        } else {
            p
        };
        let place = Place::of(self, &id, p)?;
        let provider = Self::provider(p)?;
        let resume = !fresh && p["resume"] == true;
        let lifecycle = reframe_agent::Lifecycle::new(resume);
        let owner = OpenSession {
            instance,
            conn,
            path: place.path,
            root: place.root,
            generation: Arc::default(),
            jobs: lifecycle.jobs(),
            lifecycle: Arc::new(std::sync::Mutex::new(lifecycle)),
            prepared: false,
            stage_candidate: None,
            stage: None,
            stage_binding: false,
            discard: Arc::default(),
        };
        self.open(id, owner, fresh, resume, provider)
    }

    fn open(
        &mut self,
        id: String,
        mut owner: OpenSession,
        fresh: bool,
        resume: bool,
        provider: Provider,
    ) -> Result<Value, String> {
        std::fs::create_dir_all(owner.path.parent().unwrap()).map_err(|e| e.to_string())?;
        if resume
            && self.sessions.get(&id).is_some_and(|old| {
                old.path == owner.path
                    && old.root == owner.root
                    && old.conn == owner.conn
                    && owner.instance > old.instance
            })
        {
            self.dispose(&id, None);
        }
        let session = if fresh {
            let (session, proof) = Session::open_fresh_host(&owner.root, &owner.path, provider, Arc::default())?;
            owner.stage_candidate = proof.map(StageCandidate::Fresh);
            session
        } else {
            let session = Session::open(&owner.root, &owner.path, resume, provider, Arc::default())?;
            if resume {
                owner.stage_candidate = session.stage_reopen_proof().ok().map(StageCandidate::Reopen);
            }
            session
        };
        let mut status = session.status();
        if fresh {
            status["conversation"] = json!(owner.path.file_stem().and_then(|value| value.to_str()));
        }
        status["stagePending"] = json!(owner.stage_candidate.is_some());
        owner
            .lifecycle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain_workspace(&session);
        drop(session);
        self.dispose(&id, None);
        self.sessions.insert(id, owner);
        Ok(status)
    }

    pub(crate) fn bind_stage(
        &mut self,
        conn: u64,
        answer_id: Value,
        p: &Value,
        inputs: UnboundedSender<Input>,
    ) -> Result<(), String> {
        let id = p["sessionId"].as_str().ok_or("Missing sessionId")?.to_owned();
        let instance = p["instance"].as_u64().ok_or("Missing instance")?;
        let place = Place::of(self, &id, p)?;
        if self.turns.contains_key(&id) {
            return Err("A turn is already running".into());
        }
        let owner = self.owned(conn, &id, instance, &place)?;
        let candidate = owner.stage_candidate.take().ok_or("No pending stage binding")?;
        let generation = owner.generation.clone();
        let folder = p["cwd"].as_str().ok_or("Missing workspace")?.to_owned();
        std::thread::Builder::new()
            .name("agent-stage-bind".into())
            .spawn(move || {
                let host = crate::stage_adapter::StageServices;
                let result = if generation.load(Ordering::Acquire) {
                    Err("Stale session instance".into())
                } else {
                    match candidate {
                        StageCandidate::Fresh(proof) => {
                            reframe_agent::StageSession::register_host(&place.profile, &id, &folder, proof, &host)
                        }
                        StageCandidate::Reopen(proof) => {
                            reframe_agent::StageSession::reopen_host_proven(&place.profile, &id, &folder, proof, &host)
                        }
                    }
                };
                let _ = inputs.send(Input::AgentStageBound(StageBound {
                    conn,
                    answer_id,
                    id,
                    instance,
                    generation,
                    result,
                }));
            })
            .map_err(|e| e.to_string())?;
        owner.stage_binding = true;
        Ok(())
    }

    pub(crate) fn stage_bound(&mut self, bound: StageBound) -> Result<Value, String> {
        let owner = self
            .sessions
            .get_mut(&bound.id)
            .filter(|owner| {
                owner.conn == bound.conn
                    && owner.instance == bound.instance
                    && owner.stage_binding
                    && Arc::ptr_eq(&owner.generation, &bound.generation)
            })
            .ok_or("Stale stage binding")?;
        owner.stage_binding = false;
        match bound.result {
            Ok(stage) => {
                let profile = self
                    .trusted_profile
                    .clone()
                    .ok_or("Host launch profile is unavailable")?;
                owner.stage = Some(stage_release::Owner::new(stage, profile, self.stage_release.clone()));
                Ok(json!({"available": true}))
            }
            Err(error) => Ok(json!({"available": false, "error": error})),
        }
    }
}
