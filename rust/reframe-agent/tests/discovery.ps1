# Synthetic MCP server: an old name called twice, even before refresh, is a failure.
$ErrorActionPreference = 'Stop'
$changed = $false
function New-Tool($name) { @{name=$name; inputSchema=@{type='object';properties=@{}}} }
while ($null -ne ($line = [Console]::ReadLine())) {
    $rpc = $line | ConvertFrom-Json
    if ($rpc.method -eq 'notifications/initialized') { continue }
    $result = switch ($rpc.method) {
        'initialize' { @{ protocolVersion = '2025-03-26'; capabilities = @{ tools = @{listChanged=$true} } } }
        'tools/list' {
            if (!$changed) { @{ tools=@((New-Tool 'before')) } }
            elseif ($rpc.params.cursor -eq 'next') { @{ tools=@((New-Tool 'second')) } }
            else { @{tools=@((New-Tool 'after')); nextCursor='next'} }
        }
        'tools/call' {
            if (!$changed -and $rpc.params.name -eq 'before') {
                $changed=$true
                [Console]::WriteLine('{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}')
                @{content=@(@{type='text';text='changed'})}
            } elseif ($changed -and $rpc.params.name -eq 'after') {
                @{content=@(@{type='text';text='fresh'})}
            } else { exit 2 }
        }
        default { exit 3 }
    }
    [Console]::WriteLine((@{ jsonrpc = '2.0'; id = $rpc.id; result = $result } | ConvertTo-Json -Compress -Depth 8))
}
