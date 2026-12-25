#Requires -Version 7.0
param(
    [Parameter(Mandatory)][string]$SignedHelper,
    [Parameter(Mandatory)][ValidatePattern('^[0-9A-F]{64}$')][string]$ReleaseSha256,
    [Parameter(Mandatory)][ValidateCount(4,4)][ValidatePattern('^[A-Za-z0-9._-]+$')][string[]]$Computers
)
$ErrorActionPreference = 'Stop'
$directory = Join-Path $env:LOCALAPPDATA 'RemoteDebugger\WindowsMigration'
$name = 'RemoteDebugger-WindowsMigration'
$exe = Join-Path $directory 'RemoteDebugger.WindowsMigration.exe'
$publisher = (Get-AuthenticodeSignature -LiteralPath (Join-Path $env:ProgramFiles 'RemoteDebugger\RemoteDebugger.exe')).SignerCertificate
$signed = Get-AuthenticodeSignature -LiteralPath $SignedHelper
if (!$publisher -or $signed.SignerCertificate.Thumbprint -ne $publisher.Thumbprint -or $signed.Status -eq 'HashMismatch') {
    throw 'The migration utility must be signed by the installed publisher.'
}
if ((Test-Path -LiteralPath (Join-Path $directory 'plan.dpapi')) -or (Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue)) {
    throw 'Existing migration found.'
}
New-Item -ItemType Directory -Path $directory -Force | Out-Null
Copy-Item -LiteralPath $SignedHelper -Destination $exe
$account = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$user = New-ScheduledTaskPrincipal -UserId $account -LogonType Interactive -RunLevel Limited
$action = New-ScheduledTaskAction -Execute $exe -Argument '--run' -WorkingDirectory $directory
$trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 15)
$settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Minutes 25) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName $name -Principal $user -Action $action -Trigger $trigger -Settings $settings -Description 'Verify and update the four approved Remote Debugger PCs, then retire this task.' | Out-Null
try {
    $arm = Start-Process -FilePath $exe -ArgumentList (@('--arm', $ReleaseSha256) + $Computers) -WindowStyle Hidden -PassThru
    if (!$arm.WaitForExit(55000) -or $arm.ExitCode -ne 0) { throw 'Migration approval failed. Check status.json.' }
}
catch {
    Unregister-ScheduledTask -TaskName $name -Confirm:$false
    throw
}
Get-Content -LiteralPath (Join-Path $directory 'status.json')
Start-ScheduledTask -TaskName $name
