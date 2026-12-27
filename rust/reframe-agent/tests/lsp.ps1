# Synthetic stdio peer for the Windows LSP integration tests. No network or provider.
param([Parameter(Mandatory=$true)][string]$Trace, [string]$Mode = 'normal')
$ErrorActionPreference = 'Stop'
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
    $header = ''
    while (!$header.EndsWith("`r`n`r`n")) {
        $b = $reader.ReadByte()
        if ($b -lt 0) { exit 0 }
        $header += [char]$b
        if ($header.Length -gt 1024) { throw 'header' }
    }
    if ($header -notmatch 'Content-Length: (\d+)') { throw 'length' }
    $bytes = New-Object byte[] ([int]$Matches[1])
    for ($i=0; $i -lt $bytes.Length;) {
        $n = $reader.Read($bytes,$i,$bytes.Length-$i)
        if (!$n) { throw 'short frame' }
        $i += $n
    }
    $message = $utf8.GetString($bytes) | ConvertFrom-Json
    Record $message
    return $message
}
$pos = @{line=1; character=2}
$range = @{start=$pos; end=@{line=1;character=7}}
$held = $null
$changed = $false
:loop while ($true) {
    $m = Receive-Frame
    $p = $m.params
    $reply = @{id=$m.id;result=$null}
    switch ($m.method) {
        'initialize' {
            if ($Mode -eq 'crash') { exit 11 }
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
            $location = @{uri=$uri;range=$range}
            $item = @{name='Orbit';kind=12;uri=$uri;range=$range;selectionRange=$range;data=@{key=42}}
            Send-Frame @{method='textDocument/publishDiagnostics';params=@{uri=$uri;version=1;diagnostics=@(@{range=$range;message='Fixture issue';severity=2;source='unit';code='W42'})}}
            continue loop
        }
        'textDocument/didChange' {
            if ($null -ne $held) { Send-Frame @{id=$held;result=@{contents='stale'}}; $held=$null }
            continue loop
        }
        'textDocument/didClose' {
            if ($null -ne $held) { Send-Frame @{id=$held;result=@{contents='stale'}}; $held=$null }
            continue loop
        }
        'textDocument/didSave' { continue loop }
        'textDocument/definition' { $reply.result = @{targetUri=$uri;targetRange=$range;targetSelectionRange=$range} }
        'textDocument/implementation' { $reply.result = $location }
        'textDocument/references' { $reply.result = @($location,@{uri='file:///z:/outside/denied.rs';range=$range}) }
        'textDocument/hover' {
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
        'textDocument/prepareCallHierarchy' { $reply.result = @($item) }
        'callHierarchy/incomingCalls' { $reply.result = @(@{from=$item;fromRanges=@($range)}) }
        'callHierarchy/outgoingCalls' { $reply.result = @(@{to=$item;fromRanges=@($range)}) }
        'shutdown' { $reply.result=$null }
        'exit' { exit 0 }
        default { if ($null -eq $m.id) { continue loop }; throw 'unexpected method' }
    }
    Send-Frame $reply
}
