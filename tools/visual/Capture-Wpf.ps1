# Visual parity, WPF side (CI): runs `Reframe.Shell.exe --diag-capture --diag-fixture` once per visual fixture
# (tools/visual/fixtures) into one folder: "empty" without a host (main-empty, quota, quota-panel, about, settings-*), then "sessions" (main-sessions, grid-2x2, sidebar,
# sidebar-row-*, sidebar-search), "hidden" (takeover, hidden-threads, hidden-threads-component), "history" (history-selection,
# history-model-editor, history-results), "wsl" (sidebar-wsl, sidebar-row-wsl-*) and "tabs" (group, group-frame, collapsed, dock-strip, zoomed, tabs) against one Rust PTY host that runs the fixtures' open
# sessions with demo-claude (Start-CaptureHost.ps1). Each run saves its PNGs and adds itself to capture.json. The host
# is ended afterwards.
param(
    [Parameter(Mandatory)] [string] $Shell,
    [Parameter(Mandatory)] [string] $HostBin,
    [Parameter(Mandatory)] [string] $Out,
    [Parameter(Mandatory)] [string] $Scratch
)
$ErrorActionPreference = 'Stop'
$Shell = (Resolve-Path $Shell).Path
$HostBin = (Resolve-Path $HostBin).Path
New-Item -ItemType Directory -Force $Out, $Scratch | Out-Null
$Out = (Resolve-Path $Out).Path
$fixtures = Join-Path $PSScriptRoot 'fixtures'
$captureErrors = Join-Path $Out 'capture-error.txt'
# Saved by the worktree dialog checks (WorktreeCapture.cs); without them those checks did not run.
$required = 'agent-worktree-exit-dirty', 'agent-worktree-exit-clean', 'agent-worktree-exit-unsafe', 'agent-ide-picker' |
    ForEach-Object { Join-Path $Out "$_.png" }
# An earlier run's error or images would pass for this run's. They are evidence, so they are not deleted here.
$stale = @(@($captureErrors) + $required | Where-Object { Test-Path $_ })
if ($stale) { throw "$Out holds an earlier run's output ($(($stale | Split-Path -Leaf) -join ', ')): pass a new, empty -Out folder" }

function Invoke-Capture([string[]] $arguments) {
    $p = Start-Process -FilePath $Shell -ArgumentList $arguments -PassThru
    if (-not $p.WaitForExit(180000)) {
        Stop-Process -Id $p.Id -Force
        throw "the shell did not finish its captures: $arguments"
    }
    Write-Host "shell exited $($p.ExitCode): $arguments"
    # A crash (an unhandled exception: 0xE0434352) leaves states out silently otherwise.
    if ($p.ExitCode -ne 0) {
        $errors = Join-Path $Out 'capture-error.txt'
        if (Test-Path $errors) { Get-Content $errors }
        throw "the shell failed ($($p.ExitCode)) on: $arguments"
    }
}

function Fixture([string] $name) { "`"$(Join-Path $fixtures "$name.json")`"" }

Invoke-Capture @('--profile', "`"$(Join-Path $Scratch 'empty')`"", '--diag-capture', "`"$Out`"", '--diag-fixture', (Fixture 'empty'))
# WPF only: the Overview pane from its fixture's answers (overview, overview-indexing), without a host.
Invoke-Capture @('--profile', "`"$(Join-Path $Scratch 'overview')`"", '--diag-capture', "`"$Out`"", '--diag-fixture', (Fixture 'overview'))

# The sessions the fixtures host (their tiles show terminals), by session id, with the name demo-claude draws and the project folder.
$open = foreach ($name in 'sessions', 'tabs') {
    $fixture = Get-Content (Join-Path $fixtures "$name.json") -Raw | ConvertFrom-Json
    foreach ($id in $fixture.hosted) {
        $s = $fixture.sessions | Where-Object { $_.id -eq $id }
        "$($s.id)=$($s.name)=$($s.project)"
    }
}
$profileDir = Join-Path $Scratch 'sessions'
$hostPid = (& (Join-Path $PSScriptRoot 'Start-CaptureHost.ps1') -HostBin $HostBin -ProfileDir $profileDir `
    -Sessions $open -ClaudeHome (Join-Path $Scratch 'claude-home') | Select-Object -Last 1)
Write-Host "host pid $hostPid"
try {
    foreach ($name in 'sessions', 'hidden', 'history', 'wsl', 'tabs') {
        Invoke-Capture @('--profile', "`"$profileDir`"", '--take-over', '--diag-capture', "`"$Out`"", '--diag-fixture', (Fixture $name))
    }
} finally {
    & taskkill /PID $hostPid /T /F | Out-Null
}
Get-ChildItem $Out | ForEach-Object { Write-Host "  $($_.Name) $($_.Length)" }
Get-Content (Join-Path $Out 'capture.json')
# The shell records a failed state or check here and still exits 0.
if (Test-Path $captureErrors) {
    Get-Content $captureErrors
    throw 'a capture or its check failed (capture-error.txt)'
}
$missing = @($required | Where-Object { -not (Test-Path $_) })
if ($missing) { throw "the worktree dialog checks did not run: missing $(($missing | Split-Path -Leaf) -join ', ')" }
