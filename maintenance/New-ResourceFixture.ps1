#Requires -Version 7.4
# Writes the isolated workspace for the synthetic MCP resources of the test-only offline fixture (offline-resources.rs).
# Lies beside the two fixture executables in their CI artifact. Starts nothing and writes only below the new folder.
param([Parameter(Mandatory)][string]$Path)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Path = [IO.Path]::GetFullPath($Path, $PWD.ProviderPath)
if (Test-Path -LiteralPath $Path) { throw "$Path exists; give the fixture a new folder" }
$clients = 'reframe-agent', 'reframe-host'
foreach ($client in $clients) {
    if (!(Test-Path -LiteralPath "$PSScriptRoot/$client.exe" -PathType Leaf)) { throw "Missing $client.exe beside this script" }
}
$workspace = Join-Path $Path 'workspace'
foreach ($folder in "$workspace/fixture-control", "$Path/config-home", "$Path/sessions", "$Path/profile") {
    [IO.Directory]::CreateDirectory($folder) | Out-Null
}
# A server command must be the running client itself, so each client has its own setup file.
foreach ($client in $clients) {
    $exe = Join-Path $PSScriptRoot "$client.exe"
    $setup = [ordered]@{ mcpServers = [ordered]@{
        docs = [ordered]@{ command = $exe; args = @('--fixture-resource-server') }
        peer = [ordered]@{ command = $exe; args = @('--fixture-resource-peer') }
    } }
    [IO.File]::WriteAllText("$workspace/fixture-$client.json", ($setup | ConvertTo-Json -Depth 5))
}
[IO.File]::WriteAllText("$workspace/.reframe-resource-fixture", 'reframe synthetic resource fixture v1')
$workspace
