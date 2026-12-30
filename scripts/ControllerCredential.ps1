function Get-ControllerCredentialArgument {
    $item = Get-Item -LiteralPath (Join-Path $env:LOCALAPPDATA 'RemoteDebugger\RemoteDebugger-Admin.rdadmin') -ErrorAction Stop
    if ($item.PSIsContainer -or $item.Length -gt 16384) { throw 'Invalid controller credential.' }
    $envelope = Get-Content -LiteralPath $item.FullName -Raw | ConvertFrom-Json -ErrorAction Stop
    if ($envelope.format -cne 'RemoteDebugger.ProtectedSetup.v1' -or
        $envelope.profileId -notmatch '^[a-f0-9]{32}$' -or
        [Convert]::FromBase64String($envelope.salt).Length -ne 16 -or
        [Convert]::FromBase64String($envelope.nonce).Length -ne 12 -or
        [Convert]::FromBase64String($envelope.tag).Length -ne 16 -or
        [Convert]::FromBase64String($envelope.ciphertext).Length -notin 1..8192 -or
        ($envelope.PSObject.Properties.Name | Where-Object { $_ -notin 'format','profileId','salt','nonce','ciphertext','tag' })) {
        throw 'Only an encrypted controller credential may be packaged.'
    }
    '/DAdminCredentialPath=' + $item.FullName
}
