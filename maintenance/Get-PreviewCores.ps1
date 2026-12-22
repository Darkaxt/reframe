# Source: Pathweft v1.1.262 vendor/Office/runtime-manifest.json. CI only; never run the donor app.
param([Parameter(Mandatory)][string]$Destination)
$ErrorActionPreference = 'Stop'
$pins = Get-Content -Raw -LiteralPath "$PSScriptRoot/../rust/reframe-agent/cores.json" | ConvertFrom-Json -AsHashtable
$archive = Join-Path $env:RUNNER_TEMP 'pathweft-cores.zip'
Invoke-WebRequest -Uri $pins.archive -OutFile $archive
if ((Get-FileHash $archive).Hash -ne $pins.sha256) { throw 'Preview archive digest mismatch' }
$zip = [IO.Compression.ZipFile]::OpenRead($archive)
try {
    $dir = New-Item -ItemType Directory -Path $Destination
    foreach ($name in $pins.files.Keys) {
        $core = if ($name -eq 'VCRUNTIME140.dll') { 'wordcraft' } else { $name.Substring(9).Split('.')[0] }
        $entry = @($zip.Entries.Where({ ('/' + $_.FullName.Replace('\','/')).EndsWith("/Office/cores/$core/$name", [StringComparison]::OrdinalIgnoreCase) }))
        if ($entry.Count -ne 1) { throw "Expected one $core/$name in archive" }
        $file = Join-Path $dir.FullName $name
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry[0], $file)
        if ((Get-FileHash $file).Hash -ne $pins.files[$name]) { throw "Digest mismatch: $name" }
    }
} finally { $zip.Dispose() }
