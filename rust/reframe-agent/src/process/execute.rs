//! Bash and PowerShell follow Twigpine/OpenClaude @ 2fb88b8. Exec is a Reframe extension.
use super::*;

pub(crate) fn schema() -> Value {
    json!({"name":"Exec","description":"Run an .exe directly in the workspace with explicit approval. Supply a bare PATH name or absolute .exe and literal string arguments ([] for none). No shell quoting, expansion, pipes or redirection. Use Bash or PowerShell for shell syntax. Respect required launchers and gates.",
        "input_schema":{"type":"object","properties":{"executable":{"type":"string"},"args":{"type":"array","items":{"type":"string"}}},"required":["executable","args"],"additionalProperties":false}})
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
pub(crate) fn prepare(root: &Path, input: &Value) -> Result<Value> {
    let fields = input
        .as_object()
        .filter(|o| o.len() == 2)
        .ok_or("Exec expects only executable and args")?;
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
    let exe = resolve(&root_path(root)?, name)?;
    let mut resolved = input.clone();
    resolved["executable"] = json!(exe.to_str().ok_or("Executable path cannot be displayed exactly")?);
    Ok(resolved)
}

fn direct(root: &Path, input: &Value) -> Result<Command> {
    let exe = Path::new(input["executable"].as_str().ok_or("Missing executable")?);
    if !exe.is_absolute() || exe.extension().is_none_or(|ext| !ext.eq_ignore_ascii_case("exe")) {
        return Err("Expected a resolved .exe".into());
    }
    let mut cmd = command(root, exe);
    for arg in input["args"].as_array().ok_or("Missing arguments")? {
        cmd.arg(arg.as_str().ok_or("Expected string argument")?);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    Ok(cmd)
}

pub(crate) fn run(root: &Path, name: &str, input: &Value, cancel: &AtomicBool) -> Result<String> {
    let root = root_path(root)?;
    if input.get("run_in_background").is_some_and(|v| v != false) {
        return Err("background execution is unsupported".into());
    }
    if input.get("request_admin").is_some() {
        return Err("Administrator requests require a separate Coordinator approval".into());
    }
    let millis = match input.get("timeout") {
        None => 120_000,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=600_000).contains(n))
            .ok_or("timeout must be 1..=600000 milliseconds")?,
    };
    let cmd = if name == "Exec" {
        direct(&root, input)?
    } else {
        shell_command(&root, name, input["command"].as_str().ok_or("expected command string")?)?
    };
    let (stdout, stderr) = one_shot(cmd, None, Instant::now() + Duration::from_millis(millis), cancel)?;
    let separator = if stdout.is_empty() || stderr.is_empty() {
        ""
    } else {
        "\n"
    };
    Ok(format!("{stdout}{separator}{stderr}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Provider, Session, Ui};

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
            output.as_str().unwrap().trim(),
            r#"'two words' '' 'a&b' '$HOME' 'a"b' 'x y\'"#
        );
        let hook: Value = serde_json::from_slice(&std::fs::read(root.join("observed.json")).unwrap()).unwrap();
        assert_eq!(hook["tool_input"], ui.0.take().unwrap());
        assert_eq!(hook["tool_input"]["args"], args);
        assert!(Path::new(hook["tool_input"]["executable"].as_str().unwrap()).is_absolute());
        s.policy = crate::permissions::Policy::parse(&json!({"permissions":{"deny":["PowerShell"],"allow":["Exec"]}}))
            .unwrap();
        assert!(!s.visible(&schema()));
        assert!(s.call("Exec", &input, "policy", &mut ui, false).is_err());
        for bad in [json!([1]), json!(["a\u{0}b"]), json!("script")] {
            assert!(prepare(root, &json!({"executable":"git","args":bad})).is_err());
        }
        assert!(prepare(root, &json!({"executable":"git","args":[],"request_admin":true})).is_err());
    }
}
