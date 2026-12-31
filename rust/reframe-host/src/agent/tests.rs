use super::*;

mod worktree;

#[test]
fn only_a_dispatched_current_turn_approval_can_be_answered_once() {
    let mut agents = Agents::default();
    let (answers, rx) = mpsc::sync_channel(1);
    let (tx, _events) = tokio::sync::mpsc::unbounded_channel();
    let cancel = Arc::<AtomicBool>::default();
    agents.turns.insert(
        "tile".into(),
        Turn {
            instance: 1,
            conn: 2,
            cancel: cancel.clone(),
            review_cancel: Arc::default(),
            pending: None,
            answers,
            interrupt: Box::new(|| {}),
            completed: false,
        },
    );
    let answer = |agents: &mut Agents, token: u64| {
        agents.request(
            2,
            "answer",
            &json!({"sessionId":"tile","instance":1,"token":token,"approved":true}),
            tx.clone(),
        )
    };
    let event = |turn, data| Event {
        conn: 2,
        id: "tile".into(),
        instance: 1,
        turn,
        data,
        adopt: None,
    };
    assert!(answer(&mut agents, 17).is_err());
    assert!(agents.event(event(Arc::default(), json!({"kind":"done"}))).is_none());
    assert!(agents
        .event(event(cancel, json!({"kind":"approve","token":17})))
        .is_some());
    assert!(answer(&mut agents, 16).is_err());
    assert!(answer(&mut agents, 17).is_ok());
    assert_eq!(rx.try_recv().unwrap(), (17, json!(true)));
    assert!(answer(&mut agents, 17).is_err());
    let current = agents.turns["tile"].cancel.clone();
    assert!(agents
        .event(event(current, json!({"kind":"question","token":18})))
        .is_some());
    assert!(answer(&mut agents, 18).is_err());
    let response = json!({"sessionId":"tile","instance":1,"token":18,"responses":[{"selected":[0]}]});
    assert!(agents.request(2, "respond", &response, tx.clone()).is_ok());
    assert_eq!(rx.try_recv().unwrap(), (18, response["responses"].clone()));
    assert!(agents.request(2, "respond", &response, tx.clone()).is_err());
    let current = agents.turns["tile"].cancel.clone();
    assert!(agents
        .event(event(current, json!({"kind":"plan_review","token":19})))
        .is_some());
    let review = json!({"sessionId":"tile","instance":1,"token":19,"responses":{"outcome":"leave"}});
    assert!(answer(&mut agents, 19).is_err());
    assert!(agents.request(2, "respond", &review, tx.clone()).is_err());
    assert!(agents.request(2, "review", &review, tx.clone()).is_ok());
    assert_eq!(rx.try_recv().unwrap(), (19, review["responses"].clone()));
    assert!(agents.request(2, "review", &review, tx.clone()).is_err());
    agents.turns["tile"].review_cancel.store(20, Ordering::Release);
    let cancel_review = |agents: &mut Agents, token: u64| {
        agents.request(
            2,
            "cancelReview",
            &json!({"sessionId":"tile","instance":1,"token":token}),
            tx.clone(),
        )
    };
    assert!(cancel_review(&mut agents, 19).is_err());
    assert!(cancel_review(&mut agents, 20).is_ok());
    assert!(cancel_review(&mut agents, 20).is_err());
    assert!(!agents.turns["tile"].cancel.load(Ordering::Acquire));
    assert!(rx.try_recv().is_err());
    for kind in [Interaction::Plan, Interaction::Question] {
        assert_eq!(kind.timeout(), None);
    }
    assert_eq!(Interaction::Approval.timeout(), Some(Duration::from_secs(300)));
    agents.dispose("tile", Some(1));
    assert_eq!(rx.try_recv().unwrap(), (0, Value::Null));
}

