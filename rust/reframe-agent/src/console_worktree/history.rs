//! Console `/sessions`, `/replay`, `/report`, `/resume`, and `/branch` commands (#402 T16, T18).
//! Delegates to `reframe_agent::workspace_history` and adopts switches transactionally
//! with a fresh `Lifecycle` per switch.

use reframe_agent::{
    workspace_history::{
        find_session_by_id, plan_handoff, prepare_branch_switch, prepare_resume_switch, replay_session,
        run_history_command, HandoffPlan, HistoryScope,
    },
    Lifecycle, Provider, Session, Ui,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use uuid::Uuid;

pub struct SwitchContext<'a> {
    pub store_dir: &'a Path,
    pub current_root: &'a Path,
    pub current_transcript: &'a Path,
    pub provider_name: &'a str,
    pub explicit_config: Option<&'a Path>,
    pub plugin_dirs: &'a [PathBuf],
    pub bare: bool,
    pub cancel: &'a Arc<AtomicBool>,
}

pub struct AdoptedSwitch {
    pub session: Session,
    pub lifecycle: Lifecycle,
    pub transcript_path: PathBuf,
    pub launch_root: PathBuf,
    pub message: String,
}

/// Translate console `/sessions`, `/replay`, `/report` into `run_history_command`.
pub fn handle_readonly_history(
    cmd: &str,
    args: &str,
    store_dir: &Path,
    current_root: &Path,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let sub = match cmd {
        "/sessions" => "list",
        "/replay" => "replay",
        "/report" => "report",
        _ => return Err(format!("Unknown history command: {cmd}")),
    };
    let full = if args.trim().is_empty() {
        sub.to_owned()
    } else {
        format!("{sub} {}", args.trim())
    };
    let out = run_history_command(store_dir, current_root, &full, cancel)?;
    Ok(out.text)
}

/// Parse `/resume <UUID> [--current|--siblings|--all]`.
pub fn parse_resume_args(args: &str) -> Result<(Uuid, HistoryScope), String> {
    let mut id = None;
    let mut scope = HistoryScope::VerifiedSiblings;
    for tok in args.split_whitespace() {
        match tok {
            "--current" => scope = HistoryScope::CurrentWorkspace,
            "--siblings" => scope = HistoryScope::VerifiedSiblings,
            "--all" => scope = HistoryScope::AllProjects,
            other if other.starts_with('-') => {
                return Err(format!("Unknown /resume option: {other}"));
            }
            other if id.is_none() => {
                let raw = other.strip_suffix(".jsonl").unwrap_or(other);
                id = Some(Uuid::parse_str(raw).map_err(|_| format!("Invalid session UUID: {other}"))?);
            }
            other => return Err(format!("Unexpected /resume argument: {other}")),
        }
    }
    Ok((
        id.ok_or("Usage: /resume <SESSION_UUID> [--current|--siblings|--all]")?,
        scope,
    ))
}

fn current_provider(session: &Session, provider_name: &str) -> Result<Provider, String> {
    let status = session.status();
    let model = status["model"].as_str().ok_or("Missing active model")?;
    let effort = status["effort"].as_str().map(str::to_owned);
    Provider::new(provider_name, model, effort)
}

