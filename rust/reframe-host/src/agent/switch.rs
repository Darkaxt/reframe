//! Transactional in-place `/resume` and `/branch` switching for embedded host
//! sessions (#402 T16 + Transition checks).
use super::{AdoptedSession, Agents, Bridge, Event, OpenSession, Turn};
use crate::{host::Input, tasks::Tasks};
use reframe_agent::workspace_history;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

enum SwitchKind {
    Resume {
        target_id: Uuid,
        target_cwd: PathBuf,
    },
    Branch {
        destination_id: Uuid,
        at: String,
        before: bool,
    },
}

pub(super) fn dispatch(
    agents: &mut Agents,
    conn: u64,
    method: &str,
    id: String,
    instance: u64,
    p: &Value,
    inputs: UnboundedSender<Input>,
) -> Result<Value, String> {
    if p["interactive"] != true {
        return Err("Session switching requires an interactive foreground session".into());
    }
    let string = |key: &str| {
        p[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Missing {key}"))
    };
    let opened = agents
        .sessions
        .get(&id)
        .filter(|s| s.instance == instance && s.conn == conn)
        .ok_or("Open the matching agent session before switching")?;
    let store_dir = super::history::bound_store(agents, opened, p)?;
    let tasks_dir = store_dir.parent().ok_or("Session profile unavailable")?.join("tasks");
    let current_root = opened.root.clone();
    let current_path = opened.path.clone();
    let current_lifecycle = opened.lifecycle.clone();
    let prior_generation = opened.generation.clone();
    let provider = Agents::provider(p)?;

    let kind = match method {
        "resume" => {
            let target_id = super::history::parse_uuid(string("conversation")?)?;
            let target_cwd = PathBuf::from(string("targetCwd")?);
            if !target_cwd.is_absolute() {
                return Err("Expected an absolute target workspace".into());
            }
            SwitchKind::Resume { target_id, target_cwd }
        }
        "branch" => {
            let current_conv = super::history::parse_uuid(string("conversation")?)?;
            let expected_path = store_dir.join(format!("{current_conv}.jsonl"));
            if expected_path != current_path {
                return Err("Active conversation does not match branch source".into());
            }
            let destination_id = super::history::parse_uuid(string("destination")?)?;
            let at = super::history::parse_uuid(string("at")?)?.to_string();
            let before = p["before"].as_bool().ok_or("Missing cut direction")?;
            SwitchKind::Branch {
                destination_id,
                at,
                before,
            }
        }
        _ => return Err("Unsupported switch method".into()),
    };

    let cancel = Arc::<AtomicBool>::default();
    let (answers, rx) = mpsc::sync_channel(1);
    let mut ui = Bridge {
        generation: prior_generation.clone(),
        inputs,
        conn,
        instance,
        tasks: Tasks {
            session_id: id.clone(),
            dir: tasks_dir,
        },
        cancel: cancel.clone(),
        rx,
        token: 0,
        local: None,
        review_cancel: Arc::default(),
        interactive: true,
        admitted: false,
    };
    let turn = Turn {
        review_cancel: ui.review_cancel.clone(),
        instance,
        conn,
        cancel: cancel.clone(),
        pending: None,
        answers,
        interrupt: Box::new(provider.interrupt()),
        completed: false,
    };

    let ctx = SwitchContext {
        store_dir,
        current_root,
        current_path,
        current_lifecycle,
        prior_generation,
        provider,
        kind,
        cancel,
        instance,
        conn,
    };

    std::thread::Builder::new()
        .name("agent-switch".into())
        .stack_size(4 * 1024 * 1024)
        .spawn(move || {
            let current_lifecycle = ctx.current_lifecycle.clone();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_switch(ctx, &mut ui)))
                .unwrap_or_else(|_| Err("Agent switch panicked; inspect side effects before retrying".into()));
            let prepared = current_lifecycle.lock().is_ok_and(|life| life.holds_resources());
            let committed = outcome.is_ok();
            let _ = ui.event(json!({"kind":"done","error":outcome.err(),"local":ui.local,
                "prepared":prepared,"switch":true,"switchCommitted":committed}));
        })
        .map_err(|e| e.to_string())?;

    agents.turns.insert(id, turn);
    Ok(json!(true))
}

