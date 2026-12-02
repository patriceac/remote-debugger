function Read-MobileControllerKeySha256 {
    param([string]$Path)

    if (!(Test-Path -LiteralPath $Path -PathType Leaf)) { return '' }
    $fingerprint = (Get-Content -LiteralPath $Path -Raw).Trim().ToUpperInvariant()
    if ($fingerprint -cnotmatch '^[A-F0-9]{64}$') {
        throw 'The approved mobile controller fingerprint must be a SHA-256 hash.'
    }
    return $fingerprint
}