#[test]
fn history_event_routing_enforces_instance_conn_and_generation() {
    let mut agents = Agents::default();
    let generation = Arc::<AtomicBool>::default();
    let lifecycle = reframe_agent::Lifecycle::new(false);
    agents.sessions.insert(
        "tile".into(),
        OpenSession {
            instance: 3,
            conn: 7,
            path: PathBuf::from("C:/profile/agent-sessions/00000000-0000-0000-0000-000000000001.jsonl"),
            root: PathBuf::from("C:/work/a"),
            jobs: lifecycle.jobs(),
            prepared: false,
            stage_candidate: None,
            stage: None,
            stage_binding: false,
            discard: Arc::default(),
            lifecycle: Arc::new(std::sync::Mutex::new(lifecycle)),
            generation: generation.clone(),
        },
    );
    let make = |conn, instance, turn| Event {
        conn,
        id: "tile".into(),
        instance,
        turn,
        data: json!({"kind":"history","requestId":1,"action":"list","result":{},"error":null}),
        adopt: None,
    };
    assert!(agents.event(make(99, 3, generation.clone())).is_none());
    assert!(agents.event(make(7, 4, generation.clone())).is_none());
    assert!(agents.event(make(7, 3, Arc::default())).is_none());
    let ok = agents.event(make(7, 3, generation.clone())).unwrap();
    assert_eq!(ok["data"]["kind"], "history");
    let preview = Event {
        conn: 7,
        id: "tile".into(),
        instance: 3,
        turn: generation,
        data: json!({"kind":"exitPreview","requestId":2,"result":{"state":"active"},"error":null}),
        adopt: None,
    };
    assert_eq!(agents.event(preview).unwrap()["data"]["kind"], "exitPreview");
}

#[test]
fn cancelled_switch_keeps_the_router_preparation_state() {
    let mut agents = Agents::default();
    let life = reframe_agent::Lifecycle::new(false);
    let cancel = Arc::new(AtomicBool::new(true));
    let (answers, _receiver) = mpsc::sync_channel(1);
    agents.sessions.insert(
        "tile".into(),
        OpenSession {
            instance: 1,
            conn: 2,
            path: PathBuf::from("C:/profile/agent-sessions/current.jsonl"),
            root: PathBuf::from("C:/work/a"),
            jobs: life.jobs(),
            lifecycle: Arc::new(std::sync::Mutex::new(life)),
            generation: Arc::default(),
            prepared: true,
            stage_candidate: None,
            stage: None,
            stage_binding: false,
            discard: Arc::default(),
        },
    );
    agents.turns.insert(
        "tile".into(),
        Turn {
            instance: 1,
            conn: 2,
            cancel: cancel.clone(),
            review_cancel: Arc::default(),
            pending: None,
            answers,
            interrupt: Box::new(|| {}),
            completed: false,
        },
    );
    let done = agents
        .event(Event {
            conn: 2,
            instance: 1,
            id: "tile".into(),
            turn: cancel,
            data: json!({"kind":"done","switch":true,"prepared":true}),
            adopt: None,
        })
        .expect("switch completion");
    assert_eq!(done["data"]["prepared"], true);
    assert!(done["data"]["error"].is_string());
    assert!(agents.sessions["tile"].prepared);
}