struct SwitchContext {
    store_dir: PathBuf,
    current_root: PathBuf,
    current_path: PathBuf,
    current_lifecycle: Arc<Mutex<reframe_agent::Lifecycle>>,
    prior_generation: Arc<AtomicBool>,
    provider: reframe_agent::Provider,
    kind: SwitchKind,
    cancel: Arc<AtomicBool>,
    instance: u64,
    conn: u64,
}

fn run_switch(ctx: SwitchContext, ui: &mut Bridge) -> Result<(), String> {
    let mut current_life = ctx
        .current_lifecycle
        .lock()
        .map_err(|_| "Previous agent worker panicked; reopen the session")?;
    if ctx.cancel.load(Ordering::Acquire) {
        return Err("Cancelled".into());
    }
    let inspected = if current_life.prepared_session().is_none() {
        let session = current_life.resume_turn(
            &ctx.current_root,
            &ctx.current_path,
            ctx.provider.clone(),
            ctx.cancel.clone(),
        )?;
        current_life.retain_workspace(&session);
        Some(session)
    } else {
        None
    };
    let current_session = inspected
        .as_ref()
        .or_else(|| current_life.prepared_session())
        .ok_or("Current session is unavailable")?;
    let config = std::env::var_os("REFRAME_AGENT_CONFIG").map(PathBuf::from);
    let prepared_res = match &ctx.kind {
        SwitchKind::Resume { target_id, target_cwd } => workspace_history::prepare_resume_switch(
            Some(&current_session),
            &ctx.store_dir,
            *target_id,
            target_cwd,
            ctx.provider,
            config.as_deref(),
            ctx.cancel.clone(),
            ui,
        ),
        SwitchKind::Branch {
            destination_id,
            at,
            before,
        } => workspace_history::prepare_branch_switch(
            &current_session,
            &ctx.store_dir,
            *destination_id,
            at,
            *before,
            ctx.provider,
            config.as_deref(),
            ctx.cancel.clone(),
            ui,
        ),
    };
    let mut prepared = match prepared_res {
        Ok(p) => p,
        Err(e) => {
            let _ = ui.status(current_session.status());
            return Err(e);
        }
    };
    let next_life = Arc::new(Mutex::new(reframe_agent::Lifecycle::new(true)));
    let mut next_guard = next_life.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = next_guard.start(prepared.session_mut()) {
        drop(prepared);
        next_guard.retire_language();
        next_guard.jobs().close();
        let _ = ui.status(current_session.status());
        return Err(e);
    }
    let next_path = prepared.target_path().to_path_buf();
    let next_launch_root = prepared.target_launch_root().to_path_buf();
    let next_status = prepared.session().status();
    let next_conversation = match &ctx.kind {
        SwitchKind::Resume { target_id, .. } => target_id.to_string(),
        SwitchKind::Branch { destination_id, .. } => destination_id.to_string(),
    };
    let next_jobs = next_guard.jobs();
    let adopted = OpenSession {
        instance: ctx.instance,
        conn: ctx.conn,
        path: next_path,
        root: next_launch_root.clone(),
        lifecycle: next_life.clone(),
        jobs: next_jobs,
        generation: Arc::default(),
        prepared: false,
        stage_candidate: None,
        stage: None,
        stage_binding: false,
        discard: Arc::default(),
    };
    // Hold `next_guard` and leave `prepared` uncommitted until the router
    // validates the live instance/connection/generation and cancellation.
    let (confirm_tx, confirm_rx) = mpsc::sync_channel(1);
    ui.adopt(
        AdoptedSession {
            prior_generation: ctx.prior_generation,
            session: adopted,
            confirm: confirm_tx,
        },
        json!({
            "kind": "switched",
            "conversation": next_conversation,
            "launchRoot": next_launch_root,
            "status": next_status,
        }),
    )?;
    if confirm_rx.recv().ok() != Some(true) {
        drop(prepared);
        next_guard.retire_language();
        next_guard.jobs().close();
        let _ = ui.status(current_session.status());
        return Err("Switch cancelled or superseded before adoption".into());
    }
    let next_session = prepared.commit();
    next_guard.retain_workspace(&next_session);
    drop(next_session);
    drop(inspected);
    current_life.discard_resources();
    Ok(())
}
