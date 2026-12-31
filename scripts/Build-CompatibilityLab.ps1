#Requires -Version 7.0
# Optional white-box guest harness. Its archived references never enter a product build.
[CmdletBinding()]
param(
    [string]$PreviousClient,
    [string]$Application,
    [string]$PreviousApplication,
    [string]$InstallerPath,
    [string]$RestoreSource
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path $PSScriptRoot
if (!$PreviousClient -or !(Test-Path -LiteralPath $PreviousClient -PathType Container)) {
    throw 'Supply -PreviousClient with the archived 0.12.6 assembly directory. For the Rust client run scripts/Test-Unit.ps1.'
}
$references = (Resolve-Path -LiteralPath $PreviousClient).Path
if ($references -match '[;,%$]') { throw 'Use an archive directory without MSBuild property delimiters.' }
foreach ($name in 'RemoteDebugger', 'RemoteDebugger.Core') {
    $file = Join-Path $references "$name.dll"
    if (!(Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing $name.dll in the 0.12.6 reference archive." }
    $identity = [Reflection.AssemblyName]::GetAssemblyName($file)
    if ($identity.Name -cne $name -or $identity.Version -ne [version]'0.12.6.0') { throw "Expected the archived 0.12.6 $name assembly." }
}
if ($PreviousApplication -and !$Application) { throw '-PreviousApplication also requires -Application.' }

# Each guest payload contains only the requested inputs, never the whole artifacts tree.
$compatibility = Join-Path $root 'artifacts\compatibility'
$id = [guid]::NewGuid().ToString('N')
$payload = Join-Path $compatibility $id
$lab = Join-Path $payload 'lab'
foreach ($inputFile in @(
    @{ Source = $Application; Destination = 'release\RemoteDebugger.exe' },
    @{ Source = $PreviousApplication; Destination = 'previous\RemoteDebugger.exe' },
    @{ Source = $InstallerPath; Destination = 'installer\RemoteDebugger-Setup.exe' }
)) {
    if (!$inputFile.Source) { continue }
    $source = Get-Item -LiteralPath $inputFile.Source
    if ($source.PSIsContainer -or $source.Extension -ine '.exe') { throw "Expected a guest executable at $source." }
    $destination = Join-Path $payload $inputFile.Destination
    [void][IO.Directory]::CreateDirectory((Split-Path $destination))
    [IO.File]::Copy($source.FullName, $destination)
}

$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
foreach ($variant in 'v1', 'v2') {
    $directory = Join-Path $lab "fixtures\$variant"
    [void][IO.Directory]::CreateDirectory($directory)
    & $compiler /nologo /target:winexe /optimize+ "/define:VERSION$($variant[1])" /reference:System.Windows.Forms.dll /reference:System.Drawing.dll "/out:$directory\Fixture.exe" "$root\tests\Fixture\Fixture.cs"
    if ($LASTEXITCODE) { throw "Lab fixture $variant build failed." }
}
$project = Join-Path $root 'tests\RemoteDebugger.Lab\RemoteDebugger.Lab.csproj'
$restore = if ($RestoreSource) { @('--source', $RestoreSource, '-p:NuGetAudit=false') } else { @() }
$published = Join-Path $compatibility 'build\published'
& dotnet publish $project -c Release -r win-x64 --self-contained true "-p:PreviousClient=$references" -p:PublishSingleFile=true -p:IncludeNativeLibrariesForSelfExtract=true -p:DebugType=none --artifacts-path "$compatibility\build" -o $published @restore
if ($LASTEXITCODE) { throw 'Compatibility Lab publish failed. Check the archived 0.12.6 reference set and .NET 8 runtime packs.' }
foreach ($item in 'RemoteDebugger.Lab.exe','acceptance-contract.json') {
    [IO.File]::Copy((Join-Path $published $item), (Join-Path $lab $item))
}
$marker = Join-Path $compatibility "$id.txt"
[IO.File]::WriteAllText($marker, $id)
[IO.File]::Move($marker, (Join-Path $compatibility 'current.txt'), $true)
[pscustomobject]@{ ArtifactPath = $payload; Lab = Join-Path $lab 'RemoteDebugger.Lab.exe' }