#[test]
fn switch_adoption_updates_session_only_when_current_and_retires_stale() {
    let mut agents = Agents::default();
    let prior_gen = Arc::<AtomicBool>::default();
    let old_life = reframe_agent::Lifecycle::new(false);
    agents.sessions.insert(
        "tile".into(),
        OpenSession {
            instance: 1,
            conn: 2,
            path: PathBuf::from("C:/profile/agent-sessions/00000000-0000-0000-0000-000000000001.jsonl"),
            root: PathBuf::from("C:/work/a"),
            jobs: old_life.jobs(),
            prepared: false,
            stage_candidate: None,
            stage: None,
            stage_binding: false,
            discard: Arc::default(),
            lifecycle: Arc::new(std::sync::Mutex::new(old_life)),
            generation: prior_gen.clone(),
        },
    );
    let (answers, _rx) = mpsc::sync_channel(1);
    let cancel = Arc::<AtomicBool>::default();
    agents.turns.insert(
        "tile".into(),
        Turn {
            instance: 1,
            conn: 2,
            cancel: cancel.clone(),
            review_cancel: Arc::default(),
            pending: None,
            answers,
            interrupt: Box::new(|| {}),
            completed: false,
        },
    );

    // Stale prior generation must be rejected (confirm=false) without modifying the active session.
    let stale_life = reframe_agent::Lifecycle::new(true);
    let (stale_tx, stale_rx) = mpsc::sync_channel(1);
    let stale_event = Event {
        conn: 2,
        id: "tile".into(),
        instance: 1,
        turn: cancel.clone(),
        data: json!({"kind":"switched","conversation":"00000000-0000-0000-0000-000000000002"}),
        adopt: Some(AdoptedSession {
            prior_generation: Arc::default(),
            session: OpenSession {
                instance: 1,
                conn: 2,
                path: PathBuf::from("C:/profile/agent-sessions/00000000-0000-0000-0000-000000000002.jsonl"),
                root: PathBuf::from("C:/work/b"),
                jobs: stale_life.jobs(),
                prepared: false,
                stage_candidate: None,
                stage: None,
                stage_binding: false,
                discard: Arc::default(),
                lifecycle: Arc::new(std::sync::Mutex::new(stale_life)),
                generation: Arc::default(),
            },
            confirm: stale_tx,
        }),
    };
    assert!(agents.event(stale_event).is_none());
    assert_eq!(stale_rx.try_recv().unwrap(), false);
    assert_eq!(agents.sessions["tile"].root, PathBuf::from("C:/work/a"));

    // Matching prior generation adopts the new session, confirms=true, and rotates generation.
    let next_life = reframe_agent::Lifecycle::new(true);
    let next_gen = Arc::<AtomicBool>::default();
    let (ok_tx, ok_rx) = mpsc::sync_channel(1);
    let ok_event = Event {
        conn: 2,
        id: "tile".into(),
        instance: 1,
        turn: cancel,
        data: json!({"kind":"switched","conversation":"00000000-0000-0000-0000-000000000002","launchRoot":"C:/work/b"}),
        adopt: Some(AdoptedSession {
            prior_generation: prior_gen.clone(),
            session: OpenSession {
                instance: 1,
                conn: 2,
                path: PathBuf::from("C:/profile/agent-sessions/00000000-0000-0000-0000-000000000002.jsonl"),
                root: PathBuf::from("C:/work/b"),
                jobs: next_life.jobs(),
                prepared: false,
                stage_candidate: None,
                stage: None,
                stage_binding: false,
                discard: Arc::default(),
                lifecycle: Arc::new(std::sync::Mutex::new(next_life)),
                generation: next_gen.clone(),
            },
            confirm: ok_tx,
        }),
    };
    let out = agents.event(ok_event).unwrap();
    assert_eq!(ok_rx.try_recv().unwrap(), true);
    assert_eq!(out["data"]["kind"], "switched");
    assert_eq!(agents.sessions["tile"].root, PathBuf::from("C:/work/b"));
    assert!(Arc::ptr_eq(&agents.sessions["tile"].generation, &next_gen));
    assert!(!Arc::ptr_eq(&agents.sessions["tile"].generation, &prior_gen));
    // Even another in-flight binding for this exact connection and instance cannot accept the old result.
    agents.sessions.get_mut("tile").unwrap().stage_binding = true;
    assert!(agents
        .stage_bound(StageBound {
            conn: 2,
            answer_id: json!(5),
            id: "tile".into(),
            instance: 1,
            generation: prior_gen,
            result: Err("test old registration result".into()),
        })
        .is_err());
    assert!(agents.sessions["tile"].stage_binding);
}

