#Requires -Version 7.0
[CmdletBinding()]
param([string[]]$Crate)
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path $PSScriptRoot
. "$PSScriptRoot\WindowsRust.ps1"
$manifests = Get-ChildItem -File -Path "$projectRoot\src\native\*\Cargo.toml"
if (!$manifests) { throw 'No Windows Cargo crates found.' }
if (!$Crate) {
    & "$projectRoot\tests\InstallerArguments.Tests.ps1"
    & "$projectRoot\tests\DevRecovery.Tests.ps1"
    $Crate = $manifests.Directory.Name
}
foreach ($crateName in $Crate) {
    $project = @($manifests | Where-Object { $_.Directory.Name -ceq $crateName })
    if ($project.Count -ne 1) { throw "Unknown Windows crate $crateName." }
    Invoke-WindowsRust {
        $env:RD_SOURCE_COMMIT = & git -C $projectRoot rev-parse HEAD
        if ($LASTEXITCODE) { throw 'Cannot determine the Windows test revision.' }
        $opt = @('test','--manifest-path',$project[0].FullName,'--locked','--offline')
        if ($crateName -eq 'frame-prep') { $opt += @('--features','native-host') }
        if ($crateName -eq 'update-job') { $opt += '--all-targets' }
        & cargo.exe @opt
        if ($LASTEXITCODE) { throw "Rust tests failed for $crateName." }
    } -Target 'native-host-check'
}
