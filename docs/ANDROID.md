# Remote Debugger for Android

Remote Debugger uses Android 13 or later. Android can control authorized Windows or Android devices over LAN, a saved WAN address, or the private relay. It can also receive support from enrolled Windows or Android controllers. Update both ends to 0.9.5 or later for private support.

Remote Debugger follows your preferred Android language and falls back to English
(United States) when no preferred language is supported. To select English
(United States) or French (France), open **Android Settings → Apps → Remote Debugger → Language**.

## Set up the phone

Choose **Add a phone** on the Windows Connection screen or on the approved
Android controller's Devices screen. Use **Share installer** if the other phone
needs the app. Its owner can open the link or scan the installer QR with the
regular camera. The download is valid once for 15 minutes. It contains no
controller activation file and grants no network access.

Open Remote Debugger on the phone. For an already paired phone, choose
**Settings → Pair this phone again**. Enter the six digits on the controller
within five minutes or tap **Scan QR code** in the phone app and scan the
controller’s QR within one minute. Check the four verification digits on
both screens before confirming.

Pairing defaults to **Receive support only**. Tap **Confirm pairing** to accept
that role. Allow notifications and enable touch control if needed. The phone
owner approves each new screen share.

## Approve a controller phone

Update the Windows administrator PC, the phone and receivers to 0.9.6 or later.
On the Windows confirmation screen, check **Allow this phone to control other devices**
and select **Confirm pairing**. Only the enrolled Windows administrator can grant
this role. Pairing from another phone can grant receive access only.

One phone can control devices at a time. Approving a different phone replaces
the previous controller and leaves the previous phone able to receive support.
To renew control, pair again with the same option checked. If the phone is reset
or replaced, pair it as a new phone. No files need to be exchanged.

Windows grants last 90 days. Access issued by a phone ends when the issuing
phone’s grant expires. An in-place update preserves the existing phone identity
and valid access. The relay checks the selected phone and its signing key even
for direct private connections. Removing a device from the group ends its access.

## Use the controller

- Tap an online device in **Devices** to connect. Enter a pairing code if asked.
  The phone remembers verified PCs after disconnect, even while the PC renews
  its relay invitation. Open **⋮** for the WAN address, removal, or **Wake**
  on an offline PC with saved Wake-on-LAN settings.
  In a Windows session, pinch to zoom, drag one finger to pan the view,
  or tap **Fit** to see the entire desktop. Swipe up or down with two
  fingers to scroll the window where the swipe starts. Tap to click
  directly under your finger, tap twice to double-click, or press and
  hold to right-click at that spot.
  Tap the Windows text area, then open **Keyboard**. The zoomed view
  pans to keep that spot visible. The phone's keyboard sends text, swipe
  typing, and voice dictation directly to the focused Windows app. Slide
  on the keyboard's spacebar to move the Windows caret left or right.
  To paste text from your phone, tap the destination on Windows and choose
  **Paste**. The phone sends Ctrl+V once Windows confirms the clipboard update.
  Tap the expand icon beside **Pause** for full screen. Returning from **Files**
  or **Tools** restores the zoom and position for that display.
