# Stdio fixture for prompt requests. Logs the name of every requested prompt, one per line.
$ErrorActionPreference = 'Stop'
$out = [Console]::OpenStandardOutput()
function Write-Part([string]$text) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($text)
    $out.Write($bytes, 0, $bytes.Length)
    $out.Flush()
}
while ($null -ne ($line = [Console]::ReadLine())) {
    $rpc = $line | ConvertFrom-Json
    if ($rpc.method -eq 'notifications/initialized') { continue }
    $head = '{"jsonrpc":"2.0","id":' + $rpc.id + ',"result":'
    if ($rpc.method -eq 'initialize') {
        Write-Part ($head + '{"protocolVersion":"2025-03-26","capabilities":' + $env:MCP_FIXTURE_CAPABILITIES + "}}`n")
        continue
    }
    if ($rpc.method -ne 'prompts/get') { exit 3 }
    $name = $rpc.params.name
    if ($name -eq 'stall') {
        # Half a reply is on its way before the log tells the test to cancel.
        Write-Part ($head + '{"messages":[{"role":"user","content":{"type":"text","text":"' + ('x' * 100000))
    }
    [IO.File]::AppendAllText($env:MCP_FIXTURE_LOG, "$name`n")
    switch ($name) {
        'mixed' {
            $echo = ConvertTo-Json -Compress (ConvertTo-Json -Compress $rpc.params.arguments)
            $messages = @(
                '{"role":"user","content":{"type":"text","text":' + $echo + '}}'
                '{"role":"assistant","content":{"type":"image","mimeType":"image/png","data":"AQID"}}'
                '{"role":"user","content":{"type":"resource","resource":{"uri":"x:1","text":"embedded"}}}'
                '{"role":"assistant","content":{"type":"resource_link","server":"spoofed","uri":"x:2","name":"n"}}'
                '{"role":"user","content":{"type":"text","text":"last"}}'
            )
            Write-Part ($head + '{"description":"d","messages":[' + ($messages -join ',') + "]}}`n")
        }
        'fail' {
            $fault = '{"code":-32602,"message":"bad\ninput","data":{"token":"SECRET"}}'
            Write-Part ('{"jsonrpc":"2.0","id":' + $rpc.id + ',"error":' + $fault + "}`n")
        }
        'bad' {
            $good = '{"role":"user","content":{"type":"text","text":"good"}}'
            $bad = '{"role":"user","content":{"type":"image","mimeType":"image/png","data":"A==="}}'
            Write-Part ($head + '{"messages":[' + "$good,$bad" + "]}}`n")
        }
        'stall' {
            Start-Sleep -Seconds 120
            exit 7
        }
        'exit' { exit 5 }
        default { exit 2 }
    }
}