#[test]
fn stage_registration_requires_fresh_host_history_and_published_roster() {
    let scratch = worktree::TempDir::new("reframe-stage-binding");
    let profile = std::fs::canonicalize(scratch.path()).unwrap();
    let root = profile.join("checkout");
    std::fs::create_dir(&root).unwrap();
    let mut agents = Agents::new(Some(profile.clone()));
    let id = uuid::Uuid::new_v4().to_string();
    let supplied = uuid::Uuid::new_v4().to_string();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut p = json!({"sessionId":id,"instance":1,"profile":profile,"cwd":root,
        "provider":"chatgpt","model":"codexplan", "conversation":supplied});
    assert!(agents.request(2, "openFresh", &p, tx.clone()).is_err());
    assert_eq!(
        agents.request(2, "open", &p, tx.clone()).unwrap()["stagePending"],
        false
    );
    assert!(agents.bind_stage(2, json!(1), &p, tx.clone()).is_err());
    p["text"] = json!("/stage status");
    agents.request(2, "submit", &p, tx.clone()).unwrap();
    let Some(Input::Agent(status)) = rx.blocking_recv() else {
        panic!("expected passive stage status")
    };
    let status = agents.event(status).unwrap();
    assert_eq!(status["data"]["kind"], "done");
    assert!(status["data"]["local"]
        .as_str()
        .unwrap()
        .contains("No verified original stage binding"));
    agents.dispose(&id, None);
    p.as_object_mut().unwrap().remove("text");
    p.as_object_mut().unwrap().remove("conversation");

    for (roster, stale) in [(false, false), (true, false), (true, true)] {
        let id = uuid::Uuid::new_v4().to_string();
        p["sessionId"] = json!(id);
        let open = agents.request(2, "openFresh", &p, tx.clone()).unwrap();
        let conversation = open["conversation"].as_str().unwrap();
        assert_ne!(conversation, supplied);
        assert_eq!(open["stagePending"], true);
        let mut bind = p.clone();
        bind["conversation"] = json!(conversation);
        if roster {
            std::fs::write(
                profile.join("threads.json"),
                json!({"threads":[
                    {"id":id,"conversationId":conversation,"folder":root}
                ]})
                .to_string(),
            )
            .unwrap();
        }
        assert!(agents.bind_stage(3, json!(1), &bind, tx.clone()).is_err());
        agents.bind_stage(2, json!(1), &bind, tx.clone()).unwrap();
        let Some(Input::AgentStageBound(bound)) = rx.blocking_recv() else {
            panic!("expected stage result")
        };
        if stale {
            assert!(bound.result.is_ok());
            // Model the new owner generation of a successful switch before the router sees the reply.
            let current = agents.sessions.get_mut(&id).unwrap();
            current.generation = Arc::default();
            assert!(agents.stage_bound(bound).is_err());
            assert!(agents.sessions[&id].stage.is_none());
        } else {
            let response = agents.stage_bound(bound).unwrap();
            assert_eq!(response["available"], roster, "{response}");
        }
        agents.dispose(&id, None);
        if roster {
            let path = profile.join("agent-sessions").join(format!("{conversation}.jsonl"));
            let session = Session::open(&root, &path, true, Agents::provider(&p).unwrap(), Arc::default()).unwrap();
            // No /stage turn ran; a recovery client can already reopen the original binding.
            let recovered = reframe_agent::StageSession::reopen_recovery(
                &profile,
                &id,
                root.to_str().unwrap(),
                &session,
                &crate::stage_adapter::StageServices,
            )
            .unwrap();
            assert!(recovered
                .inspect(&session, &crate::stage_adapter::StageServices)
                .unwrap()
                .is_none());
        }
    }
}

