# Getting started

The [Windows Rust trial](../README.md#windows-rust-trial-0127) requires the receiving Windows user to be signed in and unlocked. The instructions below for sign-in after restart and **Update all devices** apply to earlier published clients. The trial can check the signed feed and display update status. It cannot distribute its own build.

For internet access, use the personal **Private-Setup** installer on each device. It configures the relay automatically; follow [internet support](INTERNET.md) to connect. If the relay is unavailable, the private setup can fall back to LAN discovery after local support/firewall provisioning.

The app automatically uses the Windows display language: French, English or Spanish, with English for other languages. Open **Settings** in the sidebar to change **Theme** or select **System default**, **English**, **Français** or **Español** under **Language**. Changes apply immediately, keep the current session and are remembered next time. Each device selects its own preferences. The instructions below use the English labels. Windows builds can differ once both devices support mixed-version sessions.

1. On each Windows device, run the installer for a machine-wide Program Files installation, or copy and launch the portable `RemoteDebugger.exe`. The installer removes any legacy per-user installation and needs one administrator approval. Launch Remote Debugger on the receiving device. **Give control** is the default: the agent starts automatically and displays a six-digit code and its remaining validity. Leading zeroes are significant. The code changes every five minutes until paired.
2. Setup automatically requests Windows elevation and installs the support helper. Agents show **Support enabled** ON and disabled, and **Take control** disabled. A controller requires the setup controller checkbox and controller password; its receiving setting defaults OFF. Turn **Support enabled** ON only when that controller should receive support, including administrator operations. The application does not change a Public network to Private.
3. On an enrolled controller choose **Take control**. Eligible nearby devices appear automatically. Select the receiving device, or enter its IP address if discovery is unavailable. Receiving support may remain OFF on the initiating controller.
4. Enter the receiving device's code and press Enter or **Connect**. Pairing authenticates the encrypted connection using the code, and subsequent connections pin that identity.
5. **Remote screen** opens as soon as the receiver is ready. An older Windows receiver that still requires identical builds may need one signed update and restart before support can begin.

The agent uses TCP 45832 and UDP 45833 on the local subnet. For private internet sessions, the relay is used for discovery and pairing, then a reachable LAN or public TCP 45832 endpoint is preferred for the rest of the session; the relay remains the fallback. No router configuration, port forwarding, or Internet service is needed when the relay is used.

Launching Remote Debugger again brings the existing desktop window forward, including from the system tray. Navigation buttons do not change the device's authorization role.

## During support

**Share clipboard** synchronizes new text copied while connected. Reconnecting, including after a reboot, starts a fresh baseline; text copied before or during a disconnection is not replayed. Turn the checkbox off to pause sharing.

Drag files or folders between Explorer and the **Files** pane, or over an Explorer folder or desktop visible in **Remote screen**. Copies preserve sources and empty folders. Desktop drops retain their drop point and position the copied icons after verification, using the remote desktop's icon layout. The transfer window shows progress and verification; use **Cancel** and **Resume** for queued uploads, or drag the same selection again to resume a download. Existing destination files require replacement confirmation. Virtual Explorer drags currently support up to 10,000 entries and relative paths shorter than 260 characters; filesystem links are rejected.

With private sign-in-screen support, **Restart remote device** opens the restart dialog. Use **Change saved sign-in** to save or replace the Windows password or PIN for the registered account. The controller encrypts it locally for that device and account. A saved sign-in restores the desktop if Windows was unlocked when the restart began. If the device was locked or there is no usable saved credential, the viewer waits at Windows sign-in. The live stream continues on the same connection when the desktop is ready. To open the restart dialog for the current authenticated device from a local launcher, use `RemoteDebugger.exe --restart-connected COMPUTERNAME`.

On setups without private sign-in-screen support, eligible local Windows accounts have an option to enter their password for one automatic sign-in after restart. The controller waits up to one hour, shows confirmed stages and a countdown, and lets you stop waiting at any time. **Shut down device** also confirms the named device and provides a short cancellation window. Windows can wait for applications with unsaved work. A lost connection alone does not confirm physical power-off.

Incident reports and relevant logs are created automatically and retained locally for 30 days. Codex can read the controller's reports after disconnection when you request an investigation. Clipboard text and sign-in passwords are excluded. There are no scheduled follow-ups.

The header shows connection state. **LIVE** appears only while fresh frames arrive. The viewer enables mouse and keyboard by default; click inside it to direct input to the remote desktop. Moving focus away returns keyboard input to the local device. Changing pages, lost connection, target changes, and termination release held input. The monitor selector changes the viewed desktop. **Ctrl+Alt+Del** and **Full screen** are at the right of the toolbar. Secure-desktop prompts and Ctrl+Alt+Delete remain Windows-controlled.

When the authenticated client runs the same build as the controller, the update button is disabled and reads **✓ Client up to date**. An enrolled update administrator can install strictly newer releases. In private support, **Update all devices** updates online older clients and shows each device's version, status, bar and ETA. Busy or offline devices can be retried later. A newer device version blocks an older controller from starting the batch.

**Advanced tools → Processes** loads CPU, memory and process measurements after connection. Click a column header to sort; click again to reverse direction. Unavailable values remain unavailable instead of appearing as zero. CPU values represent total logical-processor capacity. **Files** loads the remote workspace and storage information automatically, supports typed sorting, and keeps the current directory separate from the selected file.

The close button hides the application in the system tray and keeps the session running. **Open** restores it; the controller resumes its live view. **End support** revokes the session, cancels work and releases the temporary sleep request. An agent remains available for a new authorized session with a fresh code or invitation. Switching a controller's **Support enabled** OFF also blocks incoming reconnection. A lost connection has a ten-minute reconnect grace period. Saved Windows power settings are never modified.

All three tables (available devices, processes and files) save column widths and order independently. Drag headers to reorder them, drag their edges to resize them, or double-click an edge to fit its contents. The layout survives closing/reopening the program and adapts to Windows display scaling.

The mouse and keyboard checkbox is your preference. Temporary input errors do not uncheck it: the separate input status explains whether control is waiting for focus, a fresh frame, or reconnection. Pending mouse movements are combined so a slow connection does not build up a long pointer backlog.

## ChatGPT on the Windows controller

On **Remote screen**, click **ChatGPT** and choose **Continue with ChatGPT**. Sign in through your browser and approve plan access. Sending a request shares your message and the remote screen with OpenAI. ChatGPT checks a fresh screenshot after each action. Eligible requests use your ChatGPT allowance or available credits.

Click the ChatGPT logo beside the prompt for account settings, usage and control modes. **Auto** is the default and asks only for steps ChatGPT flags as sensitive. **Ask first** requires approval for each action. **View only** disables actions. Windows remembers your choice on this PC and enforces view-only access when remote input is off.

The square stops the task and keeps the conversation. Manual remote input also stops the task. Press **Esc** or click **ChatGPT** again to close and clear the chat while staying connected.

## Files and diagnostics

In **Files**, enter a full remote folder path and click **Go** (or press Enter), or double-click folders in the list. **Upload file** sends a local file into the open remote folder; **Upload folder** sends a local folder's contents there, preserving subfolders. Select a remote file and click **Download** to choose where to save it on this device. The transfer area shows percentage, bytes, speed and ETA (for the whole selection when uploading a folder), followed by verification. **Cancel** pauses the transfer; repeat it to resume. Files must be accessible to the receiving Windows user. Transfers verify the complete SHA-256 before replacing their destination.

The assisted device also shows progress on **Give control** during application updates and incoming or outgoing files. File transfers identify the current filename and show speed and ETA; completed incoming files are marked as verified.

The **Connection** page shows the selected device’s live route and recent connection errors. Open **Advanced tools → Diagnostics** during a support session for process details, event and service information, Remote Debugger verification and intervention history. `maintenance.status` reports helper availability.

See [the CLI reference](CLI.md) for automation and [the validation record](VALIDATION.md) for the behavior actually exercised in isolated Release tests.
