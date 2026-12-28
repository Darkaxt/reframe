#Requires -Version 7.4
# Maintenance stop for the exact idle app recorded by the controlled launcher.
# -KeepSessions (hot swap): the app quits while its sessions keep running in its PTY host (reframe-ptyhost.exe, a
# process of its own that the next launch attaches to); neither the sessions nor the host are waited for or stopped.
param([Parameter(Mandatory)][string]$ActivePath,[switch]$KeepSessions)
Set-StrictMode -Version Latest
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot 'release-files.ps1')
$active=Get-Content -LiteralPath $ActivePath -Raw|ConvertFrom-Json
if($active.PSObject.Properties.Name -notcontains 'quitCommand' -or $active.quitCommand -cne '--quit'){throw 'This installed release does not support managed quit.'}
Assert-Hash $active.executable $active.executableSha256
$launch=Get-Content -LiteralPath (Join-Path $active.runtime 'last-launch.json') -Raw|ConvertFrom-Json
if($launch.executable -cne $active.executable -or $launch.executableSha256 -cne $active.executableSha256){throw 'Launch provenance differs'}
$primary=Get-Process -Id $launch.pid -ErrorAction SilentlyContinue
if(-not $primary){return}
if($primary.Path -cne $active.executable -or $primary.StartTime.ToUniversalTime().Ticks -ne ([datetime]$launch.startTime).ToUniversalTime().Ticks){throw 'Recorded process identity differs'}
$statePath=Join-Path $active.profile 'state.json'
$state=Get-Content -LiteralPath $statePath -Raw|ConvertFrom-Json
if(-not $KeepSessions -and @($state.sessions.PSObject.Properties|Where-Object {$_.Value.lifecycle -ne 'ended'}).Count){throw 'End active sessions before a maintenance stop.'}
$processes=@(Get-CimInstance Win32_Process)
# Only Claude work coupled to this installation blocks the stop (see Get-ReframeClients); the app's own
# processes are handled below, and a Claude CLI installed and launched elsewhere may keep running.
$coupled=@(Get-ReframeClients (Split-Path -Parent ([IO.Path]::GetFullPath($ActivePath)))|Where-Object {$_.ExecutablePath -cne $active.executable})
if(-not $KeepSessions -and $coupled.Count){throw "Claude work remains; preserve it: $($coupled|ConvertTo-Json -Compress)"}
$owned=@($primary);$ids=@($primary.Id);$hosts=@();$helpers=@();$helperIds=@();$wakeIds=@();$wakeRows=@{}
$system=[Environment]::SystemDirectory
$primaryRow=$processes|Where-Object {$_.ProcessId -eq $primary.Id}|Select-Object -First 1
# A sampled row's process, if it still runs: a live process with that id but another start time reused the id after the
# sampled one exited, so it is not adopted (an exited helper needs no wait).
function Get-Microseconds([datetime]$at){$t=$at.ToUniversalTime().Ticks;$t-($t%10L)}
function Get-SampledHandle($row){
 $h=Get-Process -Id $row.ProcessId -ErrorAction SilentlyContinue
 if(-not $h -or -not $row.CreationDate){return}
 try{$started=$h.StartTime}catch{return}
 if($started -and (Get-Microseconds $started) -eq (Get-Microseconds $row.CreationDate)){$h}
}
# A row without a path is of a process that was ending (or starting) while the list was made. True once it is gone; what it
# started itself is still looked at.
function Test-Ended($row){
 $h=Get-Process -Id $row.ProcessId -ErrorAction SilentlyContinue
 if(-not $h){return $true}
 try{
  if($row.CreationDate -and (Get-Microseconds $h.StartTime) -ne (Get-Microseconds $row.CreationDate)){return $true}
  return $h.WaitForExit(5000)
 }catch{return $false}
}
function Stop-Unknown($child){$parent=$processes|Where-Object {$_.ProcessId -eq $child.ParentProcessId}|Select-Object -First 1;throw "Unknown owned child $($child.Name) $($child.ProcessId) at $($child.ExecutablePath), started by $(if($parent){$parent.Name}else{'?'}) $($child.ParentProcessId); inspect its lifecycle first."}
do {
 $children=@($processes|Where-Object {$_.ParentProcessId -in $ids -and $_.ProcessId -notin $ids -and $_.ProcessId -notin $hosts})
 foreach($child in $children){
  if(-not $child.ExecutablePath -and (Test-Ended $child)){$ids+=$child.ProcessId;continue}
  # A child of the wake-up check (below) may only be its console host: the system conhost.exe Windows starts for a console
  # program, even a windowless one, started after it (an older one holds a reused parent id). Any other child is refused,
  # before the exemptions below.
  if($child.ParentProcessId -in $wakeIds){
   $wake=$wakeRows[[int]$child.ParentProcessId]
   if($child.Name -ieq 'conhost.exe' -and $child.ExecutablePath -ieq (Join-Path $system 'conhost.exe') -and $child.CreationDate -and $child.CreationDate -ge $wake.CreationDate){$h=Get-SampledHandle $child;if($h){$helpers+=$h};$ids+=$child.ProcessId;continue}
   Stop-Unknown $child
  }
  # The PTY host outlives the app by design (with its sessions, if any; without, it exits by itself).
  if($child.Name -ieq 'reframe-ptyhost.exe' -or $child.Name -ieq 'reframe-host.exe'){$hosts+=[int]$child.ProcessId;continue}
  # The app's model lookup (agy models, hidden, at most a minute), its proxy sign-in check (claude-code-proxy.exe codex
  # auth status, at most 20 s) and their children: they end by themselves, and are waited for below.
  # Its wake-up task check (ShellController.Tasks Schtasks: the system schtasks.exe, started by the app itself, on its
  # own "Reframe wake-up <12 hex>" task only (ScheduledTasks.WakeTaskName), at most 10 s, started after the app) is
  # waited for too. It is no parent to trust: see its children above.
  if($child.Name -ieq 'schtasks.exe' -and $child.ParentProcessId -eq $primary.Id -and $primaryRow -and $primaryRow.CreationDate -and $child.CreationDate -and $child.CreationDate -ge $primaryRow.CreationDate -and $child.ExecutablePath -ieq (Join-Path $system 'schtasks.exe') -and $child.CommandLine -cmatch '^\S*(?i:schtasks(\.exe)?)"?\s+/(Query|Delete|Create)\s+/TN\s+"Reframe wake-up [0-9a-f]{12}"(\s|$)'){$h=Get-SampledHandle $child;if($h){$helpers+=$h};$wakeIds+=$child.ProcessId;$wakeRows[[int]$child.ProcessId]=$child;$ids+=$child.ProcessId;continue}
  if($child.Name -ieq 'agy.exe' -or $child.Name -ieq 'claude-code-proxy.exe' -or $child.ParentProcessId -in $helperIds){$h=Get-Process -Id $child.ProcessId -ErrorAction SilentlyContinue;if($h){$helpers+=$h};$helperIds+=$child.ProcessId;$ids+=$child.ProcessId;continue}
  if($child.ExecutablePath -cne $active.executable){Stop-Unknown $child}
  $handle=Get-Process -Id $child.ProcessId -ErrorAction SilentlyContinue
  if($handle){if($handle.Path -cne $active.executable -or $handle.StartTime.ToUniversalTime().Ticks -lt $primary.StartTime.ToUniversalTime().Ticks){throw 'Child identity differs'};$owned+=$handle}
  $ids+=$child.ProcessId
 }
}while($children.Count)
$saved=@{}
try {
 foreach($key in @('REFRAME_USER_DATA','TEMP','TMP')){$saved[$key]=[Environment]::GetEnvironmentVariable($key,'Process')}
 $env:REFRAME_USER_DATA=$active.profile;$env:TEMP=$active.runtime;$env:TMP=$active.runtime
 $command=Start-Process -FilePath $active.executable -ArgumentList '--quit' -WorkingDirectory $active.workingDirectory -WindowStyle Hidden -PassThru
 $command.WaitForExit()
 if($command.ExitCode -ne 0){throw "Quit command failed: $($command.ExitCode)"}
 foreach($process in $owned){$process.WaitForExit()}
 foreach($process in $helpers){if(-not $process.WaitForExit(60000)){throw "The app's helper $($process.ProcessName) $($process.Id) did not end"}}
 Write-AtomicJson (Join-Path $active.runtime 'last-stop.json') @{at=[datetime]::UtcNow.ToString('o');status='owned_processes_exited';sessionsKept=[bool]$KeepSessions;ptyHosts=$hosts;executable=$active.executable;sha256=$active.executableSha256;profile=$active.profile;identities=@($owned|ForEach-Object {@{pid=$_.Id;startTime=$_.StartTime.ToUniversalTime().ToString('o')}})}
}finally{
 foreach($key in $saved.Keys){if($null -eq $saved[$key]){[Environment]::SetEnvironmentVariable($key,[NullString]::Value,'Process')}else{[Environment]::SetEnvironmentVariable($key,$saved[$key],'Process')}}
}
