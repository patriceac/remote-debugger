# Device enrollment and migration

## Existing devices

Install 0.9.5 in place under the same Windows account or update the installed Android app. Keep the application data. The existing TLS certificate identifies the device, including while it is offline. Upgrading ends older support sessions but keeps enrollment and valid controller grants. A lost or replaced private key needs explicit approval.

At the first signed request, Cloudflare compares the saved directory with the pre-deployment digest of the sorted certificate fingerprints. It preserves those members and previous removals. A mismatch blocks the import. Local history, LAN observations and registration attempts cannot add members. The relay requires a fresh signature from an approved device for private operations. Controllers also prove their role.

An old Android app can retrieve only the signed 0.9.5 transition installer and its metadata. This download contains no activation credentials. The bridge closes once all original Android devices have signed in or been removed. Later Android releases use device signatures. Older Windows receivers need the signed installer in place before they can accept private connections.

## New devices and re-enrollment

Use **Add a phone** on the PC or the approved controller phone. Verify the four digits before confirming. Only the Windows administrator can [grant or renew phone control](ANDROID.md#approve-a-controller-phone) during pairing.

On a new Windows receiver, install the private package. Read the device identity on that PC.

```powershell
RemoteDebugger.exe cli device-id
```

For a previously removed Windows profile, use `cli device-id --new` to request a replacement identity. Verify the fingerprint through a trusted channel. Run this command on an already approved Windows administrator PC.

```powershell
RemoteDebugger.exe cli approve-device --fingerprint <verified-64-hex-digits> --name <computer-name>
```

Reopen the receiver. A private installer supplies signed public network settings. Neither an installer nor a restored administrator credential enrolls a new device on its own.

## Maintaining the relay

The first deployment passes a local JSON file to `scripts/Build-Android.ps1 -Publish -RelayNamespace <file>`. It contains `RD_DIRECTORY_ID` for the existing Durable Object, `RD_GROUP_ID` for the existing signed mobile delegations and `RD_ROSTER_SHA256` for the one-time directory check. Compute the last value over sorted uppercase certificate fingerprints joined by commas, without a final newline. Verify the member list independently before rollout. Retain the same namespace on later deployments. Retire the old Worker access secrets after verifying the cutover.

## Developer recovery

On the enrolled build PC, run `./scripts/Dev-Recovery.ps1 -Action Initialize`
once in PowerShell 7.4 or newer. Keep the new password in a password manager.
The private Drive folder must already exist at `%USERPROFILE%\My Drive\Dev`.
The archive covers both signing identities and their generated passwords, the
approved phone fingerprint, and the encrypted phone, admin and relay setup files.
It excludes Windows logins, sessions and cloud account tokens.

The script uses PBKDF2-HMAC-SHA256 with one million iterations and a random salt,
then AES-256-GCM with a fresh nonce per write. Windows DPAPI protects the derived
key for unattended refreshes. The signed Windows, Android and MCP builds call
`-Action Refresh`. Run the same command after changing enrollment between builds.
Use `-Action Verify` to compare the authenticated records with the local files.

After reinstalling Windows, give Codex `RemoteDebugger-Dev-Restore.md` and leave
`RemoteDebugger-Dev-Recovery.rdbackup` alongside it. The embedded helper restores
the signing passwords under the new account's DPAPI protection and refuses to
overwrite conflicting files. Keep the original setup and admin passwords too.

## Verification

Run `scripts/Test-Security.ps1` for the isolated migration, proof and revocation tests. Check the signed client roster against the original fingerprints before distributing a release.
