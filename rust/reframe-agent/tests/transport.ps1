# Stdio fixture for large resource replies, written in small parts and without holding a large reply as one string.
$ErrorActionPreference = 'Stop'
$out = [Console]::OpenStandardOutput()
function Write-Part([string]$text) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($text)
    $out.Write($bytes, 0, $bytes.Length)
    $out.Flush()
}
# Every byte value occurs, and part n differs from the others.
function Get-Blob([int]$size, [int]$seed) {
    $bytes = [byte[]]::new($size)
    for ($i = 0; $i -lt $size; $i++) { $bytes[$i] = ($i * 7 + ($i -shr 8) + $seed) -band 255 }
    [Convert]::ToBase64String($bytes)
}
while ($null -ne ($line = [Console]::ReadLine())) {
    $rpc = $line | ConvertFrom-Json
    if ($rpc.method -eq 'notifications/initialized') { continue }
    $head = '{"jsonrpc":"2.0","id":' + $rpc.id + ',"result":'
    if ($rpc.method -eq 'initialize') {
        Write-Part ($head + '{"protocolVersion":"2025-03-26","capabilities":{"resources":{},"tools":{}}}}' + "`n")
        continue
    }
    if ($rpc.method -eq 'resources/list') {
        # Three pages of 20 rows with 20,000 characters each: every page and the whole list are above the memory limit.
        $page = if ($rpc.params.cursor) { [int]$rpc.params.cursor } else { 1 }
        $rows = 1..20 | ForEach-Object { '{"uri":"x:' + "$page-$_" + '","name":"n","description":"' + ('d' * 20000) + '"}' }
        if ($page -eq 3) {
            # Row 60 keeps 5 MiB in _meta and loses 5 MiB in a field nobody asked for.
            $large = 'm' * 5242880
            $rows[19] = '{"uri":"x:3-20","unknown":"' + $large + '","name":"n","_meta":{ "large" : "' + $large + '" }}'
        }
        $next = if ($page -lt 3) { ',"nextCursor":"' + ($page + 1) + '"' } else { '' }
        Write-Part ($head + '{"resources":[' + ($rows -join ',') + ']' + $next + "}}`n")
        continue
    }
    # Icons are not part of a template, nor of a tool as this client uses it.
    $icons = '"icons":[{"src":"data:' + $(if ($rpc.method -like '*/list') { 'i' * 5242880 }) + '"}]'
    if ($rpc.method -eq 'resources/templates/list') {
        Write-Part ($head + '{"resourceTemplates":[{' + $icons + ',"uriTemplate":"x:{id}","name":"n"}]}}' + "`n")
        continue
    }
    if ($rpc.method -eq 'tools/list') {
        Write-Part ($head + '{"tools":[{' + $icons + ',"name":"fail","inputSchema":{"type":"object"}}]}}' + "`n")
        continue
    }
    if ($rpc.method -eq 'tools/call') {
        $code = $rpc.params.arguments.code
        $fault = '{"code":' + $code + ',"message":"bad\ninput","data":{"token":"SECRET"}}'
        Write-Part ('{"jsonrpc":"2.0","id":' + $rpc.id + ',"error":' + $fault + "}`n")
        continue
    }
    if ($rpc.method -ne 'resources/read') { exit 3 }
    switch ($rpc.params.uri) {
        'x:pdf' {
            Write-Part ($head + '{"contents":[{"uri":"x:pdf","mimeType":"application/pdf","blob":"')
            Write-Part (Get-Blob 262144 0)
            Write-Part ('"}]}}' + "`r`n")
        }
        'x:parts' {
            Write-Part ($head + '{"contents":[')
            for ($n = 0; $n -lt 33; $n++) {
                if ($n) { Write-Part ',' }
                Write-Part ('{"uri":"x:' + $n + '","blob":"' + (Get-Blob 5000 $n) + '"}')
            }
            Write-Part ("]}}`n")
        }
        'x:text' {
            Write-Part ($head + '{"contents":[{"uri":"x:text","text":"')
            $part = 'x' * 65536
            for ($n = 0; $n -lt 192; $n++) { Write-Part $part }
            Write-Part ('\u0065nd"}]}}' + "`n")
        }
        'x:stall' {
            Write-Part ($head + '{"contents":[{"uri":"x:stall","text":"' + ('x' * 1048576))
            [IO.File]::WriteAllText($env:MCP_FIXTURE_SIGNAL, 'x')
            Start-Sleep -Seconds 120
            exit 7
        }
        default { exit 2 }
    }
}
