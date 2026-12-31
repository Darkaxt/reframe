//! Bash and PowerShell follow Twigpine/OpenClaude @ 2fb88b8. Exec is a Reframe extension.
use super::*;

pub(crate) fn timeout_schema() -> Value {
    json!({"description":"Milliseconds, 1..600000. Default: foreground 120000, background no time limit","anyOf":[{"type":"integer","minimum":1,"maximum":600000},{"type":"null"}]})
}

pub(crate) fn schema() -> Value {
    json!({"name":"Exec","description":"Run an .exe directly in the workspace with explicit approval. Supply a bare PATH name or absolute .exe and literal string arguments ([] for none). No shell quoting, expansion, pipes or redirection. Use Bash or PowerShell for shell syntax. Respect required launchers and gates.",
        "input_schema":{"type":"object","properties":{"timeout":timeout_schema(),"executable":{"type":"string"},"args":{"type":"array","items":{"type":"string"}}},"required":["executable","args"],"additionalProperties":false}})
}

pub(crate) fn schemas(interactive: bool) -> Vec<Value> {
    let mut commands = vec![schema()];
    for name in ["Bash", "PowerShell"] {
        let mut shell = crate::schema(name,"command","Run a command in the workspace with explicit approval. Before destructive Git operations (reset --hard, push --force, checkout --), prefer a safer alternative that achieves the same goal.");
        shell["input_schema"]["properties"]["timeout"] = timeout_schema();
        commands.push(shell);
    }
    if interactive && background::enabled() {
        for tool in &mut commands {
            tool["input_schema"]["properties"]["run_in_background"] = json!({"type":["boolean","null"],"description":"True only for authorized background work. Default false. No time limit unless timeout is supplied; ends when the owner closes. Returns a job ID, not completion. The user can inspect or stop it with /jobs. Keep required launchers and watchdogs."});
        }
    }
    commands
}

impl Extensions {
    // Never silently skip an existing shell gate or pretend argv is a shell script.
    pub(crate) fn covers_direct_commands(&self) -> bool {
        self.hooks.iter().all(|hook| {
            !matches!(
                hook.event.as_str(),
                "PreToolUse" | "PermissionRequest" | "PermissionDenied" | "PostToolUse" | "PostToolUseFailure"
            ) || hook
                .matcher
                .as_ref()
                .is_none_or(|m| m.is_match("Exec") || !(m.is_match("Bash") || m.is_match("PowerShell")))
        })
    }
}

/// Resolve before hooks and approval. The approved absolute path is also the spawn target.
pub(crate) fn prepare(session: &crate::Session, input: &Value) -> Result<Value> {
    resolved(&session.workspace(&session.root)?, input)
}

fn resolved(root: &Workspace, input: &Value) -> Result<Value> {
    let fields = input
        .as_object()
        .filter(|o| {
            o.keys()
                .all(|k| matches!(k.as_str(), "executable" | "args" | "timeout" | "run_in_background"))
        })
        .ok_or("Exec expects executable, args and optional timeout/run_in_background")?;
    timeout(input)?;
    background::requested(input)?;
    let name = fields
        .get("executable")
        .and_then(Value::as_str)
        .filter(|s| !s.contains('\0'))
        .ok_or("Expected executable name")?;
    let args = input["args"]
        .as_array()
        .filter(|a| a.len() <= 1024)
        .ok_or("Expected up to 1024 arguments")?;
    if args.iter().any(|a| a.as_str().is_none_or(|s| s.contains('\0'))) {
        return Err("Expected literal string arguments without NUL".into());
    }
    message_bytes(input)?;
    let target = root.find(name)?;
    let exe = drive_path(&target).unwrap_or(&target);
    working_directory(root, exe)?;
    let mut resolved = input.clone();
    resolved["executable"] = json!(exe.to_str().ok_or("Executable path cannot be displayed exactly")?);
    Ok(resolved)
}

fn direct(root: &Workspace, input: &Value) -> Result<Command> {
    let exe = Path::new(input["executable"].as_str().ok_or("Missing executable")?);
    if !exe.is_absolute() || exe.extension().is_none_or(|ext| !ext.eq_ignore_ascii_case("exe")) {
        return Err("Expected a resolved .exe".into());
    }
    let mut cmd = command(root, exe)?;
    for arg in input["args"].as_array().ok_or("Missing arguments")? {
        cmd.arg(arg.as_str().ok_or("Expected string argument")?);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    Ok(cmd)
}

pub(crate) fn record(input: &Value, result: Result<Value>) -> Result<Value> {
    let exe = input["executable"].as_str().expect("prepared executable");
    match result {
        Ok(Value::String(output)) => Ok(Value::String(format!("Executable: {exe}\n{output}"))),
        Err(e) => Err(format!("Executable: {exe}\n{e}")),
        _ => unreachable!("commands return text"),
    }
}

fn timeout(input: &Value) -> Result<Duration> {
    let millis = match input.get("timeout") {
        None | Some(Value::Null) => 120_000,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=600_000).contains(n))
            .ok_or("timeout must be 1..=600000 milliseconds")?,
    };
    Ok(Duration::from_millis(millis))
}

