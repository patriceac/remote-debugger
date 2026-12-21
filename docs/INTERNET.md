# Internet support

Discovery queries LAN and the private relay together and prefers LAN results for the same certificate identity. Starting or resuming a protected session requires an online authorization check with the private relay, even on LAN or WAN. Direct session traffic still travels between the two devices. Connectivity prefers LAN, a saved WAN address, then a temporary mapping if enabled. HTTPS/WebSockets relay on port 443 remains the fallback. RPC, screen, input, updates and file transfers share the same pinned connection policy. Failed direct endpoints have a two-minute cooldown. Relay connections are reconsidered for direct routing once a minute and after network changes. Existing streams switch at their next safe connection boundary. No VPN, port forwarding or incoming firewall rule is required for relay use.

## Set up your devices

1. Run your personal `RemoteDebugger-<version>-Private-Setup.exe` on each new Windows device. It installs the single Program Files application, removes any legacy per-user copy, and embeds an encrypted `.rdrelay` setup for the current Windows user, including during silent installation. Enter your setup passphrase once in the Security window at first normal launch. Existing Windows devices can instead receive new credentials through [remote security migration](SECURITY_SETUP.md).
2. After setup and passphrase unlock, agents remain available for authorized support. Their **Support enabled** setting is ON and disabled. A controller receives support only when its editable setting is ON; it defaults OFF.
3. On a controller enrolled with the separate controller password, choose **Take control**, select the device and click **Connect**. Agents cannot obtain the device listing or initiate connections, even with the private-network password.

The installer also starts the app in the system tray when you sign in to Windows. Open it from the tray to enable support or take control. A normal Start menu launch opens the window immediately.

The installer contains passphrase-encrypted relay and pairing credentials. After successful unlock, the app remembers credentials with Windows DPAPI protection; it does not save the passphrase. The pairing secret is never uploaded to Cloudflare and is separate from the publisher's signing key. Possessing the installer alone no longer supplies usable connection credentials. Keep private installers and `.rdrelay` files out of public releases, repositories and logs, and use a strong passphrase against offline guessing.

Use the private installer for the normal setup and for relay configuration updates. The developer CLI can still import a `.rdrelay` profile for a portable build; this is not part of the app's setup flow.

Routing IDs remain internal and change between support sessions. **End support** revokes the current session. An agent becomes available with a new invitation. Switching a controller's **Support enabled** OFF removes its availability and blocks incoming access, including updates. Transient relay failures reconnect with backoff while the existing session grace period applies. If local support is provisioned, the agent also prepares its LAN listener and firewall rule.

`--loopback-only` disables internet registration. Importing a network setup file grants neither controller authority nor Windows administrator rights; the installed support helper still requires Windows provisioning.

### Automatic WAN on a Windows PC

Automatic WAN is on by default. Run this command on the receiving PC to check the setting. Use `off` to disable it or `on` to enable it again. The setting persists across updates.

```powershell
& "$env:ProgramFiles\RemoteDebugger\RemoteDebugger.exe" cli auto-wan status
```

After pairing through the relay, a Windows or Android controller can request a temporary route. The installed Windows support service checks that the active adapter uses the Private profile and limits the TCP 45832 exception to the registered app, local address and controller IPv4 observed by the relay. The PC requests a short lease using PCP, NAT-PMP or UPnP IGD. The controller checks the device identity on the assigned port and keeps the address out of saved settings.

Pausing, losing the session, disabling automatic WAN or ending support closes the exception and releases the router lease. If the gateway is unreachable, the lease expires. Public networks, missing IPv4 information, unsupported routers, upstream NAT or failed authentication can prevent direct access. The relay still works when automatic WAN is disabled. The installed app, support service and relay must all support automatic WAN.

### Manual direct WAN access

Select a device under **Take control**, enter its **WAN address (optional)** and click **Save**. `bedros.hd.free.fr` uses TCP 45832 and `bedros.hd.free.fr:55001` uses TCP 55001. Clear and save to remove this override. This controller remembers the setting by device certificate, including after restart or connection failure, and shares it with CLI/fleet connections. Relay discovery still supplies current private session invitations outside the LAN.

Reserve the receiving device's LAN IP and forward its fixed **external TCP port** to that device's **TCP 45832**. Several devices sharing a public IP need distinct external ports (55001 → device A:45832, 55002 → device B:45832). Enter the external port in the app. UDP 45833 is LAN discovery only. The app's permanent Windows firewall rules allow only `LocalSubnet`. A manual route needs an inbound TCP 45832 rule for the app permitting the intended remote source. Saving a WAN address does not change router or firewall rules. TLS pinning and private pairing apply on every route.

## CLI

```powershell
RemoteDebugger.exe cli internet-import --file RemoteDebugger-Internet.rdrelay
RemoteDebugger.exe cli discover
RemoteDebugger.exe cli pair --host RD-0123-4567-89AB-CDEF
```

Private internet pairing reads the installer secret from protected settings, without prompting for a code. The developer CLI exposes internal routing IDs for scripting; the GUI uses device names. LAN-only pairing still reads a code from standard input. `--data-root DIRECTORY` selects a settings directory for import, discovery and pairing. After pairing, the controller probes the authenticated agent's direct candidates and stores the selected endpoint alongside the relay fallback. The existing `sync`, `call`, `stream`, upload, and download commands use the protected saved connection automatically.

