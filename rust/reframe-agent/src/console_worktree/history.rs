//! Console history commands and transactional adoption of session switches (#402).

mod picker;

use reframe_agent::{
    workspace_history::{
        parse_branch_command, parse_history_command, plan_handoff, prepare_branch_switch_with_options,
        prepare_resume_switch_with_options, run_history_command, HandoffPlan, HistoryCommand, HistoryFilter,
        HistoryScope, PreparedSwitch, SessionSummary, SwitchOptions, SAME_CHECKOUT_ADVISORY,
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

impl SwitchContext<'_> {
    fn options(&self) -> SwitchOptions {
        SwitchOptions {
            plugin_dirs: self.plugin_dirs.to_vec(),
            bare: self.bare,
        }
    }

    fn read(&self, command: &str) -> Result<String, String> {
        Ok(run_history_command(self.store_dir, self.current_root, command, self.cancel)?.text)
    }
}

pub enum HistoryOutcome {
    Cancelled,
    Notice(String),
    Switch(Box<AdoptedSwitch>),
}

pub struct AdoptedSwitch {
    pub session: Session,
    pub lifecycle: Lifecycle,
    pub transcript_path: PathBuf,
    pub launch_root: PathBuf,
    pub message: String,
}

pub fn handle_history(
    cmd: &str,
    args: &str,
    session: &Session,
    ctx: &SwitchContext<'_>,
    ui: &mut dyn Ui,
) -> Result<HistoryOutcome, String> {
    let notice = |text| Ok(HistoryOutcome::Notice(text));
    match cmd {
        "/sessions" => {
            let (archived, args) = archived_list(args);
            let command = format!("list {args}");
            let HistoryCommand::List(filter) = parse_history_command(&command)? else {
                unreachable!("list command")
            };
            if !ui.interactive() || filter.limit.is_some() || filter.offset != 0 {
                if archived {
                    return Err("Use /sessions --archived without pagination flags in an interactive terminal.".into());
                }
                return notice(ctx.read(&command)?);
            }
            let scope = filter.scope;
            match picker::manage(ctx, filter, archived)? {
                Some(summary) => resume(session, ctx, ui, summary, scope),
                None => Ok(HistoryOutcome::Cancelled),
            }
        }
        "/report" => notice(ctx.read(&format!("report {args}"))?),
        "/replay" => replay(args, ctx, ui.interactive()),
        "/resume" => {
            require_terminal(cmd, ui)?;
            let (selector, scope) = resume_selection(args)?;
            match picker::choose(ctx, scope_filter(scope), selector.as_deref(), "Resume")? {
                Some(summary) => resume(session, ctx, ui, summary, scope),
                None => Ok(HistoryOutcome::Cancelled),
            }
        }
        "/branch" | "/fork" => {
            require_terminal(cmd, ui)?;
            branch(&format!("{cmd} {args}"), session, ctx, ui)
        }
        _ => Err(format!("Unknown history command: {cmd}")),
    }
}

fn archived_list(args: &str) -> (bool, &str) {
    let (first, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    if first == "--archived" {
        (true, rest.trim_start())
    } else {
        (false, args)
    }
}

// The original explicit UUID syntax remains covered by the pre-existing console tests.
#[cfg(test)]
pub(super) fn parse_resume_args(args: &str) -> Result<(Uuid, HistoryScope), String> {
    let (selector, scope) = resume_selection(args)?;
    let id = selector
        .as_deref()
        .and_then(picker::normalized_uuid)
        .ok_or("Expected a session UUID")?;
    Ok((id, scope))
}

fn resume_selection(args: &str) -> Result<(Option<String>, HistoryScope), String> {
    let HistoryCommand::Replay { selector, scope, query } = parse_history_command(&format!("replay {args}"))? else {
        unreachable!("replay command")
    };
    if query != Default::default() {
        return Err("Usage: /resume [UUID|TITLE] [--current|--siblings|--all]".into());
    }
    Ok((selector, scope))
}

fn scope_filter(scope: HistoryScope) -> HistoryFilter {
    HistoryFilter {
        scope,
        ..Default::default()
    }
}

fn require_terminal(cmd: &str, ui: &dyn Ui) -> Result<(), String> {
    if !ui.interactive() {
        return Err(format!("{cmd} requires an interactive foreground terminal."));
    }
    Ok(())
}

fn scope_arg(scope: HistoryScope) -> &'static str {
    match scope {
        HistoryScope::CurrentWorkspace => "--current",
        HistoryScope::VerifiedSiblings => "--siblings",
        HistoryScope::AllProjects => "--all",
    }
}

fn replay(args: &str, ctx: &SwitchContext<'_>, interactive: bool) -> Result<HistoryOutcome, String> {
    let command = format!("replay {args}");
    if !interactive {
        return Ok(HistoryOutcome::Notice(ctx.read(&command)?));
    }
    let HistoryCommand::Replay { selector, scope, query } = parse_history_command(&command)? else {
        unreachable!("replay command")
    };
    if query.step.is_some() || query.revision.is_some() || query.cursor.is_some() {
        return Ok(HistoryOutcome::Notice(ctx.read(&command)?));
    }
    let Some(summary) = picker::choose(ctx, scope_filter(scope), selector.as_deref(), "Replay")? else {
        return Ok(HistoryOutcome::Cancelled);
    };
    Ok(HistoryOutcome::Notice(ctx.read(&format!(
        "replay {} {} --steps {}",
        summary.id,
        scope_arg(scope),
        query.view.as_str()
    ))?))
}

fn current_provider(session: &Session, provider_name: &str) -> Result<Provider, String> {
    let status = session.status();
    let model = status["model"].as_str().ok_or("Missing active model")?;
    let effort = status["effort"].as_str().map(str::to_owned);
    Provider::new(provider_name, model, effort)
}

fn resume(
    session: &Session,
    ctx: &SwitchContext<'_>,
    ui: &mut dyn Ui,
    summary: SessionSummary,
    scope: HistoryScope,
) -> Result<HistoryOutcome, String> {
    match plan_handoff(&summary, scope) {
        HandoffPlan::SwitchDirectory { destination, command, .. } => Ok(HistoryOutcome::Notice(format!(
            "Session {} belongs to another workspace ({:?}).\nIn-place switch is not performed for All Projects.\n{command}",
            summary.id, destination
        ))),
        HandoffPlan::InPlace { session_id, recorded_cwd, .. } => {
            let prepared = prepare_resume_switch_with_options(
                Some(session),
                ctx.store_dir,
                session_id,
                &recorded_cwd,
                current_provider(session, ctx.provider_name)?,
                ctx.explicit_config,
                Arc::clone(ctx.cancel),
                &ctx.options(),
                ui,
            )?;
            let message = format!("Resumed session: {:?}", prepared.target_path());
            finish_switch(prepared, ctx, message)
        }
    }
}

fn branch(
    command: &str,
    session: &Session,
    ctx: &SwitchContext<'_>,
    ui: &mut dyn Ui,
) -> Result<HistoryOutcome, String> {
    let request = parse_branch_command(command)?.ok_or("Expected /branch or /fork")?;
    let destination = Uuid::new_v4();
    let prepared = prepare_branch_switch_with_options(
        session,
        ctx.store_dir,
        destination,
        &request,
        current_provider(session, ctx.provider_name)?,
        ctx.explicit_config,
        Arc::clone(ctx.cancel),
        &ctx.options(),
        ui,
    )?;
    let message = format!(
        "Branched into {:?} ({destination}). Original: {:?}.\n{SAME_CHECKOUT_ADVISORY}",
        prepared.branch_title().unwrap_or("Untitled"),
        ctx.current_transcript
    );
    finish_switch(prepared, ctx, message)
}

fn finish_switch(
    mut prepared: PreparedSwitch,
    ctx: &SwitchContext<'_>,
    message: String,
) -> Result<HistoryOutcome, String> {
    let mut lifecycle = Lifecycle::new(true);
    lifecycle.start(prepared.session_mut())?;
    if ctx.cancel.load(Ordering::Acquire) {
        return Err("Session switch cancelled before adoption".into());
    }
    let transcript_path = prepared.target_path().to_path_buf();
    let launch_root = prepared.target_launch_root().to_path_buf();
    Ok(HistoryOutcome::Switch(Box::new(AdoptedSwitch {
        session: prepared.commit(),
        lifecycle,
        transcript_path,
        launch_root,
        message,
    })))
}
