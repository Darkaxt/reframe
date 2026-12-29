# One step of the archive proof in rust/reframe-agent/src/resource_store/tests/archive_test.rs, which starts this
# script and checks the files between the steps. It calls the app's own archive code on that test's temporary folder.
param(
    [Parameter(Mandatory)][ValidateSet('Retire', 'Restore')][string]$Step,
    [Parameter(Mandatory)][string]$Core,
    [Parameter(Mandatory)][string]$Base,
    [Parameter(Mandatory)][guid]$Conversation,
    [string]$Sha256
)
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath($Base)
$temp = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath([IO.Path]::GetTempPath())) + '\'
if (!$root.StartsWith($temp, [StringComparison]::OrdinalIgnoreCase)) { throw 'Only a test folder below the temporary folder is allowed' }
Add-Type -LiteralPath $Core
$chatProfile = Join-Path $root 'profile'
$archives = Join-Path $root 'archives'
$id = $Conversation.ToString('D')

if ($Step -eq 'Retire') {
    $prepared = [Reframe.Shell.Core.AgentArchive]::Prepare($chatProfile, $id)
    $archive = [Reframe.Shell.Core.AgentArchive]::Retire($chatProfile, $prepared, $archives, $null)
    if ($null -eq $archive) { throw 'No archive was reported' }
    # Item1 is the archive, Item2 its SHA-256.
    if (!(Test-Path -LiteralPath $archive.Item1 -PathType Leaf)) { throw 'The reported archive is missing' }
    $archive.Item2
    exit 0
}

$files = @(Get-ChildItem -LiteralPath $archives -File)
if ($files.Count -ne 1) { throw "Expected one archive, found $($files.Count)" }
$entry = [Reframe.Shell.Core.ArchiveEntry]::new()
$entry.Id = $id
$entry.Archive = $files[0].FullName
$entry.Sha256 = $Sha256
[Reframe.Shell.Core.AgentArchive]::Restore($chatProfile, $entry, $false)
