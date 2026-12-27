# Windows maintenance

On an authorized Windows controller, select a PC and open **… → Maintenance**. Both new operations use the private relay. They work without a support connection. The target needs the enrolled 1.1.0 or later updater. First upgrade older receivers through the normal Windows feed or the signed installer.

## Software

Choose a saved package, **Search WinGet**, or **Browse**. Review the publisher and exact release, then choose **Add to catalog**. The private network retains that artifact. Adding it does not install it. Verify the PC and Windows account before choosing **Install**. A different user signing in cannot receive the order.

- WinGet searches the official community source. Review downloads one exact user-scope x64 installer and checks its SHA-256. Source and package agreements are never accepted automatically.
- Browse accepts signed per-user MSIs, signed MSIX packages and verified user-capable Inno installers. The local Inno reader recognizes setup data 7.0.0.3. WinGet can also identify user-scope Inno and NSIS packages. Unsupported or unverifiable installers are rejected.
- Each entry is immutable. Add a newer installer to offer its new version. Select an older entry to remove it when no job needs it. Limits are 512 MiB per file, 768 MiB total and 128 entries. Incomplete uploads are reclaimed after 24 hours of inactivity.
- The worker uses the original non-elevated Windows account. It rechecks the signed order, manifest, publisher and file hash before launching with fixed options. It asks for no restart or forced close. Third-party installers control their own behavior. Use installers you trust and have permission to distribute.
- The dedicated Solitaire release installs beside an active game. **Awaiting next launch** means installation finished. First-frame confirmation activates the release and retires the previous game files. Saved games stay in the user's separate library.

## Remote Debugger

**Repair** reapplies the signed feed release and restores the support service when possible. **Roll back** uses the verified previous local pair, holds the reverted release and requires a matching current version. Active support defers either action. Recovery requires network access, the independent updater, its enrollment and a trustworthy local configuration. Losing those still requires a local repair.

Administrator-signed orders expire after seven days. Check status with `cli maintenance-status`. Use `cli maintenance-cancel --id <job-id>` to cancel your own queued or waiting job. The relay accepts no install commands, paths or executable URLs from a catalog record.
