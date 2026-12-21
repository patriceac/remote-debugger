#Requires -Version 7.0
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot)
try {
    & dotnet test tests/RemoteDebugger.Platform.Tests/RemoteDebugger.Platform.Tests.csproj -c Release --filter 'FullyQualifiedName~ControllerRosterTests|FullyQualifiedName~PrivateAccessTests|FullyQualifiedName~ProtectedSetupImportTests|FullyQualifiedName~InternetTransportTests.ExistingDevice'
    if ($LASTEXITCODE -ne 0) { throw 'Device migration tests failed.' }
    & npm --prefix relay test
    if ($LASTEXITCODE -ne 0) { throw 'Relay access tests failed.' }
} finally { Pop-Location }
