//! Local stage commands, before MCP and model dispatch.
use super::{stage_release, Bridge, OpenSession};
use crate::stage_adapter::StageServices;
use reframe_agent::{Lifecycle, Session, TurnInput, Ui};
use std::sync::Arc;

pub(super) struct Command {
    passive: bool,
    owner: Option<Arc<stage_release::Owner>>,
}

impl Command {
    pub(super) fn for_prompt(prompt: &str, opened: &OpenSession) -> Result<Option<Self>, String> {
        let Some(args) = prompt
            .trim()
            .strip_prefix("/stage")
            .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
            .map(str::trim)
        else {
            return Ok(None);
        };
        if opened.stage_binding {
            return Err("The stage binding is still being verified".into());
        }
        Ok(Some(Self {
            passive: matches!(args, "" | "status"),
            owner: opened.stage.clone(),
        }))
    }

    pub(super) fn run(&self, lifecycle: &mut Lifecycle, input: TurnInput<'_>, ui: &mut Bridge) -> Result<(), String> {
        let stage = self.owner.as_deref().map(stage_release::Owner::lease);
        let host = StageServices;
        let text = if self.passive {
            if let Some(session) = lifecycle.prepared_session() {
                session.stage_status(stage, &host)
            } else {
                let session = lifecycle.resume_turn(input.root, input.path, input.provider, input.cancel)?;
                lifecycle.retain_workspace(&session);
                session.stage_status(stage, &host)
            }
        } else {
            Session::validate_stage_update(input.prompt)?;
            if !ui.interactive() {
                return Err(
                    "Send /stage update as your own message in an interactive session; nothing was run or queued"
                        .into(),
                );
            }
            let stage =
                stage.ok_or("This conversation has no original stage writer lease; nothing was run or queued")?;
            update(lifecycle, input, stage, ui)
        }?;
        ui.local(&text)
    }
}

fn update(
    lifecycle: &mut Lifecycle,
    input: TurnInput<'_>,
    stage: &reframe_agent::StageSession,
    ui: &mut Bridge,
) -> Result<String, String> {
    let host = StageServices;
    if lifecycle.prepared_session().is_some() {
        return lifecycle
            .prepared_stage_update(&input, Some(stage), &host, ui)?
            .ok_or_else(|| "Unknown stage command".to_owned());
    }
    let mut session = lifecycle.resume_turn(input.root, input.path, input.provider, input.cancel)?;
    let result = session
        .configure_stage(input.config, ui)
        .and_then(|()| session.stage_command(input.prompt, Some(stage), &host, ui))
        .and_then(|text| text.ok_or_else(|| "Unknown stage command".to_owned()));
    lifecycle.retain_workspace(&session);
    result
}
