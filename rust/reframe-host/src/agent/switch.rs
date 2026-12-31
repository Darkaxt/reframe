//! Transactional in-place `/resume` and `/branch` switching for embedded host
//! sessions (#402 T16 + Transition checks).
use super::{AdoptedSession, Agents, Bridge, OpenSession, Turn};
use crate::{host::Input, tasks::Tasks};
use reframe_agent::{workspace_history, Provider, Ui};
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
        original_id: Uuid,
        destination_id: Uuid,
        request: workspace_history::BranchRequest,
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
            SwitchKind::Branch {
                original_id: current_conv,
                destination_id,
                request: branch_request(p)?,
            }
        }
        _ => return Err("Unsupported switch method".into()),
    };

    // Opening the source for inspection and preparing the destination each
    // consume a provider. Use the same selection, not a clone of runtime state.
    let inspection_provider = Agents::provider(p)?;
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
        inspection_provider,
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
            let prepared = current_lifecycle.lock().is_ok_and(|mut life| life.holds_resources());
            let committed = outcome.is_ok();
            let _ = ui.event(json!({"kind":"done","error":outcome.err(),"local":ui.local,
                "prepared":prepared,"switch":true,"switchCommitted":committed}));
        })
        .map_err(|e| e.to_string())?;

    agents.turns.insert(id, turn);
    Ok(json!(true))
}

fn branch_request(p: &Value) -> Result<workspace_history::BranchRequest, String> {
    let optional_string = |key: &str| match &p[key] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.as_str())),
        _ => Err(format!("Expected {key} to be a string")),
    };
    let at = optional_string("at")?.map(super::history::parse_uuid).transpose()?;
    let name = optional_string("name")?.map(str::to_owned);
    let before = match p["before"] {
        Value::Null => false,
        Value::Bool(value) => value,
        _ => return Err("Expected before to be a boolean".into()),
    };
    if before && at.is_none() {
        return Err("The before cut requires a message UUID".into());
    }
    Ok(workspace_history::BranchRequest { name, at, before })
}

#[cfg(test)]
#[test]
fn host_branch_accepts_names_without_cuts_and_rejects_before_without_uuid() {
    assert_eq!(
        branch_request(&json!({})).unwrap(),
        workspace_history::BranchRequest::default()
    );
    let id = Uuid::new_v4();
    let named = branch_request(&json!({"name":id.to_string()})).unwrap();
    assert_eq!(named.name, Some(id.to_string()));
    assert_eq!(named.at, None);
    let cut = branch_request(&json!({"at":id.to_string(),"before":true})).unwrap();
    assert_eq!(cut.at, Some(id));
    assert!(cut.before);
    assert!(branch_request(&json!({"before":true})).is_err());
    assert!(branch_request(&json!({"name":true})).is_err());
}

struct SwitchContext {
    store_dir: PathBuf,
    current_root: PathBuf,
    current_path: PathBuf,
    current_lifecycle: Arc<Mutex<reframe_agent::Lifecycle>>,
    prior_generation: Arc<AtomicBool>,
    provider: Provider,
    inspection_provider: Provider,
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
            ctx.inspection_provider,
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
            Some(current_session),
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
            request,
            ..
        } => workspace_history::prepare_branch_switch_with_options(
            current_session,
            &ctx.store_dir,
            *destination_id,
            request,
            ctx.provider,
            config.as_deref(),
            ctx.cancel.clone(),
            &workspace_history::SwitchOptions::default(),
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
    let mut switched = json!({
        "kind": "switched",
        "conversation": next_conversation,
        "launchRoot": next_launch_root,
        "status": next_status,
    });
    if let (SwitchKind::Branch { original_id, .. }, Some(title)) = (&ctx.kind, prepared.branch_title()) {
        switched["title"] = json!(title);
        switched["originalSessionId"] = json!(original_id.to_string());
        switched["advisory"] = json!(workspace_history::SAME_CHECKOUT_ADVISORY);
    }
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
        switched,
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
