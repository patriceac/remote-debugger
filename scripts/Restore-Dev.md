# Restore my Remote Debugger development PC

Restore my existing signing identities, development tools, Windows client and Codex MCP for the signed-in Windows account. Leave my phone, live sessions and existing work alone. Don't create keys, build releases, publish anything or change support permissions.

## Recover the signing files first

Find this prompt and `RemoteDebugger-Dev-Recovery.rdbackup` together in **My Drive → Dev**. Use the latest matching pair, even if I supplied an old prompt. Check the synced folder under my Windows profile or download both from my private Google Drive to a private local folder. Offline, use the matching pair beside this file. GitHub isn't needed for this step.

Verify the archive with `Get-FileHash -Algorithm SHA256`. Expect `{{sha256}}`. Extract the PowerShell block below into a temporary local `Restore-Dev.ps1` using UTF-8 without a BOM, LF line endings and exactly one final LF. Verify its SHA-256 against `{{scriptHash}}`. Stop if either check fails or the helper looks unsafe.

Use PowerShell 7.4 or later, installing it from Microsoft if needed. Open a visible local terminal under my account and run `pwsh -NoProfile -File "<helper path>" -Action Restore -Directory "<folder containing both files>"`. Let me enter the backup password directly at the masked prompt. Never ask for secrets in chat, capture the terminal, enable transcripts, pass passwords as arguments or print private files.

After a successful restore, run the same command with `-Action Verify`. This checks the recovered files using Windows DPAPI without another password. Stop on any conflict or failed check. Never overwrite different identities. Confirm that future builds can refresh the backup in the synced `%USERPROFILE%\My Drive\Dev` folder. If sync is missing, flag it.

## Finish the setup

Keep my existing checkout and changes or clone `https://github.com/patriceac/remote-debugger.git` into a local development folder. Install only missing prerequisites. Check the repo for updates to these requirements. It uses Git, .NET SDK 8, Inno Setup, Node.js LTS with npm, JDK 17, Android SDK Platform 36 and Build Tools 36.0.0. Verify the tools and SDK paths. Use the repo's Gradle wrapper. Confirm that the local daily RD recovery check still points at this checkout. Reinstate it if missing, with failure-only notifications.

Use the latest `RemoteDebugger-MCP-Install.md` and `RemoteDebugger-MCP-Recovery.zip` in Dev to install and verify RD and MCP. Check the private Windows installer's signer against the restored publisher certificate. Let me handle Windows approvals and enter my original setup and admin passwords directly in RD. Preserve Codex settings. If any downloads are unavailable, finish the independent steps.

Report what passed, what remains, and whether I need to restart Codex, enable Drive sync or sign back in to GitHub or Cloudflare. Keep all secrets out of the report.

## Verified restore helper

```powershell
{{script}}
```
