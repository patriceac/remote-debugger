#Requires -Version 7.0
# Keep the release and test entry points on the same toolchain and lockfiles.
function Invoke-WindowsRust {
    param([Parameter(Mandatory)][scriptblock]$Action, [string]$Target = 'native-host-target')
    $rust = Join-Path (Split-Path $PSScriptRoot) 'artifacts\rust'
    $saved = @{}
    foreach ($name in 'PATH','CARGO_TARGET_DIR','CARGO_HOME','RUSTUP_HOME','RD_SOURCE_COMMIT','RD_PUBLISHER_PIN') {
        $saved[$name] = [Environment]::GetEnvironmentVariable($name)
    }
    try {
        if (Test-Path -LiteralPath "$rust\cargo\bin\cargo.exe" -PathType Leaf) {
            $env:CARGO_HOME = "$rust\cargo"
            $env:RUSTUP_HOME = "$rust\rustup"
            $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
        }
        $env:CARGO_TARGET_DIR = Join-Path $rust $Target
        & $Action
    } finally {
        foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    }
}

function Get-WindowsClientVersion {
    $manifest = Join-Path (Split-Path $PSScriptRoot) 'src\native\windows-host\Cargo.toml'
    $match = [regex]::Match((Get-Content -Raw -LiteralPath $manifest),'(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"\s*$')
    if (!$match.Success) { throw 'The Windows Cargo package needs a semantic version.' }
    $match.Groups[1].Value
}

function Get-WindowsPackageRevision {
    $root = Split-Path $PSScriptRoot
    $revision = & git -C $root rev-parse HEAD
    if ($LASTEXITCODE -or $revision -cnotmatch '^[a-f0-9]{40}$') { throw 'Cannot determine the Windows package revision.' }
    $changed = & git -C $root status --porcelain -- src/native scripts installer
    if ($LASTEXITCODE -or $changed) { throw 'Commit the Windows, installer and build script changes before packaging.' }
    $revision
}

function Assert-WindowsNativeImage([string]$Path) {
    $stream=[IO.File]::OpenRead($Path)
    try {
        $image=[Reflection.PortableExecutable.PEReader]::new($stream)
        try {
            $pe=$image.PEHeaders
            if ($pe.CoffHeader.Machine -ne [Reflection.PortableExecutable.Machine]::Amd64 -or
                $image.HasMetadata -or $pe.PEHeader.CorHeaderTableDirectory.Size -ne 0) {
                throw "Expected a native Windows x64 image at $Path."
            }
            # A .NET single-file apphost is itself a native PE, with no CLR
            # header. Reject its bundle signature as well as managed DLLs.
            foreach ($section in $pe.SectionHeaders) {
                if ($section.Name -cne '.data') { continue }
                $bytes = $image.GetSectionData($section.VirtualAddress).GetContent()
                if ([Convert]::ToHexString([byte[]]$bytes).Contains('8B1202B96A612038727B930214D7A03213F5B9E6EFAE3318EE3B2DCE24B36AAE')) {
                    throw "A .NET apphost cannot be packaged as a native Windows client at $Path."
                }
            }
        } finally { $image.Dispose() }
    } finally { $stream.Dispose() }
}
