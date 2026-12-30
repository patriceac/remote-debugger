#Requires -Version 7.0
# Build the read-only verifier as a Cargo example, never as an installed verb.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
if ([Environment]::MachineName -cne 'PC-PATRICE') { throw 'Only PC-PATRICE can stage this trial.' }
$root = Split-Path $PSScriptRoot
$rust = Join-Path $root 'artifacts\rust'
$target = Join-Path $rust 'native-updater-trial-target'
$original = @{}
foreach ($key in 'CARGO_HOME','RUSTUP_HOME','PATH') {
    $original[$key] = [Environment]::GetEnvironmentVariable($key)
}
try {
    $env:CARGO_HOME = "$rust\cargo"
    $env:RUSTUP_HOME = "$rust\rustup"
    $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
    & "$env:CARGO_HOME\bin\cargo.exe" build --manifest-path "$root\src\native\update-job\Cargo.toml" --example verify-trial --target-dir $target --release --locked --offline
    if ($LASTEXITCODE) { throw 'Offline trial verifier build failed.' }
    (Get-Item -LiteralPath "$target\release\examples\verify-trial.exe").FullName
} finally {
    foreach ($key in $original.Keys) { [Environment]::SetEnvironmentVariable($key, $original[$key]) }
}
