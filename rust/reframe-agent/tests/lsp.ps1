# Synthetic stdio peer for the Windows LSP integration tests. No network or provider.
param([Parameter(Mandatory=$true)][string]$Trace, [string]$Mode = 'normal')
$ErrorActionPreference = 'Stop'
# Leave startup milestones even if the first frame never reaches the JSON trace.
$startup = "$Trace.startup"
[IO.File]::WriteAllText($startup, 'entered')
$reader = [Console]::OpenStandardInput()
$writer = [Console]::OpenStandardOutput()
$utf8 = New-Object Text.UTF8Encoding($false, $true)
function Record($event) {
    [IO.File]::AppendAllText($Trace, ((@{ pid=$PID; event=$event } | ConvertTo-Json -Compress -Depth 24) + "`n"), $utf8)
}
function Send-Frame($body) {
    $body.jsonrpc = '2.0'
    $bytes = $utf8.GetBytes(($body | ConvertTo-Json -Compress -Depth 24))
    $prefix = $utf8.GetBytes("Content-Length: $($bytes.Length)`r`n`r`n")
    $writer.Write($prefix,0,$prefix.Length)
    $writer.Write($bytes,0,$bytes.Length)
    $writer.Flush()
}
function Receive-Frame {
    if ($startup) { [IO.File]::AppendAllText($startup, ' reading') }
    $header = ''
    while (!$header.EndsWith("`r`n`r`n")) {
        $b = $reader.ReadByte()
        if ($b -lt 0) { exit 0 }
        $header += [char]$b
        if ($header.Length -gt 1024) { throw 'header' }
    }
    if ($header -notmatch 'Content-Length: (\d+)') { throw 'length' }
    if ($startup) { [IO.File]::AppendAllText($startup, " length=$($Matches[1])") }
    $bytes = New-Object byte[] ([int]$Matches[1])
    for ($i=0; $i -lt $bytes.Length;) {
        $n = $reader.Read($bytes,$i,$bytes.Length-$i)
        if (!$n) { throw 'short frame' }
        $i += $n
    }
    if ($startup) { [IO.File]::AppendAllText($startup, ' payload'); $script:startup = $null }
    $message = $utf8.GetString($bytes) | ConvertFrom-Json
    Record $message
    return $message
}
$pos = @{line=1; character=2}
$range = @{start=$pos; end=@{line=1;character=7}}
$held = $null
$changed = $false
$first = $null
$late = $null
function Publish($uri, $text, $version) {
    $params = @{uri=$uri;diagnostics=@(@{range=$range;message=$text;severity=2;source='unit';code='W42'})}
    if ($version) { $params.version = $version }
    Send-Frame @{method='textDocument/publishDiagnostics';params=$params}
}
# CreateProcess with inherited handles: the descendant keeps this process's pipes open.
function Start-PipeHolder {
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = (Get-Process -Id $PID).Path
    $info.Arguments = '-NoProfile -Command "Start-Sleep -Seconds 60"'
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $child = [Diagnostics.Process]::Start($info)
    Record @{ method = 'fixture/descendant'; childPid = $child.Id }
}
:loop while ($true) {
    $m = Receive-Frame
    $p = $m.params
    $reply = @{id=$m.id;result=$null}
    switch ($m.method) {
        'initialize' {
            if ($Mode -eq 'crash') { exit 11 }
            if ($Mode -eq 'mute') { continue loop }
            Send-Frame @{id='config';method='workspace/configuration';params=@{items=@(@{section='a'},@{section='b'})}}
            $config = Receive-Frame
            if ($config.id -ne 'config' -or $config.result.Count -ne 2 -or $null -ne $config.result[1]) { throw 'configuration response' }
            $reply.result = @{capabilities=@{positionEncoding='utf-16';textDocumentSync=1;hoverProvider=$true}}
        }
        'initialized' {
            if ($Mode -eq 'blocked') {
                $self = (Get-Process -Id $PID).Path
                $child = Start-Process -FilePath $self -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden
                Record @{ method = 'fixture/descendant'; childPid = $child.Id }
                [Threading.Thread]::Sleep(-1)
            }
            continue loop
        }
        'textDocument/didOpen' {
            $uri = $p.textDocument.uri
            if ($null -eq $first) { $first = $uri }
            $location = @{uri=$uri;range=$range}
            $item = @{name='Orbit';kind=12;uri=$uri;range=$range;selectionRange=$range;data=@{key=42}}
            Send-Frame @{method='textDocument/publishDiagnostics';params=@{uri=$uri;version=1;diagnostics=@(@{range=$range;message='Fixture issue';severity=2;source='unit';code='W42'})}}
            continue loop
        }
        'textDocument/didChange' {
            if ($Mode -eq 'holdcalls') { $item.data.key = 43 }
            if ($Mode -eq 'late') { Publish $p.textDocument.uri 'New issue' $p.textDocument.version }
            if ($null -ne $held) { Send-Frame @{id=$held;result=@{contents='stale'}}; $held=$null }
            continue loop
        }
        'textDocument/didClose' {
            if ($Mode -eq 'stubborn') { continue loop }
            if ($null -ne $late) { Send-Frame @{id=$late;result=@{contents='other file'}}; $late=$null }
            if ($null -ne $held) { Send-Frame @{id=$held;result=@{contents='stale'}}; $held=$null }
            continue loop
        }
        'textDocument/didSave' { continue loop }
        'textDocument/definition' { $reply.result = @{targetUri=$uri;targetRange=$range;targetSelectionRange=$range} }
        'textDocument/implementation' { $reply.result = $location }
        'textDocument/references' { $reply.result = @($location,@{uri='file:///z:/outside/denied.rs';range=$range}) }
        'textDocument/hover' {
            if ($Mode -eq 'late') { Publish $first 'Old issue' }
            if ($Mode -eq 'orphan') {
                Start-PipeHolder
                $reply.result = @{contents='last words'}
                Send-Frame $reply
                Start-Sleep -Milliseconds 700
                exit 12
            }
            if ($Mode -eq 'stubborn') { Start-PipeHolder; continue loop }
            if ($Mode -eq 'stall' -and !$changed) {
                if ($null -eq $held) { $held=$m.id; continue loop }
                # Read nothing until released, so a large change fills the pipe and blocks.
                $late=$m.id
                $changed=$true
                while (!(Test-Path -LiteralPath "$Trace.release")) { Start-Sleep -Milliseconds 20 }
                continue loop
            }
            if ($Mode -eq 'hold' -and !$changed) { $held=$m.id; $changed=$true; continue loop }
            if ($Mode -eq 'modified' -and !$changed) {
                $changed=$true
                Send-Frame @{id=$m.id;error=@{code=-32801;message='modified'}}
                continue loop
            }
            $reply.result = @{contents=@{kind='plaintext';value='fresh Orbit'};range=$range}
        }
        'textDocument/documentSymbol' { $reply.result = @($item) }
        'workspace/symbol' { $reply.result = @(@{name='Orbit';kind=12;location=$location}) }
        'textDocument/prepareCallHierarchy' {
            if ($Mode -eq 'noitem') { break }
            $reply.result = @($item)
        }
        'callHierarchy/incomingCalls' {
            if ($Mode -eq 'nocalls') { break }
            if ($Mode -eq 'holdcalls' -and $p.item.data.key -ne $item.data.key) { throw 'stale hierarchy data' }
            if ($Mode -eq 'holdcalls' -and !$changed) { $held=$m.id; $changed=$true; continue loop }
            $reply.result = @(@{from=$item;fromRanges=@($range)})
        }
        'callHierarchy/outgoingCalls' {
            if ($Mode -eq 'nocalls') { break }
            $reply.result = @(@{to=$item;fromRanges=@($range)})
        }
        'shutdown' {
            if ($Mode -eq 'stubborn') { [Threading.Thread]::Sleep(-1) }
            $reply.result=$null
        }
        'exit' { exit 0 }
        default { if ($null -eq $m.id) { continue loop }; throw 'unexpected method' }
    }
    Send-Frame $reply
}
