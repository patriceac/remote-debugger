#Requires -Version 7.0
# Import the three immutable, signed acceptance images for the external guest Lab.
[CmdletBinding()]
param([string]$Archive)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. "$PSScriptRoot\CompatibilityLab.ps1"
if (!$Archive -or !(Test-Path -LiteralPath $Archive -PathType Container)) {
    throw 'Supply -Archive with the archived older, newer and same-version signed fixture directories.'
}
$payload = Get-CompatibilityLabPath -LabOnly
$destination = Join-Path $payload 'update-fixtures'
$Archive = (Resolve-Path -LiteralPath $Archive).Path
Assert-CompatibilityUpdateFixtures $Archive
if (!(Test-Path -LiteralPath $destination)) {
    $staging = Join-Path (Split-Path $payload) ([guid]::NewGuid().ToString('N'))
    $inventory = Join-Path (Split-Path $PSScriptRoot) 'tests\RemoteDebugger.Lab\update-fixtures.json'
    foreach ($fixture in (Get-Content -LiteralPath $inventory -Raw | ConvertFrom-Json)) {
        $target = Join-Path $staging $fixture.relativePath
        [void][IO.Directory]::CreateDirectory((Split-Path $target))
        [IO.File]::Copy((Join-Path $Archive $fixture.relativePath), $target)
    }
    [IO.File]::Copy($inventory, (Join-Path $staging 'manifest.json'))
    Assert-CompatibilityUpdateFixtures $staging
    [IO.Directory]::Move($staging, $destination)
} else {
    Assert-CompatibilityUpdateFixtures $destination
}
$destination
