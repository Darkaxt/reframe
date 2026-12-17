# Resource-only stdio fixture. Unexpected RPCs (including tools/list) close the stream.
$ErrorActionPreference = 'Stop'
while ($null -ne ($line = [Console]::ReadLine())) {
    $rpc = $line | ConvertFrom-Json
    if ($rpc.method -eq 'notifications/initialized') { continue }
    $result = switch ($rpc.method) {
        'initialize' { @{ protocolVersion = '2025-03-26'; capabilities = @{ resources = @{} } } }
        'resources/list' {
            if ($rpc.params.cursor -eq 'second') {
                @{ resources = @(@{ name = 'two'; uri = 'fixture:two' }) }
            } else {
                @{ resources = @(@{ name = 'one'; uri = 'fixture:one'; server = 'spoofed'; _meta = @{ secret = 'omit' } }); nextCursor = 'second' }
            }
        }
        'resources/templates/list' { @{ resourceTemplates = @(@{ name = 'sample'; uriTemplate = 'fixture:{id}' }) } }
        'resources/read' {
            if ($rpc.params.uri -ne 'fixture:two') { exit 2 }
            @{ contents = @(@{ uri = 'fixture:two'; text = 'MAGNOLIA-59' }) }
        }
        default { exit 3 }
    }
    [Console]::WriteLine((@{ jsonrpc = '2.0'; id = $rpc.id; result = $result } | ConvertTo-Json -Compress -Depth 8))
}