/// Git options of the entered checkout (T20). The transition engine checks them against the verified
/// repository and current settings; when it cannot, the command does not start.
fn scoped_git(session: &crate::Session, root: &Workspace, cmd: &mut Command) -> Result<()> {
    let Some((checkout, options)) = session.active_scoped_git()? else {
        return Ok(());
    };
    let checkout = checkout.canonicalize().map_err(io_error)?;
    if !inside(&root.canonical, &checkout) {
        return Ok(());
    }
    worktree::apply_scoped_git_config(cmd, &checkout, &options).map(|_| ())
}

fn build(root: &Workspace, name: &str, input: &Value) -> Result<(Command, Duration)> {
    let duration = timeout(input)?;
    let cmd = if name == "Exec" {
        direct(root, input)?
    } else {
        if input.get("request_admin").is_some() {
            return Err("Administrator requests require a separate Coordinator approval".into());
        }
        shell_command(root, name, input["command"].as_str().ok_or("expected command string")?)?
    };
    Ok((cmd, duration))
}

pub(crate) fn run(
    session: &crate::Session,
    name: &str,
    input: &Value,
    ui: &dyn crate::Ui,
    launched: &mut Option<String>,
) -> Result<String> {
    let background = background::requested(input)?;
    let monitor = name == "Monitor";
    let root = session.workspace(&session.root)?;
    let (mut cmd, duration) = build(&root, if monitor { "Bash" } else { name }, input)?;
    scoped_git(session, &root, &mut cmd)?;
    if !background {
        return one_shot(cmd, None, Instant::now() + duration, &session.cancel)
            .map(|streams| redact::output(&combine(streams)))
            .map_err(|e| redact::output(&e));
    }
    if !ui.interactive() {
        return Err("Background commands require an interactive owner".into());
    }
    let limit = if monitor {
        Some(Duration::from_secs(1800))
    } else {
        (!input["timeout"].is_null()).then_some(duration)
    };
    let id = session.jobs.launch(
        cmd,
        name,
        (input, limit),
        &session.cancel,
        (session.history.lease.clone(), session.worktree_lease()),
        ui.job_notice(),
    )?;
    if monitor {
        let receipt=format!("Monitor task started with ID: {id} (30 minute limit). Bounded stdout notifications arrive on subsequent requests. Use TaskStop to end monitoring or TaskOutput for tails. No disk spool. Do not repeat.");
        *launched = Some(id);
        return Ok(receipt);
    }
    let receipt=format!("Background job {id} started; {}. Ends when the chat closes or host restarts. Not a completion result. Use TaskOutput or TaskStop with task_id {id}. User controls: /jobs {id} or /jobs stop {id}. Do not repeat.",background::deadline(limit));
    *launched = Some(id);
    Ok(receipt)
}