## Relay deployment

The `relay/` directory contains a Cloudflare Worker, one SQLite-backed Durable Object per invitation, and a private directory. Live discovery checks up to 32 recent routing IDs. Deploy into a Workers Free account. It needs no KV, R2, domain purchase, or paid plan enablement.

The protected Cloudflare relay maintains the authoritative list of devices for each private group at `/v1/roster`. It stores the name, platform, receiver certificate fingerprint and registration time. An authenticated controller replaces its cached membership after each successful sync, including when the list is empty. Each controller hides itself and checks availability separately. Connection routes and wake settings stay local.

Removing a device unpairs it across the private group once the relay accepts the request. The relay blocks its fingerprint, closes its tunnels and cancels pending pairing approvals. The visible list refreshes about every 20 seconds. Clients from 0.9.4 check active direct sessions about every 10 seconds and stop them if authorization expires during an outage. A temporary outage does not erase enrollment. Update both ends for direct connections.

The relay retains removed fingerprints and revocation cutoffs. It links the approved mobile controller key digest and grant expiry to the phone's receiver fingerprint on its first signed directory request. Re-enroll an Android receiver by approving a new QR or code request. Restoring controller rights requires a new administrator grant. On Windows, unlock the protected setup again to generate a new receiver identity. Removal leaves the group secret and Windows administrator recovery key unchanged.

```powershell
cd relay
npm ci
npm test
npm run check
npm run build
npx wrangler login
npx wrangler deploy
npx wrangler secret put ACCESS_KEY
```

Use a cryptographically random 32-byte key encoded as 64 hexadecimal characters. Store the same key in your private profile, alongside the deployed HTTPS origin:

```json
{
  "relayUrl": "https://YOUR-WORKER.YOUR-SUBDOMAIN.workers.dev",
  "accessKey": "YOUR_64_CHARACTER_RANDOM_HEXADECIMAL_RELAY_KEY",
  "pairingKey": "A_DIFFERENT_64_CHARACTER_RANDOM_HEXADECIMAL_KEY"
}
```

The account-connected Cloudflare plugin can upload the built `relay/dist/index.js` module with the same bindings, relay secrets and SQLite migrations instead of using Wrangler OAuth. `v1` creates sessions; `v2` adds the directory. Never upload `pairingKey` to the relay or put either secret in committed configuration. `/health` reports service/protocol readiness without revealing invitations or credentials. `ACCESS_KEY` is the legacy credential; `PROTECTED_ACCESS_KEY` serves the protected directory. During migration, both work in separate scopes. Remove `ACCESS_KEY` after every intended device is migrated. See [the security migration procedure](SECURITY_SETUP.md).

## Security and operating limits

Cloudflare carries opaque inner TLS records. J-PAKE authenticates a session-specific secret derived from the private installer key and invitation ID, with mandatory mutual confirmation bound to the endpoint certificate and controller executable hash. There is no fallback to six-digit pairing for a private internet agent. Each registration also has an independent random owner key so another relay user cannot take over its invitation. Reconnected registrations close the previous generation's channels. Unauthenticated controllers do not receive desktop data.

The relay limits an invitation to twelve concurrent request/stream channels, binary messages to 64 KiB and each channel to 16 MiB per second. Pending channels expire. WebSocket hibernation keeps idle connections inexpensive; payloads are never written to Durable Object storage. Discovery results are privately cached for up to five seconds and ended registrations are removed. Free-tier limits apply to the whole Cloudflare account. Requests can fail when that day's free quota is exhausted. Registered device count alone does not guarantee free operation: measure actual session duration and stream traffic.

Heartbeats reuse an authenticated channel while retaining the five-second interval and fifteen-second loss detection. Established TLS writes are combined into bounded WebSocket messages and flushed at protocol boundaries. Updates negotiate binary chunks, retaining base64 compatibility with older agents. Sustained relay failures use randomized exponential retry delays capped at five minutes. Normal minimization and hiding to the tray pause screen traffic without ending support. The enabled-by-default **Economy mode** option limits relay viewing to 1280 pixels wide at up to 3 FPS; direct LAN/WAN viewing retains its normal settings. Turn the option off for full relay viewing quality.

## Validation

Run `scripts/Test-Unit.ps1` and the Worker tests before building. `scripts/Build.ps1 -IncludeLab -Sign` produces the release and acceptance Lab. `scripts/Test-Internet.ps1` requests the broker's `InternetOnly` network and tests the actual release GUI and CLI through the deployed service: discovery by name, wrong-installer rejection, code-free connection, endpoint pinning, live desktop, file integrity, and revocation. Its private profile and release executable are separate immutable read-only inputs. The automated transport fixture explicitly enables support with `--enable-support`; `scripts/Test-InternetInstaller.ps1 -Demo` exercises the normal activation button with the user handling Windows approval. Tests never fall back to host execution or another network profile.

Two product processes in one isolated guest exercise the public relay path; this does not constitute a two-site ISP or corporate-proxy compatibility test.

For a user-operated host-to-VM demo, `scripts/Test-InternetInstaller.ps1 -Demo -LeaveRunning` validates tray startup and records the live connection, then leaves it available until the client exits or the broker's two-hour execution deadline. The running demo is live application evidence, not a completed cleanup qualification.
