#Requires -Version 7.0
param([string]$RecoveryDirectory, [switch]$LocalOnly)
$ErrorActionPreference = 'Stop'
if ($LocalOnly -and $RecoveryDirectory) { throw 'LocalOnly excludes recovery distribution.' }
$root = Split-Path $PSScriptRoot
$rust = Join-Path $root 'artifacts\rust'
$package = Join-Path $root 'artifacts\mcp'
$manifest = Join-Path $root 'src\native\mcp\Cargo.toml'
$original = @{}
foreach ($key in 'CARGO_HOME','CARGO_TARGET_DIR','RUSTUP_HOME','PATH') {
    $original[$key] = [Environment]::GetEnvironmentVariable($key)
}
try {
    if (Test-Path -LiteralPath "$rust\cargo\bin\cargo.exe") {
        $env:CARGO_HOME = "$rust\cargo"
        $env:RUSTUP_HOME = "$rust\rustup"
        $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
    }
    $env:CARGO_TARGET_DIR = "$rust\mcp-target"
    & cargo.exe build --release --locked --manifest-path $manifest
    if ($LASTEXITCODE) { throw 'Failed to build Rust MCP.' }
    New-Item -ItemType Directory -Force -Path $package | Out-Null
    $server = Join-Path $package 'RemoteDebugger.Mcp.exe'
    $candidate = "$package\RemoteDebugger.Mcp.next.exe"
    Copy-Item -LiteralPath "$env:CARGO_TARGET_DIR\release\rd-mcp.exe" -Destination $candidate -Force
    $signed = & "$PSScriptRoot\Sign-Release.ps1" -ExecutablePath $candidate -SkipRecovery
    if ($signed.Sha256 -ne (Get-FileHash -LiteralPath $candidate).Hash) { throw 'MCP signing verification failed.' }
    [IO.File]::Move($candidate, $server, $true)
    Copy-Item -LiteralPath "$root\mcp\Check-Local.ps1" -Destination $package -Force
    & "$PSScriptRoot\Export-McpRecovery.ps1" -Server $server -RecoveryDirectory $RecoveryDirectory -LocalOnly:$LocalOnly
    if (!$LocalOnly) { & "$PSScriptRoot\Dev-Recovery.ps1" -Action Refresh }
    [pscustomobject]@{ Package = $package; Server = $server; SHA256 = $signed.Sha256 }
} finally {
    foreach ($key in $original.Keys) { [Environment]::SetEnvironmentVariable($key, $original[$key]) }
}
