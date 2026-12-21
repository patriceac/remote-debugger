param(
    [string]$NodePath = (Get-Command node.exe -ErrorAction Stop).Source,
    [string]$RecoveryDirectory
)
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path $PSScriptRoot
$source = Join-Path $projectRoot 'mcp'
$package = Join-Path $projectRoot 'artifacts\mcp'
$app = Join-Path $package 'app'
Push-Location $source
try {
    & npm.cmd ci --ignore-scripts --no-audit --no-fund
    if ($LASTEXITCODE -ne 0) { throw 'MCP dependency installation failed.' }
} finally { Pop-Location }
New-Item -ItemType Directory -Path $app,(Join-Path $app 'test') -Force | Out-Null
$nodeTarget = Join-Path $package 'node.exe'
if (!(Test-Path -LiteralPath $nodeTarget) -or (Get-FileHash -LiteralPath $NodePath).Hash -ne (Get-FileHash -LiteralPath $nodeTarget).Hash) {
    Copy-Item -LiteralPath $NodePath -Destination $nodeTarget -Force
}
$files = @('package.json','package-lock.json','server.mjs','tools.mjs','cli.mjs','check-local.mjs','register.mjs')
foreach ($name in $files) {
    Copy-Item -LiteralPath (Join-Path $source $name) -Destination $app -Force
}
Copy-Item -LiteralPath (Join-Path $source 'node_modules') -Destination $app -Recurse -Force
Copy-Item -LiteralPath (Join-Path $source 'test\probe.mjs') -Destination (Join-Path $app 'test\probe.mjs') -Force
& "$PSScriptRoot\Export-McpRecovery.ps1" -NodePath $nodeTarget -Files $files -RecoveryDirectory $RecoveryDirectory
& "$PSScriptRoot\Dev-Recovery.ps1" -Action Refresh
[pscustomobject]@{ Package = $package; Server = (Join-Path $app 'server.mjs'); NodeSha256 = (Get-FileHash -LiteralPath (Join-Path $package 'node.exe')).Hash }
