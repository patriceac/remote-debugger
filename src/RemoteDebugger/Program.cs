using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public static class Program
{
    // Unknown switches otherwise fall through to a normal workspace launch.
    internal static bool RetiredPanelRequest(string[] args) => args.Any(a =>
        a.StartsWith("--trial-query", StringComparison.OrdinalIgnoreCase) ||
        a.StartsWith("--trial-support-settings", StringComparison.OrdinalIgnoreCase) ||
        a.StartsWith("--trial-maintenance-dialog", StringComparison.OrdinalIgnoreCase));

    [STAThread]
    public static int Main(string[] args)
    {
        // Setup, service startup and rollback must work while the desktop DLL
        // is absent, belongs to the previous version or is about to be removed.
        if (RetiredPanelRequest(args)) return 2;
        if (args is not ["--sync-support-preference"] &&
            args.Any(a => a.StartsWith("--sync-support-preference", StringComparison.OrdinalIgnoreCase))) return 2;
        if (args is ["--restore-standby"] && NativeStandby.Trial) return SupportInstaller.UpdateGuard.RestoreStandby();
        if (args is ["--check-standby"] && NativeStandby.Trial) return SupportInstaller.UpdateGuard.Preflight();
        if (args is ["--recover-update"]) return SupportInstaller.UpdateGuard.Recover();
        if (args is ["--installer-begin-upgrade" or "--installer-commit-upgrade" or "--installer-abort-upgrade", var owner] &&
            int.TryParse(owner, out int pid)) return SupportInstaller.UpdateGuard.Installer(args[0], pid);
        if (args is ["--installer-check-upgrade"] or ["--installer-check-upgrade", _])
            return SupportInstaller.CheckUpgradeAsync(args.ElementAtOrDefault(1)).GetAwaiter().GetResult();
        if (args is ["--support-refresh-launch", var signal, var transaction])
            return SupportInstaller.LaunchServiceRefresh(signal, transaction);
        if (args is ["--support-refresh-worker", var path, var update])
            return SupportInstaller.RefreshServiceAfterSignal(path, update);
        if (args is ["--platform-service"]) return SupportService.Run();
        if (!args.Contains("--unattended-agent"))
        {
            if (args is ["--support-provision", var request]) return SupportInstaller.ExecuteElevated(request);
            if (args is ["--installer-provision-request", var file]) return SupportInstaller.WriteInstallerProvisionRequest(file);
            if (args is ["--installer-ensure-support", var setup]) return SupportInstaller.EnsureSupportFromInstaller(setup);
            if (args is ["--installer-shutdown"]) return SupportInstaller.StopForInstaller();
            if (args is ["--installer-user-cleanup"]) return SupportInstaller.PrepareOriginalUser();
            if (args is ["--installer-user-startup"]) return SupportInstaller.CreateOriginalUserStartup();
            if (args is ["--support-uninstall"]) return SupportInstaller.UninstallSupport();
            if (args is ["--support-refresh"]) return SupportInstaller.RefreshService();
            if (args is ["--support-refresh-launch", var launch]) return SupportInstaller.LaunchServiceRefresh(launch);
            if (args is ["--support-refresh-worker", var work]) return SupportInstaller.RefreshServiceAfterSignal(work);
        }
        NativeStartup plan;
        try { plan = NativeStartup.Parse(args); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); return 2; }
        switch (plan.Route)
        {
#if RD_NATIVE_DESKTOP
            case "SyncPreference": return UnattendedSupport.SyncPreference();
            case "Workspace":
                if (SupportInstaller.UpdateGuard.TryOpenTrialDesktop(plan.ControllerOnly)) return 0;
                break;
#endif
            case "Startup":
                if (NativeStandby.StartTray()) return 0;
                break;
            case "UserSoftware": return (int)UserSoftware.RunAsync(args[1]).GetAwaiter().GetResult();
            case "WindowsSharing": return WindowsSharing.Confirm(args[1], args[2], args[3]);
            case "PresenceTray": return ConsoleShare.Run(args[1], presenceTray: true);
            case "ShareDesktop": return ConsoleShare.Run(args[1]);
            case "UnattendedAgent": return UnattendedSupport.RunAsync().GetAwaiter().GetResult();
            case "ElevatedJob": return ElevatedJob.ExecuteAsync(args[1]).GetAwaiter().GetResult();
            case "UiJob":
                Forms.Application.SetHighDpiMode(Forms.HighDpiMode.PerMonitorV2);
                return UiAutomationJob.Execute(args[1]);
            case "Cli":
                Native.AttachConsole(uint.MaxValue);
                return CliAsync(args).GetAwaiter().GetResult();
            case "RunClient": break;
            default: return 2;
        }
        return RunClient(args, plan);
    }

    // Desktop workers return above without resolving the main window and installer UI.
    private static int RunClient(string[] args, NativeStartup plan)
    {
        string? languageOverride = plan.Language, dataRoot = plan.DataRoot;
        UiCulture.Initialize(languageOverride ?? LanguagePreference.Load(dataRoot ?? Vault.DefaultRoot));
        ApplicationConfiguration.Initialize();
        AppTheme.SetPreference(ThemePreference.Load(dataRoot ?? Vault.DefaultRoot));
        if (plan.RestartTarget is { } restartTarget)
        {
            using var activeRestart = new Mutex(true, @"Local\RemoteDebugger.AttendedRestart", out bool ownsRestart);
            if (!ownsRestart) return 2;
            using var attended = new MainForm(startAgent: false) { AttendedRestartTarget = restartTarget };
            Forms.Application.Run(attended); return 0;
        }
        bool startInTray = plan.StartInTray;
        if (plan.AdminSetup || !startInTray &&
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
        if (plan.WaitPid is int pid && plan.WaitTicks is long ticks) WaitForProvisioningParent(pid, ticks);
        string? startupPreparationError = null;
        if (!plan.LoopbackOnly)
        {
            try
            {
                // Resolve an already-provisioned portable launch before any
                // window displays a code belonging to the departing process.
                if (SupportPlatform.TryRelaunchManagedAgentAsync(args).GetAwaiter().GetResult()) return 0;
            }
            catch (Exception ex) { startupPreparationError = ex.Message; }
        }
        bool loopbackOnly = plan.LoopbackOnly;
        bool silentStartup = plan.Silent;
        // A personal shortcut must yield before taking the status tray's instance lock.
        if (!loopbackOnly && plan.Startup && UnattendedSupport.UsesMachineReceiver(dataRoot ?? Vault.DefaultRoot))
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
        bool controllerOnly = plan.ControllerOnly;
        if (NativeStandby.Installed && !loopbackOnly && !silentStartup) NativeStandby.StartTray();
        if (!loopbackOnly)
        {
            if (plan.HasTransaction)
            {
                try
                {
                    if (plan.Transaction == null || !plan.ResumeUpdate) return 2;
                    SupportPlatform.PrepareUpdateTrialAsync(plan.Transaction).GetAwaiter().GetResult();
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
            enableSupport: plan.EnableSupport, startInTray: startInTray);
        form.Shown += (_, _) => instance.StartListening(form.ActivateExistingWindow, form.LocalCommandAsync);
        if (plan.Security) form.Shown += (_, _) => form.BeginInvoke(form.ShowSecuritySetup);
        SupportPlatform.ManagedRelaunchRequested += () =>
        {
            if (!form.IsDisposed && form.IsHandleCreated) form.BeginInvoke(Forms.Application.Exit);
        };
        if (plan.Transaction is { } transactionId && plan.Ticket is { } ticket)
        {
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

    private static void WaitForProvisioningParent(int pid, long startTicks)
    {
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
        try
        {
#if RD_NATIVE_DESKTOP
            if (NativeStartup.Execute(args, ct.Token, out var requestJob) is int statusCode) return statusCode;
            var job = requestJob ?? throw new InvalidDataException("Missing CLI operation.");
            string operation = job.Operation;
            bool loopback = job.Loopback, cancelOnClose = job.MonitorInput;
            bool reactivate = operation == "Reactivate";
#else
            args = args[1..];
            string Option(string key, string fallback = "") => Optional(key) ?? fallback;
            string verb = args.FirstOrDefault() ?? "help";
            bool loopback = args.Contains("--loopback-only"), cancelOnClose = args.Contains("--cancel-on-stdin-close");
            bool reactivate = args.Contains("--new");
            string operation = verb switch
            {
                "connected" when args.Contains("--worker") => "Worker",
                "maintenance-check-local" => "CheckLocal",
                "device-id" => "Reactivate",
                "approve-device" => "Approve",
                "wake" => "Wake",
                "admin-import" => "AdminImport",
                "admin-disable" => "AdminDisable",
                "network-profile" => "NetworkProfile",
                "internet-import" => "InternetImport",
                "platform-status" => "PlatformStatus",
                "platform-provision" => "Provision",
                "discover" => "LanDiscovery",
                "pair" => "Pair",
                "connected" => "Connected",
                "sync" => "Sync",
                "screenshot" => "Screenshot",
                "stream" => "Stream",
                "upload" => "Upload",
                "download" => "Download",
                "call" => "Call",
                _ => ""
            };
            string? Optional(string key) => Array.IndexOf(args, key) is int index && index >= 0 ? args.ElementAtOrDefault(index + 1) : null;
            var job = new
            {
                Root = Optional("--data-root"), Connection = Optional("--connection"), SupportId = Optional("--support-id"),
                File = Option("--file"), Path = Option("--path"), Request = Option("--request"), Name = Option("--name"),
                Host = Option("--host"), Fingerprint = Option("--fingerprint"), Address = Option("--address"), Mac = Option("--mac"),
                Port = operation is "Wake" or "Pair" ? int.Parse(Option("--port", operation == "Wake" ? "9" : "45832")) : 0,
                Monitor = operation is "Screenshot" or "Stream" ? int.Parse(Option("--monitor", "0")) : 0
            };
#endif
            string config = job.Connection ?? RemoteClient.DefaultPath;
#if !RD_NATIVE_DESKTOP
            if (verb == "check-video")
            {
                try { FfmpegRuntime.EnsureAvailable(); return 0; }
                catch (Exception ex) { Console.WriteLine(ex.GetBaseException().Message); return 1; }
            }
            if (verb is "catalog-list" or "catalog-search" or "catalog-review" or "catalog-add" or "catalog-remove")
            {
                var admin = new MaintenanceClient(job.Root ?? Vault.DefaultRoot);
                var result = await admin.CatalogCommandAsync(verb, Option("--query"), job.File,
                    Option("--winget"), Option("--version"), Option("--id"), ct.Token);
                Console.WriteLine(Json.Text(result));
                return 0;
            }
#endif
            if (operation == "CheckLocal")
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
#if !RD_NATIVE_DESKTOP
            if (verb is "maintenance-status" or "maintenance-repair" or "maintenance-rollback" or "maintenance-install" or "maintenance-cancel")
            {
                var admin = new MaintenanceClient(job.Root ?? Vault.DefaultRoot);
                var result = await admin.CommandAsync(verb, Option("--device"), Option("--account"),
                    Option("--package"), Option("--id"), ct.Token);
                Console.WriteLine(Json.Text(result));
                return 0;
            }
            if (verb == "updater-status")
            {
                var devices = await UpdaterEnrollment.StatusAsync(job.Root ?? Vault.DefaultRoot, ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, devices }));
                return 0;
            }
#endif
            if (operation == "Reactivate")
            {
                var root = job.Root ?? Vault.DefaultRoot;
                if (reactivate && InternetSettings.Load(root) is { } profile && PrivateAccess.IsRemoved(root, profile))
                    PrivateAccess.Reactivate(root, profile);
                var fingerprint = AgentServer.StoredFingerprint(root)
                    ?? throw new InvalidOperationException("Start the receiver to create this device's identity.");
                Console.WriteLine(Json.Text(new { name = Environment.MachineName, fingerprint }));
                return 0;
            }
            if (operation == "Approve")
            {
                var device = new ControllerRoster.Row(job.Fingerprint, job.Name, "windows");
                await ControllerRoster.ApproveAsync(job.Root ?? Vault.DefaultRoot, device, ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, device }));
                return 0;
            }
            if (operation == "Wake")
            {
                new UpdateAdminStore(job.Root ?? Vault.DefaultRoot).RequireController();
                var sent = await WakeOnLan.SendAsync(job.Mac, job.Address, job.Port, ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, data = sent }));
                return 0;
            }
            if (operation == "AdminImport")
            {
                new UpdateAdminStore(job.Root ?? Vault.DefaultRoot).Import(job.File);
                Console.WriteLine(Json.Text(new { ok = true, staged = true })); return 0;
            }
#if !RD_NATIVE_DESKTOP
            if (verb == "admin-status")
            {
                bool isAdmin = new UpdateAdminStore(job.Root ?? Vault.DefaultRoot).IsAdmin;
                Console.WriteLine(Json.Text(new { ok = true, isAdmin })); return isAdmin ? 0 : 1;
            }
#endif
            if (operation == "AdminDisable")
            {
                bool changed = new UpdateAdminStore(job.Root ?? Vault.DefaultRoot).Disable();
                Console.WriteLine(Json.Text(new { ok = true, isAdmin = false, changed })); return 0;
            }
#if !RD_NATIVE_DESKTOP
            if (verb == "auto-wan")
            {
                string root = job.Root ?? Vault.DefaultRoot;
                switch (args.ElementAtOrDefault(1))
                {
                    case "on": AutomaticWan.SetEnabled(root, true); break;
                    case "off": AutomaticWan.SetEnabled(root, false); break;
                    case "status": break;
                    default: throw new ArgumentException("Use auto-wan on, off or status on the receiving PC.");
                }
                Console.WriteLine(Json.Text(new { ok = true, enabled = AutomaticWan.Enabled(root) })); return 0;
            }
#endif
            if (operation == "NetworkProfile")
            {
                var profile = NetworkProfile.Create(job.Root ?? Vault.DefaultRoot);
                await File.WriteAllBytesAsync(job.File, JsonSerializer.SerializeToUtf8Bytes(profile, Json.Options), ct.Token);
                Console.WriteLine(Json.Text(new { ok = true }));
                return 0;
            }
            if (operation == "InternetImport")
            {
                InternetSettings.Import(job.File, job.Root ?? Vault.DefaultRoot);
                Console.WriteLine(Json.Text(new { ok = true, configured = true })); return 0;
            }
            if (operation == "PlatformStatus")
            {
                var status = await SupportPlatform.GetStatusAsync(ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, status, receipt = SupportPlatformPaths.ProvisioningReceiptPath }));
                return 0;
            }
            if (operation == "Provision")
            {
                var status = await SupportPlatform.ProvisionAsync(ct.Token);
                Console.WriteLine(Json.Text(new { ok = status.Provisioned, status, receipt = SupportPlatformPaths.ProvisioningReceiptPath }));
                return status.Provisioned ? 0 : 1;
            }
            if (operation == "LanDiscovery")
            {
                string root = job.Root ?? Vault.DefaultRoot;
                new UpdateAdminStore(root).RequireController();
                var settings = InternetSettings.Load(root);
                var found = await DiscoverPeersAsync(settings,
                    deadline => Discovery.FindAsync(2500, ct.Token, root, deadline),
                    (current, token) => current.FindAsync(token, root), ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, peers = found.Peers, usedLanFallback = found.UsedLanFallback })); return 0;
            }
            if (operation == "Pair")
            {
                string fingerprint = job.Fingerprint; if (fingerprint.Length != 0 && fingerprint.Replace(":", "").Length != 64) throw new ArgumentException("When supplied, --fingerprint must be a SHA-256 certificate fingerprint.");
                string root = job.Root ?? Vault.DefaultRoot, address = job.Host;
                var settings = InternetSettings.Load(root);
                var nearby = await Discovery.FindAsync(1500, ct.Token, root);
                var peer = nearby.FirstOrDefault(p => string.Equals(p.Host, address, StringComparison.OrdinalIgnoreCase) || string.Equals(p.SupportId, address, StringComparison.OrdinalIgnoreCase));
                if (peer != null && fingerprint.Length > 0 && !Safety.Equal(peer.Fingerprint, fingerprint.ToUpperInvariant().Replace(":", "")))
                    throw new System.Security.Authentication.AuthenticationException("The selected device's identity changed.");
                peer ??= new Peer(address, address, job.Port, fingerprint, job.SupportId ?? (InternetSettings.IsSupportId(address) ? address : ""));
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
#if !RD_NATIVE_DESKTOP
            if (verb == "help")
            {
                Console.WriteLine("RemoteDebugger cli auto-wan on|off|status [--data-root DIRECTORY] (receiving PC)");
                Console.WriteLine("RemoteDebugger cli connected --request FILE_OR_- [--connection FILE] [--cancel-on-stdin-close]\nGuarded current-session operations for MCP; see docs/MCP.md.");
                Console.WriteLine("RemoteDebugger cli wake --mac MAC [--address HOST] [--port PORT] | discover | internet-import --file SETUP.rdrelay | pair --host IP_OR_SUPPORT_ID [--fingerprint SHA256] (code on stdin) | sync | platform-status | platform-provision | call --request FILE | upload --file FILE --path RELATIVE | download --path REMOTE --file LOCAL | screenshot --file IMAGE | stream --seconds 10 --fps 5\nOptional: --connection FILE; --data-root DIRECTORY for internet-import and pair. Request JSON: {\"operation\":\"status\",\"args\":{},\"timeoutSeconds\":60,\"id\":\"UUID\"}. Exit 0=success, 1=operation failure, 2=transport/input failure. See docs/CLI.md."); return 0;
            }
#endif
            if (operation is "Connected" or "Worker")
            {
                string? localScope = loopback ? job.Root ?? "" : null;
                if (operation == "Worker")
                {
                    Connection? saved = null; ConnectedRemote? cached = null;
                    IConnectedRemote Load()
                    {
                        string root = job.Root ?? Path.GetDirectoryName(Path.GetFullPath(config))!;
                        new UpdateAdminStore(root).RequireController();
                        // Re-read the small protected connection so target changes take effect.
                        var connection = JsonSerializer.Deserialize<Connection>(Vault.Read(config), Json.Options)
                            ?? throw new InvalidDataException("Missing saved connection.");
                        if (cached == null || connection != saved)
                        { saved = connection; cached = new ConnectedRemote(new RemoteClient(connection) { AdminRoot = root }); }
                        return cached;
                    }
                    await ConnectedWorker.RunAsync(Console.In, Console.Out, Load, ct.Token,
                        () => new IncidentLog(job.Root ?? Vault.DefaultRoot), localScope);
                    return 0;
                }
                string path = job.Request;
                bool monitorInput = path == "-" && cancelOnClose;
                string input = path != "-" ? await File.ReadAllTextAsync(path, ct.Token) : monitorInput
                    ? await Console.In.ReadLineAsync(ct.Token) ?? "" : await Console.In.ReadToEndAsync(ct.Token);
                var connectedRequest = JsonSerializer.Deserialize<JsonElement>(input);
                if (monitorInput) _ = Task.Run(() => CancelWhenInputClosesAsync(ct));
                var result = await ConnectedCli.ExecuteAsync(connectedRequest, () => new ConnectedRemote(RemoteClient.Load(config)), ct.Token,
                    () => new IncidentLog(job.Root ?? Vault.DefaultRoot), localScope);
                Console.WriteLine(Json.Text(result)); return result.Ok ? 0 : 1;
            }
            var remote = RemoteClient.Load(config);
            if (operation == "Sync")
            {
                var result = await SupportPlatform.SynchronizeAgentAsync(remote, ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, synchronization = result }));
                return 0;
            }
            if (operation == "Screenshot")
            {
                await EnsureSessionReadyAsync(remote, ct.Token);
                var elapsed = System.Diagnostics.Stopwatch.StartNew(); var data = RemoteClient.Require(await remote.CallAsync("screenshot", new { monitor = job.Monitor }, ct.Token));
                var frame = data.Deserialize<ScreenFrame>(Json.Options)!; string file = job.File; await File.WriteAllBytesAsync(file, Convert.FromBase64String(frame.Data), ct.Token);
                Console.WriteLine(Json.Text(new { ok = true, file, frame.CapturedUtc, frame.Geometry, frame.EncodedWidth, frame.EncodedHeight, frame.CaptureEncodeMs, frame.CopyMs, frame.JpegMs, roundTripMs = elapsed.Elapsed.TotalMilliseconds })); return 0;
            }
            if (operation == "Stream")
            {
                await EnsureSessionReadyAsync(remote, ct.Token);
#if RD_NATIVE_DESKTOP
                return await NativeCliStream.RunAsync(remote, job, ct.Token);
#else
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
                    }, fps, job.Monitor, seconds + 2, duration.Token);
                }
                catch (OperationCanceledException) when (!ct.IsCancellationRequested && frames > 0) { }
                if (last == null) throw new IOException("No stream frame received.");
                string framePath = Option("--last-frame"); if (framePath.Length > 0) await File.WriteAllBytesAsync(framePath, Convert.FromBase64String(last.Data), ct.Token);
                var gaps = arrivals.Zip(arrivals.Skip(1), (a, b) => b - a).OrderBy(x => x).ToArray();
                var report = new { ok = true, transport = "TLS framed JPEG, receipt ACK, newest pending frame only", requestedFps = fps, frames, presentationDelayMs, presentedSequences, framesSkipped = last.Sequence + 1 - frames, distinctFrames = hashes.Count, durationSeconds = elapsed.Elapsed.TotalSeconds, receivedFps = frames / elapsed.Elapsed.TotalSeconds, estimatedApplicationMbitPerSecond = bytes * 8 / elapsed.Elapsed.TotalSeconds / 1e6, meanCaptureEncodeMs = capture.Average(), meanCopyMs = copies.Average(), meanJpegMs = jpegs.Average(), interFrameP95Ms = gaps.Length == 0 ? 0 : gaps[(int)((gaps.Length - 1) * .95)], controllerCpuPercentTotalMachine = (self.TotalProcessorTime - cpu).TotalMilliseconds / elapsed.Elapsed.TotalMilliseconds / Environment.ProcessorCount * 100, last.Geometry, last.EncodedWidth, last.EncodedHeight, decodeAndDisplayMeasured = false };
                string reportPath = Option("--report"); if (reportPath.Length > 0) await File.WriteAllTextAsync(reportPath, Json.Text(report), ct.Token); Console.WriteLine(Json.Text(report)); return 0;
#endif
            }
            if (operation == "Upload") { await EnsureSessionReadyAsync(remote, ct.Token); var result = await remote.UploadAsync(job.File, job.Path, ct.Token); Console.WriteLine(Json.Text(new { ok = true, data = result })); return 0; }
            if (operation == "Download") { await EnsureSessionReadyAsync(remote, ct.Token); await remote.DownloadAsync(job.Path, job.File, ct.Token); Console.WriteLine(Json.Text(new { ok = true, file = job.File })); return 0; }
            if (operation != "Call") throw new ArgumentException("Unknown CLI verb.");
            string requestPath = job.Request; var request = JsonSerializer.Deserialize<JsonElement>(requestPath == "-" ? await Console.In.ReadToEndAsync(ct.Token) : await File.ReadAllTextAsync(requestPath, ct.Token));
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
