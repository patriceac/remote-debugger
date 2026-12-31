using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public static class Program
{
    // Unknown switches otherwise fall through to a normal workspace launch.
    internal static bool RetiredPanelRequest(string[] args) => args.Any(a =>
        a.StartsWith("--trial-support-settings", StringComparison.OrdinalIgnoreCase) ||
        a.StartsWith("--trial-maintenance-dialog", StringComparison.OrdinalIgnoreCase));

    [STAThread]
    public static int Main(string[] args)
    {
        if (RetiredPanelRequest(args)) return 2;
        if (args.Any(a => a.StartsWith("--sync-support-preference", StringComparison.OrdinalIgnoreCase)))
        {
#if RD_NATIVE_DESKTOP
            return args is ["--sync-support-preference"] ? UnattendedSupport.SyncPreference() : 2;
#else
            return 2;
#endif
        }
        if (SupportInstaller.UpdateGuard.TryOpenTrialDesktop(args)) return 0;
        if (args is ["--startup"] && NativeStandby.StartTray()) return 0;
        if (args is ["--restore-standby"] && NativeStandby.Trial) return SupportInstaller.UpdateGuard.RestoreStandby();
        if (args is ["--check-standby"] && NativeStandby.Trial) return SupportInstaller.UpdateGuard.Preflight();
        if (args is ["--user-software", var jobId]) return (int)UserSoftware.RunAsync(jobId).GetAwaiter().GetResult();
        if (args is ["--recover-update"]) return SupportInstaller.UpdateGuard.Recover();
        if (args is ["--installer-begin-upgrade" or "--installer-commit-upgrade" or "--installer-abort-upgrade", var owner] &&
            int.TryParse(owner, out int pid)) return SupportInstaller.UpdateGuard.Installer(args[0], pid);
        if (args.Length is 1 or 2 && args[0] == "--installer-check-upgrade")
            return SupportInstaller.CheckUpgradeAsync(args.Length == 2 ? args[1] : null).GetAwaiter().GetResult();
        if (args is ["--support-refresh-launch", var signal, var transaction])
            return SupportInstaller.LaunchServiceRefresh(signal, transaction);
        if (args is ["--support-refresh-worker", var path, var update])
            return SupportInstaller.RefreshServiceAfterSignal(path, update);
        if (args.Length == 1 && args[0] == "--platform-service") return SupportService.Run();
        if (args is ["--windows-sharing", var scope, var choice, var language]) return WindowsSharing.Confirm(scope, choice, language);
        if (args is ["--presence-tray", var trayPipe]) return ConsoleShare.Run(trayPipe, presenceTray: true);
        if (args is ["--share-desktop", var pipeName]) return ConsoleShare.Run(pipeName);
        if (args.Contains("--unattended-agent")) return UnattendedSupport.RunAsync().GetAwaiter().GetResult();
        if (args.Length == 2 && args[0] == "--support-provision") return SupportInstaller.ExecuteElevated(args[1]);
        if (args.Length == 2 && args[0] == "--installer-provision-request") return SupportInstaller.WriteInstallerProvisionRequest(args[1]);
        if (args.Length == 2 && args[0] == "--installer-ensure-support") return SupportInstaller.EnsureSupportFromInstaller(args[1]);
        if (args.Length == 1 && args[0] == "--installer-shutdown") return SupportInstaller.StopForInstaller();
        if (args.Length == 1 && args[0] == "--installer-user-cleanup") return SupportInstaller.PrepareOriginalUser();
        if (args.Length == 1 && args[0] == "--installer-user-startup") return SupportInstaller.CreateOriginalUserStartup();
        if (args.Length == 1 && args[0] == "--support-uninstall") return SupportInstaller.UninstallSupport();
        if (args.Length == 1 && args[0] == "--support-refresh") return SupportInstaller.RefreshService();
        if (args.Length == 2 && args[0] == "--support-refresh-launch") return SupportInstaller.LaunchServiceRefresh(args[1]);
        if (args.Length == 2 && args[0] == "--support-refresh-worker") return SupportInstaller.RefreshServiceAfterSignal(args[1]);
        if (args.Length == 2 && args[0] == "--elevated-job") return ElevatedJob.ExecuteAsync(args[1]).GetAwaiter().GetResult();
        if (args.Length == 2 && args[0] == "--ui-job") { Forms.Application.SetHighDpiMode(Forms.HighDpiMode.PerMonitorV2); return UiAutomationJob.Execute(args[1]); }
        if (args.Length > 0 && args[0] == "cli")
        {
            Native.AttachConsole(uint.MaxValue);
#if RD_NATIVE_DESKTOP
            if (SupportInstaller.UpdateGuard.TryTrialQuery(args) is int status) return status;
#endif
            return CliAsync(args.Skip(1).ToArray()).GetAwaiter().GetResult();
        }
        return RunClient(args);
    }

    // Desktop workers return above without resolving the main window and installer UI.
    private static int RunClient(string[] args)
    {
        int languageIndex = Array.IndexOf(args, "--ui-language");
        string? languageOverride = languageIndex >= 0 && languageIndex + 1 < args.Length ? args[languageIndex + 1] : null;
        int rootIndex = Array.IndexOf(args, "--data-root");
        string? dataRoot = rootIndex >= 0 && rootIndex + 1 < args.Length ? args[rootIndex + 1] : null;
        UiCulture.Initialize(languageOverride ?? LanguagePreference.Load(dataRoot ?? Vault.DefaultRoot));
        ApplicationConfiguration.Initialize();
        AppTheme.SetPreference(ThemePreference.Load(dataRoot ?? Vault.DefaultRoot));
        if (args.Length == 2 && args[0] == "--restart-connected" && !string.IsNullOrWhiteSpace(args[1]))
        {
            using var activeRestart = new Mutex(true, @"Local\RemoteDebugger.AttendedRestart", out bool ownsRestart);
            if (!ownsRestart) return 2;
            using var attended = new MainForm(startAgent: false) { AttendedRestartTarget = args[1] };
            Forms.Application.Run(attended); return 0;
        }
        bool startInTray = WindowLifetime.StartInTray(args);
        if (args.Contains("--admin-setup") || !startInTray &&
            File.Exists(new UpdateAdminStore(dataRoot ?? Vault.DefaultRoot).PendingPath))
        {
            var admin = new UpdateAdminStore(dataRoot ?? Vault.DefaultRoot);
            if (!admin.IsAdmin)
            {
                if (!File.Exists(admin.PendingPath)) return 1;
                using var setup = new AdminSetupForm(dataRoot ?? Vault.DefaultRoot);
                if (setup.ShowDialog() != Forms.DialogResult.OK) return 1;
            }
        }
        WaitForProvisioningParent(args);
        string? startupPreparationError = null;
        if (!args.Contains("--loopback-only"))
        {
            try
            {
                // Resolve an already-provisioned portable launch before any
                // window displays a code belonging to the departing process.
                if (SupportPlatform.TryRelaunchManagedAgentAsync(args).GetAwaiter().GetResult()) return 0;
            }
            catch (Exception ex) { startupPreparationError = ex.Message; }
        }
        bool loopbackOnly = args.Contains("--loopback-only");
        bool silentStartup = startInTray || args.Contains("--resume-restart");
        // A personal shortcut must yield before taking the status tray's instance lock.
        if (!loopbackOnly && args.Contains("--startup") && UnattendedSupport.UsesMachineReceiver(dataRoot ?? Vault.DefaultRoot))
            return 0;
        using var instance = SingleInstance.ForCurrentSession(loopbackOnly, dataRoot);
        if (!instance.TryAcquire())
        {
#if RD_NATIVE_DESKTOP
            // The native workspace owns only the GUI. A broker-launched,
            // registered receiver must still be able to attach its user pipe.
            if (silentStartup && startupPreparationError == null && ConsoleShare.RegisteredLaunch(args, Vault.DefaultRoot))
                return ConsoleShare.RunRegisteredReceiver();
#endif
            // Windows startup must not surface an already-running workspace.
            if (silentStartup) return 0;
            if (instance.ActivateExistingAsync().GetAwaiter().GetResult()) return 0;
            // Recover if the owner exited or crashed while activation was attempted.
            if (!instance.TryAcquire()) return 1;
        }
        bool controllerOnly = args.Contains("--controller");
        if (NativeStandby.Installed && !loopbackOnly && !silentStartup) NativeStandby.StartTray();
        if (!loopbackOnly)
        {
            int trial = Array.IndexOf(args, "--update-transaction");
            if (trial >= 0)
            {
                try
                {
                    if (trial + 1 >= args.Length || !args.Contains("--resume-update")) return 2;
                    SupportPlatform.PrepareUpdateTrialAsync(args[trial + 1]).GetAwaiter().GetResult();
                }
                catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Update trial failed: " + ex.GetType().Name); return 2; }
            }
            else
            {
                if (string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase))
                {
                    if (SupportPlatform.ReplacementPendingAsync().GetAwaiter().GetResult()) return 2;
                    UpdateTrial.FinalizeProfile(dataRoot ?? Vault.DefaultRoot);
                }
                try { UnattendedSupport.ClaimDesktopAsync(dataRoot ?? Vault.DefaultRoot).GetAwaiter().GetResult(); }
                catch (Exception ex) { startupPreparationError = ex.Message; }
            }
        }
        var form = new MainForm(!controllerOnly, dataRoot, loopbackOnly, startupPreparationError, languageOverride,
            enableSupport: args.Contains("--enable-support") || args.Contains("--resume-update") || args.Contains("--resume-restart"), startInTray: startInTray);
        form.Shown += (_, _) => instance.StartListening(form.ActivateExistingWindow, form.LocalCommandAsync);
        if (args.Contains("--security")) form.Shown += (_, _) => form.BeginInvoke(form.ShowSecuritySetup);
        SupportPlatform.ManagedRelaunchRequested += () =>
        {
            if (!form.IsDisposed && form.IsHandleCreated) form.BeginInvoke(Forms.Application.Exit);
        };
        int transactionIndex = Array.IndexOf(args, "--update-transaction"), ticketIndex = Array.IndexOf(args, "--resume-update");
        if (transactionIndex >= 0 && transactionIndex + 1 < args.Length && ticketIndex >= 0 && ticketIndex + 1 < args.Length)
        {
            string transactionId = args[transactionIndex + 1], ticket = args[ticketIndex + 1];
            form.Shown += async (_, _) =>
            {
                Exception? last = null;
                DateTimeOffset deadline = DateTimeOffset.UtcNow.AddSeconds(SupportOperationTimeouts.UpdateStartupHealthReportSeconds);
                while (!form.IsDisposed && DateTimeOffset.UtcNow < deadline)
                {
                    try
                    {
                    if (form.AgentNetworkReady && form.Agent is { IsListening: true, Paired: true } agent && agent.Session.HasPaired)
                        {
                            await SupportPlatform.ReportStartupHealthyAsync(transactionId, ticket);
                            return;
                        }
                    }
                    catch (Exception ex) { last = ex; }
                    await Task.Delay(500);
                }
                System.Diagnostics.Trace.WriteLine("Update startup health report failed before the listener became ready: " + last?.Message);
            };
        }
        Forms.Application.Run(form); return 0;
    }

    private static void WaitForProvisioningParent(string[] args)
    {
        int index = Array.IndexOf(args, "--wait-for-process-exit");
        if (index < 0 || index + 2 >= args.Length || !int.TryParse(args[index + 1], out int pid) || !long.TryParse(args[index + 2], out long startTicks)) return;
        try
        {
            using var parent = System.Diagnostics.Process.GetProcessById(pid);
            if (parent.StartTime.ToUniversalTime().Ticks != startTicks) return;
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(45));
            parent.WaitForExitAsync(timeout.Token).GetAwaiter().GetResult();
        }
        catch (ArgumentException) { }
        catch (OperationCanceledException) { throw new TimeoutException("The provisioning source application did not exit; managed launch was cancelled to avoid a duplicate agent listener."); }
    }

    private static async Task<int> CliAsync(string[] args)
    {
        using var ct = new CancellationTokenSource(); Console.CancelKeyPress += (_, e) => { e.Cancel = true; ct.Cancel(); };
        string Option(string key, string fallback = "") { int i = Array.IndexOf(args, key); return i >= 0 && i + 1 < args.Length ? args[i + 1] : fallback; }
        try
        {
            string verb = args.FirstOrDefault() ?? "help", config = Option("--connection", RemoteClient.DefaultPath);
            if (verb == "check-video")
            {
                try { FfmpegRuntime.EnsureAvailable(); return 0; }
                catch (Exception ex) { Console.WriteLine(ex.GetBaseException().Message); return 1; }
            }
            if (verb is "catalog-list" or "catalog-search" or "catalog-review" or "catalog-add" or "catalog-remove")
            {
                var admin = new MaintenanceClient(Option("--data-root", Vault.DefaultRoot));
                var result = await admin.CatalogCommandAsync(verb, Option("--query"), Option("--file"),
                    Option("--winget"), Option("--version"), Option("--id"), ct.Token);
                Console.WriteLine(Json.Text(result));
                return 0;
            }
            if (verb == "maintenance-check-local")
            {
                string root = Vault.DefaultRoot;
                var admin = new UpdateAdminStore(root);
                admin.RequireController();
                var fingerprint = AgentServer.StoredFingerprint(root) ?? throw new InvalidOperationException("No local identity.");
                var updater = File.ReadAllText(WindowsFeed.Enrolled);
                var rows = await UpdaterEnrollment.StatusAsync(root, ct.Token);
                if (!rows.EnumerateArray().Any(row => row.Str("fingerprint") == fingerprint && row.Str("updater") == updater))
                    throw new InvalidOperationException("No matching local updater.");
                var peer = new Peer(Environment.MachineName, "127.0.0.1", 45832, fingerprint);
                var local = RemoteClient.ForDiscoveredPeer(peer, root, directOnly: true);
                var data = await local.AdminRequestAsync("admin.checkNow", ct.Token, new { updater });
                Console.WriteLine(Json.Text(new { ok = true, data }));
                return 0;
            }
            if (verb is "maintenance-status" or "maintenance-repair" or "maintenance-rollback" or "maintenance-install" or "maintenance-cancel")
            {
                var admin = new MaintenanceClient(Option("--data-root", Vault.DefaultRoot));
                var result = await admin.CommandAsync(verb, Option("--device"), Option("--account"),
                    Option("--package"), Option("--id"), ct.Token);
                Console.WriteLine(Json.Text(result));
                return 0;
            }
            if (verb == "updater-status")
            {
                var devices = await UpdaterEnrollment.StatusAsync(Option("--data-root", Vault.DefaultRoot), ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, devices }));
                return 0;
            }
            if (verb == "device-id")
            {
                var root = Option("--data-root", Vault.DefaultRoot);
                if (args.Contains("--new") && InternetSettings.Load(root) is { } profile && PrivateAccess.IsRemoved(root, profile))
                    PrivateAccess.Reactivate(root, profile);
                var fingerprint = AgentServer.StoredFingerprint(root)
                    ?? throw new InvalidOperationException("Start the receiver to create this device's identity.");
                Console.WriteLine(Json.Text(new { name = Environment.MachineName, fingerprint }));
                return 0;
            }
            if (verb == "approve-device")
            {
                var device = new ControllerRoster.Row(Option("--fingerprint"), Option("--name"), "windows");
                await ControllerRoster.ApproveAsync(Option("--data-root", Vault.DefaultRoot), device, ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, device }));
                return 0;
            }
            if (verb == "wake")
            {
                new UpdateAdminStore(Option("--data-root", Vault.DefaultRoot)).RequireController();
                var sent = await WakeOnLan.SendAsync(Option("--mac"), Option("--address"), int.Parse(Option("--port", "9")), ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, data = sent }));
                return 0;
            }
            if (verb == "admin-import")
            {
                new UpdateAdminStore(Option("--data-root", Vault.DefaultRoot)).Import(Option("--file"));
                Console.WriteLine(Json.Text(new { ok = true, staged = true })); return 0;
            }
            if (verb == "admin-status")
            {
                bool isAdmin = new UpdateAdminStore(Option("--data-root", Vault.DefaultRoot)).IsAdmin;
                Console.WriteLine(Json.Text(new { ok = true, isAdmin })); return isAdmin ? 0 : 1;
            }
            if (verb == "admin-disable")
            {
                bool changed = new UpdateAdminStore(Option("--data-root", Vault.DefaultRoot)).Disable();
                Console.WriteLine(Json.Text(new { ok = true, isAdmin = false, changed })); return 0;
            }
            if (verb == "auto-wan")
            {
                string root = Option("--data-root", Vault.DefaultRoot);
                switch (args.ElementAtOrDefault(1))
                {
                    case "on": AutomaticWan.SetEnabled(root, true); break;
                    case "off": AutomaticWan.SetEnabled(root, false); break;
                    case "status": break;
                    default: throw new ArgumentException("Use auto-wan on, off or status on the receiving PC.");
                }
                Console.WriteLine(Json.Text(new { ok = true, enabled = AutomaticWan.Enabled(root) })); return 0;
            }
            if (verb == "network-profile")
            {
                var profile = NetworkProfile.Create(Option("--data-root", Vault.DefaultRoot));
                await File.WriteAllBytesAsync(Option("--file"), JsonSerializer.SerializeToUtf8Bytes(profile, Json.Options), ct.Token);
                Console.WriteLine(Json.Text(new { ok = true }));
                return 0;
            }
            if (verb == "internet-import")
            {
                InternetSettings.Import(Option("--file"), Option("--data-root", Vault.DefaultRoot));
                Console.WriteLine(Json.Text(new { ok = true, configured = true })); return 0;
            }
            if (verb == "platform-status")
            {
                var status = await SupportPlatform.GetStatusAsync(ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, status, receipt = SupportPlatformPaths.ProvisioningReceiptPath }));
                return 0;
            }
            if (verb == "platform-provision")
            {
                var status = await SupportPlatform.ProvisionAsync(ct.Token);
                Console.WriteLine(Json.Text(new { ok = status.Provisioned, status, receipt = SupportPlatformPaths.ProvisioningReceiptPath }));
                return status.Provisioned ? 0 : 1;
            }
            if (verb == "discover")
            {
                string root = Option("--data-root", Vault.DefaultRoot);
                new UpdateAdminStore(root).RequireController();
                var settings = InternetSettings.Load(root);
                var found = await DiscoverPeersAsync(settings,
                    deadline => Discovery.FindAsync(2500, ct.Token, root, deadline),
                    (current, token) => current.FindAsync(token, root), ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, peers = found.Peers, usedLanFallback = found.UsedLanFallback })); return 0;
            }
            if (verb == "pair")
            {
                string fingerprint = Option("--fingerprint"); if (fingerprint.Length != 0 && fingerprint.Replace(":", "").Length != 64) throw new ArgumentException("When supplied, --fingerprint must be a SHA-256 certificate fingerprint.");
                string root = Option("--data-root", Vault.DefaultRoot), address = Option("--host");
                var settings = InternetSettings.Load(root);
                var nearby = await Discovery.FindAsync(1500, ct.Token, root);
                var peer = nearby.FirstOrDefault(p => string.Equals(p.Host, address, StringComparison.OrdinalIgnoreCase) || string.Equals(p.SupportId, address, StringComparison.OrdinalIgnoreCase));
                if (peer != null && fingerprint.Length > 0 && !Safety.Equal(peer.Fingerprint, fingerprint.ToUpperInvariant().Replace(":", "")))
                    throw new System.Security.Authentication.AuthenticationException("The selected device's identity changed.");
                peer ??= new Peer(address, address, int.Parse(Option("--port", "45832")), fingerprint, Option("--support-id", InternetSettings.IsSupportId(address) ? address : ""));
                if (settings != null && peer.SupportId.Length == 0) throw new InvalidOperationException(UiText.PrivateLanPeerNeedsUpdate);
                var client = new RemoteClient(InternetSettings.Target(peer, root)) { AdminRoot = root };
                string secret = settings == null ? (await Console.In.ReadLineAsync(ct.Token) ?? "").Trim() : "";
                await client.PairAsync(secret, ct.Token);
                if (client.Connection.RelayUrl.Length > 0)
                {
                    try
                    {
                        var candidates = await client.GetDirectEndpointsAsync(ct.Token);
                        await client.TryPreferDirectAsync(candidates, ct.Token);
                    }
                    catch (OperationCanceledException) when (!ct.IsCancellationRequested) { }
                    catch (Exception) when (!ct.IsCancellationRequested) { }
                }
                client.Save(config);
                Console.WriteLine(Json.Text(new { ok = true, paired = true, connection = config })); return 0;
            }
            if (verb == "help")
            {
                Console.WriteLine("RemoteDebugger cli auto-wan on|off|status [--data-root DIRECTORY] (receiving PC)");
                Console.WriteLine("RemoteDebugger cli connected --request FILE_OR_- [--connection FILE] [--cancel-on-stdin-close]\nGuarded current-session operations for MCP; see docs/MCP.md.");
                Console.WriteLine("RemoteDebugger cli wake --mac MAC [--address HOST] [--port PORT] | discover | internet-import --file SETUP.rdrelay | pair --host IP_OR_SUPPORT_ID [--fingerprint SHA256] (code on stdin) | sync | platform-status | platform-provision | call --request FILE | upload --file FILE --path RELATIVE | download --path REMOTE --file LOCAL | screenshot --file IMAGE | stream --seconds 10 --fps 5\nOptional: --connection FILE; --data-root DIRECTORY for internet-import and pair. Request JSON: {\"operation\":\"status\",\"args\":{},\"timeoutSeconds\":60,\"id\":\"UUID\"}. Exit 0=success, 1=operation failure, 2=transport/input failure. See docs/CLI.md."); return 0;
            }
            if (verb == "connected")
            {
                string? localScope = args.Contains("--loopback-only") ? Option("--data-root") : null;
                if (args.Contains("--worker"))
                {
                    Connection? saved = null; ConnectedRemote? cached = null;
                    IConnectedRemote Load()
                    {
                        string root = Option("--data-root", Path.GetDirectoryName(Path.GetFullPath(config))!);
                        new UpdateAdminStore(root).RequireController();
                        // Re-read the small protected connection so target changes take effect.
                        var connection = JsonSerializer.Deserialize<Connection>(Vault.Read(config), Json.Options)
                            ?? throw new InvalidDataException("Missing saved connection.");
                        if (cached == null || connection != saved)
                        { saved = connection; cached = new ConnectedRemote(new RemoteClient(connection) { AdminRoot = root }); }
                        return cached;
                    }
                    await ConnectedWorker.RunAsync(Console.In, Console.Out, Load, ct.Token,
                        () => new IncidentLog(Option("--data-root", Vault.DefaultRoot)), localScope);
                    return 0;
                }
                string path = Option("--request");
                bool monitorInput = path == "-" && args.Contains("--cancel-on-stdin-close");
                string input = path != "-" ? await File.ReadAllTextAsync(path, ct.Token) : monitorInput
                    ? await Console.In.ReadLineAsync(ct.Token) ?? "" : await Console.In.ReadToEndAsync(ct.Token);
                var connectedRequest = JsonSerializer.Deserialize<JsonElement>(input);
                if (monitorInput) _ = Task.Run(() => CancelWhenInputClosesAsync(ct));
                var result = await ConnectedCli.ExecuteAsync(connectedRequest, () => new ConnectedRemote(RemoteClient.Load(config)), ct.Token,
                    () => new IncidentLog(Option("--data-root", Vault.DefaultRoot)), localScope);
                Console.WriteLine(Json.Text(result)); return result.Ok ? 0 : 1;
            }
            var remote = RemoteClient.Load(config);
            if (verb == "sync")
            {
                var result = await SupportPlatform.SynchronizeAgentAsync(remote, ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, synchronization = result }));
                return 0;
            }
            if (verb == "screenshot")
            {
                await EnsureSessionReadyAsync(remote, ct.Token);
                var elapsed = System.Diagnostics.Stopwatch.StartNew(); var data = RemoteClient.Require(await remote.CallAsync("screenshot", new { monitor = int.Parse(Option("--monitor", "0")) }, ct.Token));
                var frame = data.Deserialize<ScreenFrame>(Json.Options)!; string file = Option("--file"); await File.WriteAllBytesAsync(file, Convert.FromBase64String(frame.Data), ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, file, frame.CapturedUtc, frame.Geometry, frame.EncodedWidth, frame.EncodedHeight, frame.CaptureEncodeMs, frame.CopyMs, frame.JpegMs, roundTripMs = elapsed.Elapsed.TotalMilliseconds })); return 0;
            }
            if (verb == "stream")
            {
                await EnsureSessionReadyAsync(remote, ct.Token);
                int seconds = Math.Clamp(int.Parse(Option("--seconds", "10")), 1, 290), fps = StreamPolicy.ClampFps(int.Parse(Option("--fps", StreamPolicy.MaximumFps.ToString())));
                int presentationDelayMs = Math.Clamp(int.Parse(Option("--present-delay-ms", "0")), 0, 5000);
                var presentedSequences = new List<long>();
                int frames = 0; long bytes = 0; var capture = new List<double>(); var copies = new List<double>(); var jpegs = new List<double>(); var arrivals = new List<double>(); var hashes = new HashSet<string>(); ScreenFrame? last = null;
                var elapsed = System.Diagnostics.Stopwatch.StartNew(); using var duration = CancellationTokenSource.CreateLinkedTokenSource(ct.Token); duration.CancelAfter(TimeSpan.FromSeconds(seconds));
                using var self = System.Diagnostics.Process.GetCurrentProcess(); var cpu = self.TotalProcessorTime;
                try
                {
                    await remote.StreamAsync(async frame =>
                    {
                        last = frame; frames++; bytes += frame.Data.Length + 400; capture.Add(frame.CaptureEncodeMs); copies.Add(frame.CopyMs); jpegs.Add(frame.JpegMs); arrivals.Add(elapsed.Elapsed.TotalMilliseconds); hashes.Add(Safety.Hash(frame.Data)); presentedSequences.Add(frame.Sequence);
                        if (presentationDelayMs > 0) await Task.Delay(presentationDelayMs, duration.Token);
                    }, fps, int.Parse(Option("--monitor", "0")), seconds + 2, duration.Token);
                }
                catch (OperationCanceledException) when (!ct.IsCancellationRequested && frames > 0) { }
                if (last == null) throw new IOException("No stream frame received.");
                string framePath = Option("--last-frame"); if (framePath.Length > 0) await File.WriteAllBytesAsync(framePath, Convert.FromBase64String(last.Data), ct.Token);
                var gaps = arrivals.Zip(arrivals.Skip(1), (a, b) => b - a).OrderBy(x => x).ToArray();
                var report = new { ok = true, transport = "TLS framed JPEG, receipt ACK, newest pending frame only", requestedFps = fps, frames, presentationDelayMs, presentedSequences, framesSkipped = last.Sequence + 1 - frames, distinctFrames = hashes.Count, durationSeconds = elapsed.Elapsed.TotalSeconds, receivedFps = frames / elapsed.Elapsed.TotalSeconds, estimatedApplicationMbitPerSecond = bytes * 8 / elapsed.Elapsed.TotalSeconds / 1e6, meanCaptureEncodeMs = capture.Average(), meanCopyMs = copies.Average(), meanJpegMs = jpegs.Average(), interFrameP95Ms = gaps.Length == 0 ? 0 : gaps[(int)((gaps.Length - 1) * .95)], controllerCpuPercentTotalMachine = (self.TotalProcessorTime - cpu).TotalMilliseconds / elapsed.Elapsed.TotalMilliseconds / Environment.ProcessorCount * 100, last.Geometry, last.EncodedWidth, last.EncodedHeight, decodeAndDisplayMeasured = false };
                string reportPath = Option("--report"); if (reportPath.Length > 0) await File.WriteAllTextAsync(reportPath, Json.Text(report), ct.Token); Console.WriteLine(Json.Text(report)); return 0;
            }
            if (verb == "upload") { await EnsureSessionReadyAsync(remote, ct.Token); var result = await remote.UploadAsync(Option("--file"), Option("--path"), ct.Token); Console.WriteLine(Json.Text(new { ok = true, data = result })); return 0; }
            if (verb == "download") { await EnsureSessionReadyAsync(remote, ct.Token); await remote.DownloadAsync(Option("--path"), Option("--file"), ct.Token); Console.WriteLine(Json.Text(new { ok = true, file = Option("--file") })); return 0; }
            if (verb != "call") throw new ArgumentException("Unknown CLI verb.");
            string requestPath = Option("--request"); var request = JsonSerializer.Deserialize<JsonElement>(requestPath == "-" ? await Console.In.ReadToEndAsync(ct.Token) : await File.ReadAllTextAsync(requestPath, ct.Token));
            string op = request.Str("operation"), id = request.Str("id", Guid.NewGuid().ToString());
            if (op is "pair" or "screen.stream") throw new ArgumentException("Use the dedicated pair or stream CLI verb.");
            if (RequiresReadySession(op)) await EnsureSessionReadyAsync(remote, ct.Token);
            var pending = remote.CallAsync(op, request.TryGetProperty("args", out var a) ? a : Json.Element(new { }), ct.Token, id, request.Int("timeoutSeconds", 60)); Reply reply;
            try { reply = await pending; }
            catch (OperationCanceledException) when (ct.IsCancellationRequested) { try { await remote.CallAsync("cancel", new { id }, seconds: 5); } catch (Exception) { } throw; }
            Console.WriteLine(Json.Text(reply)); return reply.Ok ? 0 : 1;
        }
        catch (Exception ex) { Console.WriteLine(Json.Text(new { ok = false, error = ex is OperationCanceledException ? "cancelled" : ex is UnauthorizedAccessException ? "access_denied" : "transport_or_input", message = ex.Message })); return 2; }
    }

    private static async Task CancelWhenInputClosesAsync(CancellationTokenSource cancellation)
    {
        try { await Console.In.ReadToEndAsync(cancellation.Token); cancellation.Cancel(); }
        catch (OperationCanceledException) { }
        catch (ObjectDisposedException) { }
    }

    internal static Task<PeerDiscoveryResult> DiscoverPeersAsync(
        InternetSettings? settings,
        Func<CancellationToken, Task<List<Peer>>> lanDiscovery,
        Func<InternetSettings, CancellationToken, Task<List<Peer>>> relayDiscovery,
        CancellationToken ct = default) =>
        PeerDiscovery.FindAsync(
            privateInternet: settings != null,
            lanDiscovery,
            token => relayDiscovery(settings!, token),
            ct);

    internal static bool RequiresReadySession(string operation) => operation is not
        ("status" or "maintenance.status" or "session.heartbeat" or "session.end" or "revoke" or "session.disconnect" or "cancel" or "update.cancel" or "update.resume" or "update.status");

    private static async Task EnsureSessionReadyAsync(RemoteClient remote, CancellationToken ct)
    {
        JsonElement heartbeat = await remote.HeartbeatAsync(ct);
        if (RemoteClient.CompatibleTarget(remote.Connection, heartbeat)) return;
        if (remote.Connection.IsAndroid) throw new IOException("The Android support session is not ready.");
        if (!RemoteClient.RequiresLegacyUpdate(heartbeat)) throw new IOException("The Windows support session is not ready.");
        await SupportPlatform.SynchronizeAgentAsync(remote, ct);
    }
}
