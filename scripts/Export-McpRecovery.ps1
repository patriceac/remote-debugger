#Requires -Version 7.0
param([string]$NodePath, [string[]]$Files, [string]$RecoveryDirectory)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$source = Join-Path $root 'mcp'
$artifacts = Join-Path $root 'artifacts'
$archive = Join-Path $artifacts 'RemoteDebugger-MCP-Recovery.zip'
$prompt = Join-Path $artifacts 'RemoteDebugger-MCP-Install.md'
$version = (Get-Content -LiteralPath "$source\package.json" -Raw | ConvertFrom-Json).version

# Use the freshly installed dependencies and an explicit file list. Never archive a
# developer's config, credentials, other build outputs or stale packaged modules.
function Add-RecoveryEntry([string]$Path, [string]$Entry) {
    $item = $zip.CreateEntry($Entry)
    $item.LastWriteTime = [DateTimeOffset]'2000-01-01T00:00:00Z'
    $stream = [IO.File]::OpenRead($Path)
    try {
        $dest = $item.Open()
        try { $stream.CopyTo($dest) } finally { $dest.Dispose() }
    } finally { $stream.Dispose() }
}
$temp = "$archive.$PID.tmp"
$zip = [IO.Compression.ZipFile]::Open($temp, 'Create')
try {
    Add-RecoveryEntry $NodePath 'mcp/node.exe'
    foreach ($name in $Files) { Add-RecoveryEntry (Join-Path $source $name) "mcp/app/$name" }
    foreach ($file in Get-ChildItem -LiteralPath "$source\node_modules" -File -Recurse -Force | Sort-Object FullName) {
        $relative = [IO.Path]::GetRelativePath($source, $file.FullName).Replace('\','/')
        if ($file.LinkType -or $file.Name -match '^\.env($|\.)|^\.npmrc$|\.(dpapi|rdrelay|rdadmin|rdphone|pfx|p12|key)$') {
            throw "Unexpected file in MCP dependencies: $relative"
        }
        Add-RecoveryEntry $file.FullName "mcp/app/$relative"
    }
} finally { $zip.Dispose() }
[IO.File]::Move($temp, $archive, $true)
$hash = (Get-FileHash -LiteralPath $archive).Hash
$certificate = Join-Path $env:ProgramFiles 'RemoteDebugger\RemoteDebugger.publisher.cer'
$publisher = if (Test-Path -LiteralPath $certificate) {
    "The expected SHA-256 of the signer certificate is $((Get-FileHash -LiteralPath $certificate).Hash)."
} else { 'Confirm the publisher with me before installing.' }
$text = (Get-Content -LiteralPath "$source\Install.md" -Raw).Replace('{{version}}', $version).Replace('{{publisher}}', $publisher)
$text = $text.Replace('{{sha256}}', $hash).Replace('{{shortHash}}', $hash.Substring(0,12))
[IO.File]::WriteAllText($prompt, $text)

# Only refresh Drive automatically on a PC that has already opted in.
if (!$RecoveryDirectory) {
    $dev = Join-Path $env:USERPROFILE 'My Drive\Dev'
    if (Test-Path -LiteralPath (Join-Path $dev (Split-Path $prompt -Leaf))) { $RecoveryDirectory = $dev }
}
if ($RecoveryDirectory) {
    foreach ($file in @($archive, $prompt)) {
        $target = Join-Path $RecoveryDirectory (Split-Path $file -Leaf)
        $expected = (Get-FileHash -LiteralPath $file).Hash
        if ((Test-Path -LiteralPath $target) -and (Get-FileHash -LiteralPath $target).Hash -eq $expected) { continue }
        Copy-Item -LiteralPath $file -Destination $target -Force
        if ((Get-FileHash -LiteralPath $target).Hash -ne $expected) { throw "Recovery copy differs: $target" }
    }
}
[pscustomobject]@{ Archive = $archive; SHA256 = $hash; Prompt = $prompt; Destination = $RecoveryDirectory }