#[test]
fn history_and_switch_requests_reject_invalid_inputs_synchronously() {
    let mut agents = Agents::default();
    let (tx, _events) = tokio::sync::mpsc::unbounded_channel();
    let life = reframe_agent::Lifecycle::new(false);
    agents.sessions.insert(
        "tile".into(),
        OpenSession {
            instance: 1,
            conn: 2,
            path: PathBuf::from("C:/profile/agent-sessions/00000000-0000-0000-0000-000000000001.jsonl"),
            root: PathBuf::from("C:/work/a"),
            jobs: life.jobs(),
            prepared: false,
            stage_candidate: None,
            stage: None,
            stage_binding: false,
            discard: Arc::default(),
            lifecycle: Arc::new(std::sync::Mutex::new(life)),
            generation: Arc::default(),
        },
    );
    // Non-interactive (background/queued) requests must be rejected.
    assert!(agents
        .request(
            2,
            "history",
            &json!({"sessionId":"tile","instance":1,"action":"list","interactive":false}),
            tx.clone(),
        )
        .is_err());
    assert!(agents
        .request(
            2,
            "exitPreview",
            &json!({"sessionId":"tile","instance":1,"provider":"chatgpt","model":"codexplan","interactive":false}),
            tx.clone(),
        )
        .is_err());
    assert!(agents
        .request(
            2,
            "history",
            &json!({"sessionId":"tile","instance":1,"action":"bogus","interactive":true}),
            tx.clone(),
        )
        .is_err());
    assert!(agents
        .request(
            2,
            "history",
            &json!({"sessionId":"tile","instance":1,"action":"replay","conversation":"../evil","interactive":true}),
            tx.clone(),
        )
        .is_err());
    // Mismatched caller profile or cwd must be rejected on every route.
    assert!(agents
        .request(
            2,
            "history",
            &json!({"sessionId":"tile","instance":1,"profile":"C:/other-profile","action":"list","interactive":true}),
            tx.clone(),
        )
        .is_err());
    assert!(agents
        .request(
            2,
            "exitPreview",
            &json!({"sessionId":"tile","instance":1,"profile":"C:/other-profile","provider":"chatgpt","model":"codexplan","interactive":true}),
            tx.clone(),
        )
        .is_err());
    assert!(agents
        .request(
            2,
            "resume",
            &json!({"sessionId":"tile","instance":1,"profile":"C:/other-profile","conversation":"00000000-0000-0000-0000-000000000002","targetCwd":"C:/work/b","provider":"chatgpt","model":"codexplan","interactive":true}),
            tx.clone(),
        )
        .is_err());
    assert!(agents
        .request(
            2,
            "resume",
            &json!({"sessionId":"tile","instance":1,"conversation":"00000000-0000-0000-0000-000000000002","targetCwd":"relative","provider":"chatgpt","model":"codexplan","interactive":true}),
            tx.clone(),
        )
        .is_err());

    // Busy session must reject exitPreview (including editorOnly).
    let (answers, _rx) = mpsc::sync_channel(1);
    agents.turns.insert(
        "tile".into(),
        Turn {
            instance: 1,
            conn: 2,
            cancel: Arc::default(),
            review_cancel: Arc::default(),
            pending: None,
            answers,
            interrupt: Box::new(|| {}),
            completed: false,
        },
    );
    assert!(agents
        .request(
            2,
            "exitPreview",
            &json!({"sessionId":"tile","instance":1,"provider":"chatgpt","model":"codexplan","editorOnly":true,"interactive":true}),
            tx,
        )
        .is_err());

    // Disposing marks prior generation stale so late editorOnly/preview events cannot launch.
    let old_gen = agents.sessions["tile"].generation.clone();
    agents.dispose("tile", Some(1));
    assert!(old_gen.load(Ordering::Acquire));
}