/// Handle `/resume ID` with verified siblings default and inert All Projects handoff.
pub fn handle_resume(
    args: &str,
    session: &Session,
    ctx: &SwitchContext<'_>,
    ui: &mut dyn Ui,
) -> Result<Result<AdoptedSwitch, String>, String> {
    if !ui.interactive() {
        return Err("/resume requires an interactive foreground terminal.".into());
    }
    let (id, scope) = parse_resume_args(args)?;
    let Some(summary) = find_session_by_id(ctx.store_dir, ctx.current_root, id, scope, ctx.cancel)? else {
        return Err(format!("Session {id} was not found in the selected scope."));
    };
    match plan_handoff(&summary, scope) {
        HandoffPlan::SwitchDirectory {
            destination, command, ..
        } => {
            let notice = format!(
                "Session {id} belongs to another workspace ({}).\nIn-place switch is not performed for All Projects.\n{command}",
                destination.display()
            );
            Ok(Err(notice))
        }
        HandoffPlan::InPlace {
            session_id,
            recorded_cwd,
            ..
        } => {
            let provider = current_provider(session, ctx.provider_name)?;
            let mut prepared = prepare_resume_switch(
                Some(session),
                ctx.store_dir,
                session_id,
                &recorded_cwd,
                provider,
                ctx.explicit_config,
                Arc::clone(ctx.cancel),
                ui,
            )?;
            prepared
                .session_mut()
                .language_options(ctx.plugin_dirs.to_vec(), ctx.bare);
            let mut next_lifecycle = Lifecycle::new(true);
            next_lifecycle.start(prepared.session_mut())?;
            if ctx.cancel.load(Ordering::Acquire) {
                return Err("Session switch cancelled before adoption".into());
            }
            let transcript_path = prepared.target_path().to_path_buf();
            let launch_root = prepared.target_launch_root().to_path_buf();
            let next_session = prepared.commit();
            Ok(Ok(AdoptedSwitch {
                session: next_session,
                lifecycle: next_lifecycle,
                transcript_path: transcript_path.clone(),
                launch_root,
                message: format!("Resumed session: {}", transcript_path.display()),
            }))
        }
    }
}

/// Get the last selectable message UUID from the shared history replay.
pub fn latest_selectable_uuid(ctx: &SwitchContext<'_>) -> Result<String, String> {
    let stem = ctx
        .current_transcript
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Current transcript path has no session UUID")?;
    let session_id = Uuid::parse_str(stem).map_err(|_| "Current transcript filename is not a session UUID")?;
    let replay = replay_session(
        ctx.store_dir,
        ctx.current_root,
        session_id,
        HistoryScope::VerifiedSiblings,
        ctx.cancel,
    )?;
    replay
        .messages
        .iter()
        .rev()
        .find_map(|msg| {
            msg["uuid"]
                .as_str()
                .filter(|u| Uuid::parse_str(u).is_ok())
                .map(str::to_owned)
        })
        .ok_or_else(|| "No selectable message UUID found in current session; pass an explicit UUID to /branch.".into())
}

/// Handle `/branch [MESSAGE_UUID]` transactionally.
pub fn handle_branch(
    args: &str,
    session: &Session,
    ctx: &SwitchContext<'_>,
    ui: &mut dyn Ui,
) -> Result<AdoptedSwitch, String> {
    if !ui.interactive() {
        return Err("/branch requires an interactive foreground terminal.".into());
    }
    let trimmed = args.trim();
    let at_uuid = if trimmed.is_empty() {
        latest_selectable_uuid(ctx)?
    } else if trimmed.split_whitespace().count() == 1 && Uuid::parse_str(trimmed).is_ok() {
        trimmed.to_owned()
    } else {
        return Err("Usage: /branch [MESSAGE_UUID]".into());
    };
    let provider = current_provider(session, ctx.provider_name)?;
    let dest_id = Uuid::new_v4();
    let mut prepared = prepare_branch_switch(
        session,
        ctx.store_dir,
        dest_id,
        &at_uuid,
        false,
        provider,
        ctx.explicit_config,
        Arc::clone(ctx.cancel),
        ui,
    )?;
    prepared
        .session_mut()
        .language_options(ctx.plugin_dirs.to_vec(), ctx.bare);
    let mut next_lifecycle = Lifecycle::new(true);
    next_lifecycle.start(prepared.session_mut())?;
    if ctx.cancel.load(Ordering::Acquire) {
        return Err("Session switch cancelled before adoption".into());
    }
    let transcript_path = prepared.target_path().to_path_buf();
    let launch_root = prepared.target_launch_root().to_path_buf();
    let next_session = prepared.commit();
    Ok(AdoptedSwitch {
        session: next_session,
        lifecycle: next_lifecycle,
        transcript_path: transcript_path.clone(),
        launch_root,
        message: format!(
            "Branched into {} (consumer lease only; no worktree deletion rights inherited).",
            transcript_path.display()
        ),
    })
}
