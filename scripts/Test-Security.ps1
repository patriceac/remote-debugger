#Requires -Version 7.0
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot)
try {
    & "$PSScriptRoot\Test-Unit.ps1" -Crate 'controller','device-proof','receiver','support-service','frame-prep','update-job'
    & npm --prefix relay test
    if ($LASTEXITCODE -ne 0) { throw 'Relay access tests failed.' }
} finally { Pop-Location }