#[test]
fn launch_profile_consistency_refuses_foreign_profile_without_side_effects() {
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let base = TempDir(std::env::temp_dir().join(format!(
        "reframe-host-profile402-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    )));
    let trusted_profile = base.0.join("trusted-profile");
    let ptyhost_dir = trusted_profile.join("ptyhost");
    let second_profile = base.0.join("second-profile");
    let workspace = base.0.join("workspace");
    std::fs::create_dir_all(&ptyhost_dir).unwrap();
    std::fs::create_dir_all(&second_profile).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    let derived = crate::files::Files::new(&ptyhost_dir, 42).profile_dir();
    assert!(derived.is_some());
    let mut agents = Agents::new(derived);
    let (tx, _events) = tokio::sync::mpsc::unbounded_channel();

    let session_id = "00000000-0000-0000-0000-000000000010";
    let conversation = "00000000-0000-0000-0000-000000000011";
    let second_str = second_profile.to_string_lossy().into_owned();
    let workspace_str = workspace.to_string_lossy().into_owned();

    // Foreign profile is rejected before fork, open, and submit with no store/file creation.
    let foreign_fork = json!({
        "profile": second_str,
        "cwd": workspace_str,
        "conversation": conversation,
        "destination": "00000000-0000-0000-0000-000000000012",
        "provider": "chatgpt",
        "at": "00000000-0000-0000-0000-000000000013",
        "before": true,
    });
    assert!(agents.validate_supplied_profile(&foreign_fork, true).is_err());

    let foreign_open = json!({
        "sessionId": session_id,
        "instance": 1,
        "conversation": conversation,
        "cwd": workspace_str,
        "profile": second_str,
        "provider": "chatgpt",
        "model": "codexplan",
        "resume": false,
    });
    assert!(agents.request(2, "open", &foreign_open, tx.clone()).is_err());
    assert!(agents
        .request(
            2,
            "open",
            &json!({
                "sessionId": session_id,
                "instance": 1,
                "conversation": conversation,
                "cwd": workspace_str,
                "profile": "relative-profile",
                "provider": "chatgpt",
                "model": "codexplan",
                "resume": false,
            }),
            tx.clone(),
        )
        .is_err());
    assert!(!second_profile.join("agent-sessions").exists());
    assert!(!second_profile.join("tasks").exists());

    // Valid dispatch with an equivalent non-canonical path under the trusted profile succeeds.
    let alias_profile = ptyhost_dir.join("..").to_string_lossy().into_owned();
    let valid_open = json!({
        "sessionId": session_id,
        "instance": 1,
        "conversation": conversation,
        "cwd": workspace_str,
        "profile": alias_profile,
        "provider": "chatgpt",
        "model": "codexplan",
        "resume": false,
    });
    assert!(agents.request(2, "open", &valid_open, tx.clone()).is_ok());
    assert!(trusted_profile.join("agent-sessions").is_dir());
    assert!(!second_profile.join("agent-sessions").exists());

    // Profile-less existing-session store binding remains valid; foreign profile is rejected.
    let opened = &agents.sessions[session_id];
    assert_eq!(
        history::bound_store(&agents, opened, &json!({"sessionId": session_id, "instance": 1})).unwrap(),
        opened.path.parent().unwrap()
    );
    assert!(history::bound_store(
        &agents,
        opened,
        &json!({"sessionId": session_id, "instance": 1, "profile": second_str})
    )
    .is_err());
    assert!(agents
        .request(
            2,
            "history",
            &json!({"sessionId": session_id, "instance": 1, "profile": second_str, "action": "list", "interactive": true}),
            tx.clone(),
        )
        .is_err());

    // Foreign profile on submit is rejected before any task/session side effects.
    let foreign_submit = json!({
        "sessionId": session_id,
        "instance": 1,
        "conversation": conversation,
        "cwd": workspace_str,
        "profile": second_str,
        "provider": "chatgpt",
        "model": "codexplan",
        "text": "hello",
        "interactive": true,
    });
    assert!(agents.request(2, "submit", &foreign_submit, tx).is_err());
    assert!(!second_profile.join("agent-sessions").exists());
    assert!(!second_profile.join("tasks").exists());

    agents.dispose(session_id, Some(1));
}
