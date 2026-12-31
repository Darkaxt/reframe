# Build only in a fresh Windows CI export, after production artifacts have been uploaded.
# No fixture flag, code or provider endpoint in either shipped binary.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or !$env:RUNNER_TEMP) { throw 'CI only' }
$copy = Join-Path $env:RUNNER_TEMP "offline-interviews-$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $copy | Out-Null
git -C $PSScriptRoot/.. archive --format=tar --output="$copy/src.tar" HEAD
if ($LASTEXITCODE) { throw 'Cannot export audited revision' }
tar -xf "$copy/src.tar" -C $copy
if ($LASTEXITCODE) { throw 'Cannot unpack audited revision' }
Set-Location "$copy/rust"
function Replace-Body($path, $start, $end, $body) {
    $text = [IO.File]::ReadAllText((Resolve-Path $path).Path)
    $a = $text.IndexOf($start, [StringComparison]::Ordinal)
    if ($a -lt 0) { throw "Missing fixture start: $start" }
    $b = $text.IndexOf($end, $a, [StringComparison]::Ordinal)
    if ($b -lt 0) { throw "Missing fixture end: $end" }
    [IO.File]::WriteAllText((Resolve-Path $path).Path, $text.Substring(0,$a) + $body + "`n" + $text.Substring($b))
}
$provider = 'reframe-agent/src/provider.rs'
Replace-Body $provider '        self.query_with_limit(request, ui, Duration::from_secs(600))' '    }' '        offline::answer(request, ui)'
Replace-Body $provider '        let login = crate::oauth::credentials()?;' '    fn dispatch(' @'
        let _seat = admit(&offline::allowance())?;
        if request["messages"][0]["content"].as_str().is_some_and(|text|text.contains("fixture cancel")) {
            let deadline = std::time::Instant::now()+Duration::from_secs(60);
            while !cancelled() && std::time::Instant::now()<deadline {std::thread::park_timeout(Duration::from_millis(100));}
            return Err("Fixture review ended".into());
        }
        offline::review(request)
    }
'@
Copy-Item "$copy/maintenance/offline-interviews.rs" reframe-agent/src/offline.rs
Add-Content $provider "`n#[path = `"offline.rs`"] mod offline;"
# Synthetic quota source only. Keep the actual owner, catalog, locks and ledger checks.
Replace-Body 'reframe-host/src/audit/admission.rs' '    let mut quota = || {' '    admit_plan_with(' @'
    let mut quota = || Ok(serde_json::json!({"providers":[{"id":"codex","state":"available","windows":[
        {"status":"current","windowMinutes":300,"remainingPercent":90},
        {"status":"current","windowMinutes":10080,"remainingPercent":90}]}]}));
'@
# Synthetic MCP resources (#386). Both executables are also their own fixture servers. Only a workspace marked for the
# fixture has its fixed operations decided without a window; the attended checks before each approval stay as they are.
Copy-Item "$copy/maintenance/offline-resources.rs" reframe-agent/src/resource_fixture.rs
Add-Content 'reframe-agent/src/lib.rs' "`nmod resource_fixture;"
Replace-Body 'reframe-agent/src/preview.rs' '    crate::files::resource_image::worker();' '    if std::env::args_os()' @'
    crate::resource_fixture::serve();
    crate::files::resource_image::worker();
'@
Replace-Body 'reframe-agent/src/startup.rs' '            if !ui.approve(title, &view) {' '                return Err("Extension configuration not approved"' @'
            if !crate::resource_fixture::approve(&self.root, title, &view, ui) {
'@
Replace-Body 'reframe-agent/src/approval.rs' '                (!ui.approve(name, view.as_ref().unwrap_or(input)))' '            }' @'
                (!crate::resource_fixture::approve(&self.root, name, view.as_ref().unwrap_or(input), ui))
                    .then_some("User rejected tool use")
'@
cargo build --locked -p reframe-host -p reframe-agent
if ($LASTEXITCODE) { throw 'Offline fixture build failed' }
$dest = New-Item -ItemType Directory -Path "$env:RUNNER_TEMP/interview-fixture"
Copy-Item target/debug/reframe-host.exe,target/debug/reframe-agent.exe,"$copy/maintenance/New-ResourceFixture.ps1" $dest