- The status under the device name shows **LAN**, **WAN** or **Relay**. In the
  viewer it follows the actual screen stream. Input stays off while the viewer
  waits for video or recovers from an interruption. **Relay → WAN** appears for three
  seconds when the stream switches, then the status reads **Connected · WAN**.
  Android tries LAN and the saved **WAN address** first. If both fail, the
  phone can request a temporary port from a paired PC with [automatic WAN](INTERNET.md#automatic-wan-on-a-windows-pc)
  enabled. Without a saved or mapped address, it still tries the PC’s reported
  public IPv4 address on TCP 45832. The phone keeps the relay until it decodes a direct screen frame
  from the same verified device. It never saves an automatically reported address.
- **Files** opens the Windows workspace. **Back** retraces the folders you opened.
  Use **Select** to download several files or folders into one Android location.
  **Upload** accepts a file or a folder. Folder transfers require Windows
  Remote Debugger 0.8.2 or newer. Files are verified with SHA-256.
- **Tools** shows system, process, network, service and event diagnostics,
  support history, connection details, and Wake-on-LAN. Choose **Show raw JSON**
  below a summary to inspect the full response. Wake can send from
  the phone or from an already connected Windows device.
- **Pause** disconnects temporarily. Tap the device again to resume within its
  reconnect window. **End** revokes the session. Back returns from Files or Tools
  to the viewer, then to Devices with the current session still available.
  If the connection drops before the remote device confirms, the phone tells
  you when the action only completed locally. A requested lock still needs confirmation.
- With a 0.6.65 or newer receiver, open **More → Lock screen now** to lock the
  remote device. **Lock on disconnect** is off by default and remembered separately
  for each device. When enabled, a padlock appears on **Pause** and both
  **Pause** and **End** ask for confirmation before locking.
  Switching apps pauses the viewer and input. Neither that nor a network outage
  sends a lock request. If the receiver cannot confirm locking, the app warns you.
  Android requires touch control and may stop screen sharing when locked.

## Ask ChatGPT about a remote screen

On the controller phone, open **Settings → ChatGPT** or
**More → ChatGPT** in a Windows or Android session. Choose **Continue with ChatGPT**,
allow plan usage in the browser, then return to Remote Debugger. Eligible requests
use your ChatGPT plan. Tap the ChatGPT logo in the message bar to open settings.
Choose **Remote control** to change the mode or **Manage usage** to check your limits.

Sending a question shares your message, recent conversation and the full remote
display with OpenAI. Each step sends an updated screenshot. Scroll up to reread
your prompt and earlier explanations. Use Android **Back** to close the panel
and clear the conversation while keeping the remote session connected.
Share only screens you have permission to share.

- **Ask first** lets you review each action and its target before approving.
- **View only** allows screen questions without sending input.
- **Auto** is the default. It navigates, types and presses keys automatically. Only steps ChatGPT
  flags as sensitive, such as sending a message or deleting a file, require
  approval. Watch the remote screen while it works.

The phone remembers your choice. A session without input permission always uses
**View only** and leaves your preference intact. You can dictate your message
with your keyboard's microphone. Pinch to zoom or drag two fingers to move the
enlarged view without interrupting ChatGPT. It still sees the entire remote screen.
While ChatGPT works, the send arrow becomes a **Stop** square. Tap it to stop
the task and keep the conversation open. A manual tap on the remote screen or
leaving the viewer also stops further actions.
If the screen changes before an action is sent, the app waits locally for the
screen to settle. ChatGPT then retries that step with a fresh screenshot and
keeps your progress. Discarded proposals don't count toward the 12-step limit.
An approval applies only to the proposal you reviewed.
Check the screen before retrying any unconfirmed action.

## Receive support on a phone

Remote Debugger offers the touch-control guide on the receive screen after enrollment. Choose
**Open Accessibility**, turn on **Remote Debugger touch control**, and
return to the app to confirm setup. Choose **Later** to continue. The guide
returns on later visits if touch control is off on a phone set up to
receive support. You can also open it from **Receive support**.

For initial setup, open **Devices → Receive support** on the phone.
Allow notifications so you can see the active connection and stop it.
While waiting, nobody can see the screen. Once connected, a green dot
and the controller name appear at the bottom of **Devices**.

After setup, open Remote Debugger on the phone. An enrolled Windows or
Android controller can select the phone from **Take control** or
**Devices**. From 0.9.16, you can switch apps while waiting. Tap the
**Screen sharing request** notification to review the request, then approve
Android's screen-sharing prompt. **Stop waiting** or swiping Remote Debugger
away from Recents stops incoming requests.
The phone shows the connected controller and a notification with
**Stop sharing**. Either Stop sharing action ends the connection. Android's
screen-sharing indicator can also stop it. An active session keeps the receiving phone's screen
on across apps. Pausing or ending the session restores normal sleep behavior.
You can still lock the phone manually. Closing the Remote Debugger task ends the session.

When you control a phone from Windows, drags follow the mouse while you
hold the button. The phone streams up to 30 fps using hardware H.264
when available, with JPEG as a fallback. Quality adapts to the connection.
Windows remembers **Economy mode** for each device. On a relay connection
it limits the stream to 3 fps and lowers the data budget. Direct connections
use the normal budget, even when you leave Economy mode on.

On mobile data, the phone can also open a direct connection back to the
controlling Windows PC. After pairing, automatic WAN uses the PC's temporary
mapping and a one-use ticket for each connection. Windows checks the phone's
certificate before using the connection. The relay remains available if
the direct connection fails. Screen sharing still requires Android approval.

Both devices prove possession of their enrolled keys. The controller also presents its role authorization. Cloudflare issues a short-lived ticket bound to that controller and receiver, including for direct sessions.

When controlling a phone from another phone, tap, hold or swipe with one finger
to interact with the remote phone at any zoom level. Drag two fingers together
to move the enlarged view, or pinch and spread to zoom out and in. Two-finger
gestures stay on the controller, including while ChatGPT is open.
Swipe inward from a remote screen edge for Back, up from the bottom for
Home or hold for Overview, and down from the top for Notifications.
The viewer toolbar also offers Back, Home and Tasks. Open **More → Input** for
Notifications and Quick settings. Use the expand icon beside **Pause** to
hide the toolbar and the collapse icon to restore it.

The controllers first try a Wi-Fi route. On a relay connection they look
up the phone's public IPv4 address, then try the phone directly on TCP
45832. Routers that block incoming traffic may need a port mapping. The
private relay can carry the connection when direct access is unavailable.

## Update over the internet

**Settings** shows the installed version and the result of the signed update
check. **Relay economy mode** limits relay video to 3 fps.

Starting with 0.6.64, opening the enrolled app checks the private relay for a
newer release. No connection to a PC is required. The phone checks the download
against the published SHA-256, package name, version and installed signing
certificate. Versions before 0.6.78 ask you to confirm the update. Starting
with 0.6.78, Remote Debugger installs its own updates silently when Android
allows it. If Android asks, allow installs from Remote Debugger and confirm
the update. End any active or paused support session and reopen the app to
retry. Updating in place preserves enrollment.

## Build a signed APK

Run `./scripts/Build-Android.ps1` with Android SDK 36, Build Tools 36.0.0,
and a JDK supported by Gradle 8.11.1. The script reuses the release keystore
under `%LOCALAPPDATA%\RemoteDebugger-build\android-signing` and produces the
signed APK under `artifacts/android`. Keep that keystore to sign updates to
the installed app.

Set the Android version with `rdVersion` in `mobile/gradle.properties`. To publish
the Android release, authenticate Wrangler, install the relay dependencies and run

```powershell
./scripts/Build-Android.ps1 -Publish
```
Publication verifies both signed Android packages independently of Windows. Keep the signed 0.9.5 migration assets in `relay/android-release` until the last original Android device has migrated or been removed. Each later update requires an approved device signature.

Before installing an update, check the receiving device for a reserved session,
even if the phone is on its home screen. Use **End** on the
phone, or **End support** on the device if it is waiting for that phone to
reconnect. Wait until the device is ready for support, then update the APK and
connect again. The update preserves phone enrollment.
