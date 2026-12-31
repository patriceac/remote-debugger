# Historical guest QA is independent of the Rust build and its test runner.
function Get-CompatibilityLabPath([string]$ArtifactPath, [switch]$LabOnly) {
    $hint = 'Run scripts/Build-CompatibilityLab.ps1 -PreviousClient <0.12.6 assembly directory> -Application <guest executable>.'
    if (!$ArtifactPath) {
        $base = Join-Path (Split-Path $PSScriptRoot) 'artifacts\compatibility'
        $current = Join-Path $base 'current.txt'
        if (!(Test-Path -LiteralPath $current -PathType Leaf)) { throw $hint }
        $id = [IO.File]::ReadAllText($current)
        if ($id -cnotmatch '^[0-9a-f]{32}$') { throw "Invalid compatibility payload ID. $hint" }
        $ArtifactPath = Join-Path $base $id
    }
    if (!(Test-Path -LiteralPath (Join-Path $ArtifactPath 'lab\RemoteDebugger.Lab.exe') -PathType Leaf)) { throw $hint }
    if (!$LabOnly -and !(Test-Path -LiteralPath (Join-Path $ArtifactPath 'release\RemoteDebugger.exe') -PathType Leaf)) {
        throw "The selected Lab has no guest application. $hint"
    }
    return (Resolve-Path -LiteralPath $ArtifactPath).Path
}

function Assert-CompatibilityUpdateFixtures([string]$Directory) {
    # This checked-in inventory identifies exact, publisher-signed acceptance
    # images. Do not trust a manifest or a certificate supplied by the archive.
    $inventory = Join-Path (Split-Path $PSScriptRoot) 'tests\RemoteDebugger.Lab\update-fixtures.json'
    foreach ($fixture in (Get-Content -LiteralPath $inventory -Raw | ConvertFrom-Json)) {
        $file = Join-Path $Directory $fixture.relativePath
        if (!(Test-Path -LiteralPath $file -PathType Leaf) -or
            (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -cne $fixture.sha256) {
            throw "Missing or incorrect archived fixture $($fixture.name). Run scripts/Build-UpdateFixtures.ps1 -Archive <signed fixture directory>."
        }
        $signer = [Security.Cryptography.X509Certificates.X509Certificate]::CreateFromSignedFile($file)
        try {
            if ($signer.GetCertHashString('SHA256') -cne $fixture.publisherSha256) { throw "Wrong archived fixture publisher for $file." }
        } finally { $signer.Dispose() }
    }
}
