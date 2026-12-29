# Resource-only stdio fixture. Unexpected RPCs close the stream.
$ErrorActionPreference = 'Stop'
$mode = $env:MCP_RESOURCE_FIXTURE_MODE
$page = 0
$out = [Console]::OpenStandardOutput()
# Raw UTF-8, whatever the console code page is.
function Send($frame) {
    $bytes = [Text.Encoding]::UTF8.GetBytes(($frame | ConvertTo-Json -Compress -Depth 8) + "`n")
    $out.Write($bytes, 0, $bytes.Length)
    $out.Flush()
}
while ($null -ne ($line = [Console]::ReadLine())) {
    $rpc = $line | ConvertFrom-Json
    if ($rpc.method -eq 'notifications/initialized') { continue }
    $caps = if ($mode -eq 'no-resources') { @{ tools = @{} } } else { @{ resources = @{ listChanged = $true } } }
    if ($rpc.method -eq 'initialize') {
        $result = @{ protocolVersion = '2025-03-26'; capabilities = $caps }
        Send @{ jsonrpc = '2.0'; id = $rpc.id; result = $result }
        continue
    }
    if ($rpc.method -eq 'tools/list' -and $mode -eq 'no-resources') {
        Send @{ jsonrpc = '2.0'; id = $rpc.id; result = @{ tools = @() } }
        continue
    }
    if ($rpc.method -eq 'resources/list') {
        $page++
        $result = switch ($mode) {
            'empty-cursor' {
                if ($page -eq 1) { @{ resources = @(@{ name = 'first'; uri = 'fixture:first' }); nextCursor = '' } }
                elseif ($page -eq 2 -and $rpc.params.cursor -eq '') { @{ resources = @(); nextCursor = 'p3' } }
                elseif ($page -eq 3 -and $rpc.params.cursor -eq 'p3') { @{ resources = @(@{ name = 'last'; uri = 'fixture:last' }) } }
                else { exit 4 }
            }
            'malformed-cursor' { @{ resources = @(@{ name = 'bad'; uri = 'fixture:bad' }); nextCursor = 123 } }
            'repeated-cursor' { @{ resources = @(@{ name = 'loop'; uri = 'fixture:loop' }); nextCursor = 'loop' } }
            { $_ -in 'pages-exact', 'pages-over' } {
                if ($page -gt 100) { exit 9 }
                $rows = @{ resources = @(@{ name = "$page"; uri = "fixture:$page" }) }
                if ($page -lt 100 -or $mode -eq 'pages-over') { $rows.nextCursor = "$page" }
                $rows
            }
            { $_ -in 'rows-exact', 'rows-over' } {
                # 2,500 short rows fit one ordinary frame. Page 5 holds the row over the limit.
                $count = if ($page -le 4) { 2500 } else { 1 }
                $rows = @{ resources = @(@{ name = 'n'; uri = 'x:1' }) * $count }
                if ($page -lt 4 -or ($page -eq 4 -and $mode -eq 'rows-over')) { $rows.nextCursor = "$page" }
                $rows
            }
            'long-cursor' { @{ resources = @(@{ name = 'partial'; uri = 'fixture:partial' }); nextCursor = 'c' * 66000 } }
            'metadata' {
                $row = @{ name = 'full'; uri = 'fixture:full'; title = 'Title'; size = 42; server = 'spoofed'; extra = 'drop' }
                $row.annotations = @{ audience = @('user'); priority = 0.5; lastModified = '2026-01-01T00:00:00Z'; extra = 'drop' }
                $row.icons = @(@{ src = 'fixture:icon'; sizes = @('48x48') })
                $row._meta = @{ note = 'kept' }
                @{ resources = @($row) }
            }
            'large-list' {
                $row = @{ name = "$page"; uri = "fixture:$page"; description = ('x' * 60000) + "end$page" }
                if ($page -eq 1) { @{ resources = @($row); nextCursor = 'p2' } } else { @{ resources = @($row) } }
            }
            'list-changed' {
                if ($page -eq 1) { @{ resources = @(@{ name = 'one'; uri = 'fixture:one' }); nextCursor = 'p2' } }
                else {
                    Send @{ jsonrpc = '2.0'; method = 'notifications/resources/list_changed' }
                    @{ resources = @(@{ name = 'two'; uri = 'fixture:two' }) }
                }
            }
            default {
                if ($rpc.params.cursor -eq 'second') {
                    @{ resources = @(@{ name = 'two'; uri = 'fixture:two' }) }
                } else {
                    @{ resources = @(@{ name = 'one'; uri = 'fixture:one'; server = 'spoofed'; _meta = @{ secret = 'omit' } }); nextCursor = 'second' }
                }
            }
        }
        Send @{ jsonrpc = '2.0'; id = $rpc.id; result = $result }
        continue
    }
    if ($rpc.method -eq 'resources/templates/list') {
        $page++
        if ($mode -eq 'dies') { exit 6 }
        if ($mode -eq 'stall') {
            if ($env:MCP_FIXTURE_SIGNAL) { [IO.File]::WriteAllText($env:MCP_FIXTURE_SIGNAL, 'x') }
            Start-Sleep -Seconds 120
            exit 7
        }
        if ($mode -eq 'signal') { [IO.File]::WriteAllText($env:MCP_FIXTURE_SIGNAL, 'x') }
        if ($mode -eq 'wait-for-signal') {
            for ($i = 0; $i -lt 200 -and -not [IO.File]::Exists($env:MCP_FIXTURE_SIGNAL); $i++) { Start-Sleep -Milliseconds 50 }
            if (-not [IO.File]::Exists($env:MCP_FIXTURE_SIGNAL)) { exit 8 }
        }
        if ($mode -eq 'broken-once' -and $page -eq 2) {
            Send @{ jsonrpc = '2.0'; id = $rpc.id; error = @{ code = -32601; message = 'Method not found' } }
            continue
        }
        if ($mode -eq 'legacy-templates') {
            Send @{ jsonrpc = '2.0'; id = $rpc.id; error = @{ code = -32601; message = 'Method not found' } }
            continue
        }
        if ($mode -eq 'malformed-legacy-error') {
            Send @{ jsonrpc = '2.0'; id = $rpc.id; error = @{ code = -32601 } }
            continue
        }
        if ($mode -eq 'late-method-not-found') {
            if ($page -eq 1) {
                $result = @{ resourceTemplates = @(@{ name = 'first'; uriTemplate = 'fixture:{a}' }); nextCursor = 'p2' }
                Send @{ jsonrpc = '2.0'; id = $rpc.id; result = $result }
            } else {
                Send @{ jsonrpc = '2.0'; id = $rpc.id; error = @{ code = -32601; message = 'Method not found' } }
            }
            continue
        }
        $result = switch ($mode) {
            'broken-once' {
                $row = @{ name = "request-$page"; uriTemplate = 'fixture:{id}' }
                if ($page -eq 1) { @{ resourceTemplates = @($row); nextCursor = '' } } else { @{ resourceTemplates = @($row) } }
            }
            'counted' { @{ resourceTemplates = @(@{ name = "request-$page"; uriTemplate = 'fixture:{id}' }) } }
            'unsafe-template' { @{ resourceTemplates = @(@{ name = 'bad'; uriTemplate = "fixture:$([char]7){id}" }) } }
            'fullwidth-template' {
                $fwUri = "fixture:$([char]0xFF21){id}"
                $fwName = "$([char]0xFF21)$([char]0xFF22)$([char]0xFF23)$([char]0x200B)$([char]7)$([char]0xFF11)$([char]0xFF12)$([char]0xFF13)"
                @{ resourceTemplates = @(@{ name = $fwName; uriTemplate = $fwUri }) }
            }
            default { @{ resourceTemplates = @(@{ name = 'sample'; uriTemplate = 'fixture:{id}' }) } }
        }
        Send @{ jsonrpc = '2.0'; id = $rpc.id; result = $result }
        continue
    }
    if ($rpc.method -eq 'resources/read') {
        if ($mode -eq 'mixed-read') {
            $result = switch ($rpc.params.uri) {
                'fixture:mixed' { @{ contents = @(@{ uri = 'fixture:mixed'; text = 'hello' }, @{ uri = 'fixture:mixed'; mimeType = 'application/octet-stream'; blob = 'AQID' }) } }
                'fixture:empty' { @{ contents = @() } }
                'fixture:bad-blob' { @{ contents = @(@{ uri = 'fixture:bad-blob'; blob = '!!!not-base64!!!' }) } }
                default { exit 2 }
            }
            Send @{ jsonrpc = '2.0'; id = $rpc.id; result = $result }
            continue
        }
        if ($rpc.params.uri -eq 'fixture:long') {
            Send @{ jsonrpc = '2.0'; id = $rpc.id; result = @{ contents = @(@{ uri = 'fixture:long'; text = ('x' * 120000) + 'end' }) } }
            continue
        }
        if ($rpc.params.uri -ne 'fixture:two') { exit 2 }
        $result = @{ contents = @(@{ uri = 'fixture:two'; text = 'MAGNOLIA-59' }) }
        Send @{ jsonrpc = '2.0'; id = $rpc.id; result = $result }
        continue
    }
    exit 3
}