pub(super) fn combine((stdout, stderr): (String, String)) -> String {
    let separator = if stdout.is_empty() || stderr.is_empty() {
        ""
    } else {
        "\n"
    };
    format!("{stdout}{separator}{stderr}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::locate::verified_drive;
    use crate::{Provider, Session, Ui};

    fn prepare(root: &Path, input: &Value) -> Result<Value> {
        resolved(&root_path(root)?, input)
    }

    #[test]
    fn cmd_keeps_the_workspace_across_all_three_tools() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("two words");
        std::fs::create_dir(&root).unwrap();
        let input = prepare(&root, &json!({"executable":"cmd","args":["/c","cd"],"timeout":30000})).unwrap();
        assert!(!input["executable"].as_str().unwrap().starts_with(r"\\?\"));
        for (tool, request) in [
            ("Exec", input),
            ("Bash", json!({"command":"cmd //c cd"})),
            ("PowerShell", json!({"command":"cmd /c cd"})),
        ] {
            let (cmd, duration) = build(&root_path(&root).unwrap(), tool, &request).unwrap();
            let output = combine(one_shot(cmd, None, Instant::now() + duration, &AtomicBool::new(false)).unwrap());
            assert_eq!(
                Path::new(output.trim()).canonicalize().unwrap(),
                root.canonicalize().unwrap(),
                "{tool}: {output}"
            );
        }
        assert_eq!(
            verified_drive(&root, &root.canonicalize().unwrap()),
            Some(root.as_path())
        );
        assert!(verified_drive(&root, &temp.path().canonicalize().unwrap()).is_none());
        for unsupported in [
            PathBuf::from(r"\\?\UNC\server\share"),
            PathBuf::from(format!(r"\\?\C:\{}", "x".repeat(256))),
        ] {
            let unsupported = Workspace {
                canonical: unsupported,
                ..Workspace::default()
            };
            assert!(command(&unsupported, Path::new(r"C:\Windows\System32\CMD.EXE"))
                .unwrap_err()
                .contains("drive path"));
        }
    }

    #[test]
    fn direct_arguments_and_approval_match_the_hook_snapshot() {
        #[derive(Default)]
        struct Review(Option<Value>, bool);
        impl Ui for Review {
            fn approve(&mut self, name: &str, input: &Value) -> bool {
                assert_eq!(name, "Exec");
                self.0 = Some(input.clone());
                self.1
            }
            fn delta(&mut self, _: &str) -> Result<()> {
                unreachable!()
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let mut s = Session::open(
            root,
            &path,
            false,
            Provider::new("chatgpt", "codexplan", None).unwrap(),
            Default::default(),
        )
        .unwrap();
        let mut ui = Review::default();
        let args = json!([
            "rev-parse",
            "--sq-quote",
            "two words",
            "",
            "a&b",
            "$HOME",
            "a\"b",
            "x y\\"
        ]);
        let input = json!({"executable":"git","args":args});
        let config = |matcher: &str| json!({"hooks":{"PreToolUse":[{"matcher":matcher,"hooks":[{"type":"command","command":"cat > observed.json"}]}]}});
        s.extensions = Extensions::open(root, &config("Bash"), &s.cancel).unwrap();
        assert!(!s.visible(&schema()));
        assert!(s.call("Exec", &input, "hidden", &mut ui, false).is_err());
        assert!(ui.0.is_none());
        s.extensions = Extensions::open(root, &config("Bash|PowerShell|Exec"), &s.cancel).unwrap();
        assert!(s.visible(&schema()));
        assert!(s
            .call("Exec", &input, "deny", &mut ui, false)
            .unwrap_err()
            .contains("User rejected"));
        ui.1 = true;
        let output = s.call("Exec", &input, "allow", &mut ui, false).unwrap();
        assert_eq!(
            output
                .as_str()
                .unwrap()
                .strip_prefix(&format!(
                    "Executable: {}\n",
                    ui.0.as_ref().unwrap()["executable"].as_str().unwrap()
                ))
                .unwrap()
                .trim(),
            r#"'two words' '' 'a&b' '$HOME' 'a"b' 'x y\'"#
        );
        let hook: Value = serde_json::from_slice(&std::fs::read(root.join("observed.json")).unwrap()).unwrap();
        assert_eq!(hook["tool_input"], ui.0.take().unwrap());
        assert_eq!(hook["tool_input"]["args"], args);
        assert!(Path::new(hook["tool_input"]["executable"].as_str().unwrap()).is_absolute());
        s.policy = crate::permissions::Policy::parse(&json!({"permissions":{"deny":["PowerShell"],"allow":["Exec"]}}))
            .unwrap();
        assert!(!s.visible(&schema()));
        s.extensions = Extensions::open(root,&json!({"hooks":{"PermissionDenied":[{"matcher":"Exec","hooks":[{"type":"command","command":"cat > denied.json"}]}]}}),&s.cancel).unwrap();
        let reason = s.call("Exec", &input, "policy", &mut ui, false).unwrap_err();
        assert!(reason.contains("policy"));
        let denied: Value = serde_json::from_slice(&std::fs::read(root.join("denied.json")).unwrap()).unwrap();
        assert_eq!(denied["reason"], reason);
        assert!(ui.0.is_none());
        assert!(prepare(root, &json!({"executable":"git","args":[],"timeout":600001})).is_err());
        for bad in [json!([1]), json!(["a\u{0}b"]), json!("script")] {
            assert!(prepare(root, &json!({"executable":"git","args":bad})).is_err());
        }
        assert!(prepare(root, &json!({"executable":"git","args":[],"request_admin":true})).is_err());
    }
}
