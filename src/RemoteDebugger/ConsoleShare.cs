using System.Diagnostics;
using System.IO.Pipes;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Security.Principal;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// Runs as the person at the keyboard. It gets neither the machine's enrollment
// nor a controller token. Only an approved administrator can use the existing broker pipe.
internal static partial class ConsoleShare
{
#if RD_NATIVE_DESKTOP
    private enum RequestMode { Deny, Prompt, Approved, Machine }
    private enum ShareState { Close, End, Pause, Active }
    private delegate RequestMode CheckRequest(int session, int targetSession, int pid, int facts);
    private delegate ShareState PollShare(int facts);
    private delegate int CheckDesktop();
    private delegate long WaitDesktop(int machine, CheckDesktop check);
    private static class Attended
    {
        internal static readonly CheckRequest Check = NativeFrames.Export<CheckRequest>("rd_attended_request");
        internal static readonly WaitDesktop Wait = NativeFrames.Export<WaitDesktop>("rd_attended_wait");
        internal static readonly PollShare State = NativeFrames.Export<PollShare>("rd_attended_state");
    }
    internal static bool IsDesktopOperation(string operation) => AgentServer.IsDesktopOperation(operation);
    internal static bool IsUserOperation(string operation) => AgentServer.IsUserOperation(operation);
#else
    internal static bool IsDesktopOperation(string operation) =>
        operation is "screen.stream" or "screen.refresh" or "screenshot" or "monitors" or "ui.input";

    // Keep this separate from desktop operations, which are also used at sign-in.
    internal static bool IsUserOperation(string operation) => operation is
        "status" or "system" or "processes" or "process.info" or "network" or "services" or "events" or "history" or
        "windows" or "ui.inspect" or "ui.click" or "ui.key" or "ui.text" or "ui.mouse" or "debug.attach" or "debug.dump" or
        "command" or "start" or "stop" or "restart" or "cancel" or
        "files" or "file.info" or "file.read" or "file.upload" or "file.download" or
        "upload.begin" or "upload.chunk" or "upload.status" or "upload.commit" or "upload.abort" or
        "shell.dropTarget" or "shell.selection" or "shell.positionDesktop" or
        "files.manifest" or "files.conflicts" or "files.createDirectories";
#endif

    private static Forms.NotifyIcon Tray(Icon icon, string status) =>
        new() { Icon = icon, Text = "Remote Debugger — " + status };

    private static void ShowActiveTray(Forms.NotifyIcon tray, EventHandler end)
    {
        tray.Visible = true;
        if (!NativeStandby.Installed) return;
        // Presentation only. Leave the idle tray running, and keep the active
        // notice and its End support control available even if signalling fails.
        try
        {
            var marker = new Mutex(false, @"Local\RemoteDebugger.NativeTray.ActiveShare");
            tray.Disposed += (_, _) => marker.Dispose();
#if RD_NATIVE_DESKTOP
            SessionNotice.BindActiveTray(tray, end);
#endif
        }
        catch (Exception ex) when (ex is UnauthorizedAccessException or IOException or WaitHandleCannotBeOpenedException)
        { Trace.WriteLine("Active tray signal: " + ex.GetType().Name); }
    }

    // The verified service holds the pipe open only while this user owns the console.
    private static int ShowReady(NamedPipeClientStream pipe, int session, string scope)
    {
        using var instance = SingleInstance.ForCurrentSession(false, null);
        if (InteractiveProcessLauncher.ActiveConsoleSessionId != session || !instance.TryAcquire()) return 3;
        AppTheme.SetPreference(ThemePreference.Load(Vault.DefaultRoot));
        using var form = new MainForm(startAgent: false, startInTray: true, presenceView: true) { WindowsSharingScope = scope };
        using var timer = new Forms.Timer { Interval = 250 };
        var closed = pipe.ReadAsync(new byte[1]).AsTask();
        form.Shown += (_, _) => instance.StartListening(form.ActivateExistingWindow, (request, _) =>
            Task.FromResult(new ConnectedReply(request.Id, false, null, null, Json.Element(null), "access_denied")));
        timer.Tick += (_, _) =>
        {
            if (closed.IsCompleted || InteractiveProcessLauncher.ActiveConsoleSessionId != session) form.RequestQuit();
        };
        timer.Start();
        Forms.Application.Run(form);
        return 0;
    }

    // The bootstrap read must also work before the notice has a message loop.
    internal static Task<ConsoleShareRequest> ReadRequestAsync(Stream stream, CancellationToken ct) =>
        Task.Run(() => Wire.ReadAsync<ConsoleShareRequest>(stream, ct), ct);

    private static void PrepareNotice(SessionNotice notice)
    {
#if RD_NATIVE_DESKTOP
        NativeSessionNotice.Prepare();
#else
        if (notice.IsHandleCreated) return;
        _ = notice.Handle;
        foreach (Forms.Control child in notice.Controls) _ = child.Handle;
#endif
    }

    internal static void WarmLockedNotice(SessionNotice notice, Task incoming)
    {
        // JIT the first stream path without invoking it. No pipe or desktop is opened here.
        try
        {
            static void Prepare(Type owner, string method)
            {
                const BindingFlags flags = BindingFlags.Instance | BindingFlags.Static | BindingFlags.NonPublic;
                var state = owner.GetMethod(method, flags)?.GetCustomAttribute<AsyncStateMachineAttribute>()?.StateMachineType;
                if (state?.GetMethod(nameof(IAsyncStateMachine.MoveNext), flags | BindingFlags.Public) is { } body)
                    RuntimeHelpers.PrepareMethod(body.MethodHandle);
            }
            // Load monitor metadata and the code for the very first GDI copy, without reading any screen pixels.
            _ = DesktopCapture.LayoutId();
            RuntimeHelpers.PrepareDelegate((Func<int, string?, CaptureBuffer?, GdiFrameBuffer?, bool, BitmapCaptureResult>)DesktopCapture.CaptureBound);
            Prepare(typeof(AgentServer), nameof(AgentServer.VerifyDesktopClientAsync));
            Prepare(typeof(ConsoleShare), nameof(ServeAsync));
            Prepare(typeof(ConsoleShare), nameof(ServeOneAsync));
            Prepare(typeof(DesktopStreamSender), nameof(DesktopStreamSender.StreamAsync));
            Prepare(typeof(DesktopStreamSender), "StreamAdaptiveAsync");
            Prepare(typeof(DesktopStreamSender), "SendAdaptiveFrameAsync");

            // Metadata alone doesn't run the JSON constructors or load the JPEG encoder.
            _ = JsonSerializer.Deserialize<ConsoleShareRequest>("""{"transport":{"desktopProcess":{}}}"""u8, Json.Options);
            _ = JsonSerializer.Deserialize<Request>("""{"args":{}}"""u8, Json.Options);
            using var sample = new CapturedDesktop(new Bitmap(16, 16), DateTimeOffset.UnixEpoch, new(0, 0, 16, 16, ""), "", 0);
            _ = DesktopCapture.EncodeJpeg(sample, 16, 65, 0, includeBase64: false);
            _ = JsonSerializer.SerializeToUtf8Bytes(Reply.Success("", sample.Geometry), Json.Options);
        }
        catch (Exception ex) when (ex is NotSupportedException or InvalidOperationException or ArgumentException or
            AmbiguousMatchException or JsonException or System.Runtime.InteropServices.ExternalException or IOException)
        { Trace.WriteLine("Sender preparation deferred: " + ex.GetType().Name); }
        try
        {
            PrepareNotice(notice);
#if !RD_NATIVE_DESKTOP
            // Paint only RD's controls. Shown and its countdown still wait for approval.
            using var surface = new Bitmap(notice.Width, notice.Height);
            notice.DrawToBitmap(surface, notice.ClientRectangle);
#endif
        }
        catch (Exception ex) when (ex is System.Runtime.InteropServices.ExternalException or ArgumentException)
        { Trace.WriteLine("Notice preparation deferred: " + ex.GetType().Name); }
        // Pump during locked standby. The bootstrap read wakes this wait immediately.
        var ready = ((IAsyncResult)incoming).AsyncWaitHandle;
        while (!ready.WaitOne(50))
        {
            Forms.Application.DoEvents();
            if (notice.IsDisposed) throw new OperationCanceledException();
        }
    }

    internal static int Run(string name, bool presenceTray = false)
    {
        const string prefix = ConsoleShareBroker.Prefix;
        if (!name.StartsWith(prefix, StringComparison.Ordinal) || !Guid.TryParseExact(name[prefix.Length..], "N", out _) ||
            !Environment.UserInteractive || Native.IsElevated()) return 3;
        using var lifetime = new CancellationTokenSource(TimeSpan.FromSeconds(22));
        try
        {
            UiCulture.Initialize(presenceTray ? LanguagePreference.Load(Vault.DefaultRoot) : null);
            ApplicationConfiguration.Initialize();
            using var self = Process.GetCurrentProcess();
            int session = self.SessionId;
            bool SameUnlockedSession() => InteractiveProcessLauncher.ActiveConsoleSessionId == session &&
                InteractiveProcessLauncher.SessionLocked(session) == false;
            bool Active() => SameUnlockedSession() && DesktopCapture.OnInputDesktop("Default");
            var ct = lifetime.Token;
            using var bootstrap = new NamedPipeClientStream(".", name, PipeDirection.InOut, PipeOptions.Asynchronous, TokenImpersonationLevel.Identification);
            bootstrap.ConnectAsync(ct).GetAwaiter().GetResult();
            SupportPipeIdentity.VerifyServer(bootstrap);
            if (presenceTray) return ShowReady(bootstrap, session, Wire.ReadAsync<string>(bootstrap, ct).GetAwaiter().GetResult());
            // The verified broker closes this ungranted pipe when the video lease or console ends.
            lifetime.CancelAfter(Timeout.InfiniteTimeSpan);
            Json.Options.MakeReadOnly(populateMissingResolver: true);
            var incoming = ReadRequestAsync(bootstrap, ct);
            using var notice = new SessionNotice();
            using var context = new Forms.ApplicationContext();
            using var icon = MainForm.LoadApplicationIcon();
            using var tray = Tray(icon, UiText.SupportActive);
            using var timer = new Forms.Timer { Interval = 250 };
            static void PrepareStandby()
            {
                foreach (var type in new[] { typeof(ConsoleShareRequest), typeof(Request), typeof(Reply), typeof(DesktopGeometry), typeof(bool) })
                    _ = Json.Options.GetTypeInfo(type);
                // Compile only. Do not invoke the pipe or capture methods here.
                RuntimeHelpers.PrepareDelegate((Func<DesktopTransport, NamedPipeServerStream>)AgentServer.CreateDesktopPipe);
                RuntimeHelpers.PrepareDelegate((Func<int, string?, CaptureBuffer?, bool, BitmapCaptureResult>)DesktopCapture.CaptureBitmap);
                RuntimeHelpers.PrepareDelegate((Func<CapturedDesktop, int, int, long, bool, EncodedJpeg>)DesktopCapture.EncodeJpeg);
            }
            bool prepared = !incoming.IsCompleted;
            if (prepared) PrepareStandby();
            if (!incoming.IsCompleted && InteractiveProcessLauncher.SessionLocked(session) == true)
            {
                timer.Start(); // No handlers until the broker supplies a verified request.
                WarmLockedNotice(notice, incoming);
            }
            var request = incoming.GetAwaiter().GetResult();
            lifetime.CancelAfter(TimeSpan.FromSeconds(22));
            var transport = request.Transport;
            using var identity = WindowsIdentity.GetCurrent();
#if RD_NATIVE_DESKTOP
            var mode = Attended.Check(session, transport.DesktopProcess.SessionId, transport.DesktopProcess.ProcessId,
                (identity.User is { } user && user.Value == transport.DesktopProcess.UserSid ? 1 : 0) | (!identity.IsSystem ? 2 : 0) |
                (request.MachineScope != null ? 4 : 0) | (request.MachineScope != null && WindowsSharing.Enabled(request.MachineScope) ? 8 : 0) |
                (request.AlreadyApproved ? 16 : 0));
            if (mode == RequestMode.Deny) return 3;
            long WaitForDesktop() => Attended.Wait(mode == RequestMode.Machine ? 1 : 0, () =>
            {
                try
                {
                    if (ct.IsCancellationRequested || InteractiveProcessLauncher.ActiveConsoleSessionId != session) return -1;
                    return Active() ? 1 : 0;
                }
                catch { return -1; }
            });
            bool prepareDuringUnlock = mode == RequestMode.Machine && !Active();
#else
            if (session <= 0 || identity.IsSystem || identity.User?.Value != transport.DesktopProcess.UserSid ||
                transport.DesktopProcess.ProcessId != self.Id || transport.DesktopProcess.SessionId != session) return 3;
            // Never acknowledge a share during Welcome.
            long WaitForDesktop()
            {
                long started = Environment.TickCount64;
                long deadline = started + (request.MachineScope != null ? 15000 : 4000);
                while (Environment.TickCount64 < deadline && !ct.IsCancellationRequested && !Active() &&
                    InteractiveProcessLauncher.ActiveConsoleSessionId == session)
                    Thread.Sleep(10);
                return Environment.TickCount64 - started;
            }
            // A cold login can deliver the request immediately. Use Welcome for the same preparation.
            bool prepareDuringUnlock = request.MachineScope != null && WindowsSharing.Enabled(request.MachineScope) && !Active();
#endif
            var waiting = prepareDuringUnlock ? Task.Run(WaitForDesktop, ct) : null;
            if (prepareDuringUnlock)
            {
                if (!prepared) PrepareStandby();
                PrepareNotice(notice);
            }
            long desktopWaitMs = waiting == null ? WaitForDesktop() : waiting.GetAwaiter().GetResult();
#if RD_NATIVE_DESKTOP
            ShareState Current(bool established = false, bool closed = false)
            {
                if (closed || ct.IsCancellationRequested) return Attended.State(16);
                bool unlocked = SameUnlockedSession();
                return Attended.State((unlocked ? 1 : 0) | (unlocked && DesktopCapture.OnInputDesktop("Default") ? 2 : 0) |
                    (request.MachineScope == null || WindowsSharing.Enabled(request.MachineScope) ? 4 : 0) |
                    (established ? 8 : 0));
            }
            bool Authorized() => Current() == ShareState.Active;
            if (!Authorized()) return 3;
            if (mode == RequestMode.Prompt && (!NativeSessionNotice.AskToShare(Active, ct) || !Authorized())) return 0;
#else
            if (!Active() || request.MachineScope != null && !WindowsSharing.Enabled(request.MachineScope)) return 3;
            bool Authorized() => Active() && (request.MachineScope == null || WindowsSharing.Enabled(request.MachineScope));
            if (!request.AlreadyApproved && request.MachineScope == null)
            {
                using var invitation = new SupportConnectionNotice(requestAccess: true);
                void CheckInvitation(object? sender, EventArgs e) { if (ct.IsCancellationRequested || !Active()) invitation.Close(); }
                timer.Tick += CheckInvitation;
                timer.Start();
                Forms.Application.Run(invitation);
                timer.Stop();
                timer.Tick -= CheckInvitation;
                if (!invitation.AccessApproved || !Active()) return 0;
            }
#endif
            using var control = AgentServer.CreateDesktopPipe(transport);
            var handshake = Task.Run(async () =>
            {
                await Wire.WriteAsync(bootstrap, true, ct);
                await control.WaitForConnectionAsync(ct);
                await AgentServer.VerifyDesktopClientAsync(control, transport, ct);
            }, ct);

            var sender = new DesktopStreamSender(userDesktopWaitMs: desktopWaitMs);
            using var shutdown = new WindowsShutdown(() =>
            {
                if (!handshake.IsCompletedSuccessfully) return;
                try { control.WriteByte(WindowsShutdown.ShutdownSignal); } catch (Exception ex) when (ex is IOException or ObjectDisposedException) { }
                sender.NotifyShutdown();
            });
            PrepareNotice(notice);
            // An authenticated, machine-approved request can paint while the service attaches.
            // No data pipe is released until both the notice and controller proof are ready.
            if (request.MachineScope == null) handshake.GetAwaiter().GetResult();
            Task? closed = null;
            ct.ThrowIfCancellationRequested();
            SessionNotice? details = null;
            void CloseShare() { lifetime.Cancel(); context.ExitThread(); }
            void EndSupport(object? sender, EventArgs e)
            {
                // Distinguish an explicit local stop from Windows closing the desktop.
                try { if (handshake.IsCompletedSuccessfully) control.WriteByte(1); } catch (IOException) { }
                CloseShare();
            }
            void ViewSession(object? sender, EventArgs e)
            {
                if (details is { IsDisposed: false }) { details.Activate(); return; }
                if (!notice.IsDisposed) notice.Close();
                details = new SessionNotice(stayOpen: true);
                details.EndSupportRequested += EndSupport;
                details.Show();
            }
            tray.Click += ViewSession;
            notice.ViewSessionRequested += ViewSession;
            notice.EndSupportRequested += EndSupport;
            timer.Tick += (_, _) =>
            {
                // An established share can wait for a local Windows prompt. Authorization still requires Default.
#if RD_NATIVE_DESKTOP
                switch (Current(closed != null, closed?.IsCompleted == true))
                {
                    case ShareState.Close: CloseShare(); break;
                    case ShareState.End: EndSupport(null, EventArgs.Empty); break;
                }
#else
                bool active = closed == null ? Active() : SameUnlockedSession();
                if (ct.IsCancellationRequested || closed?.IsCompleted == true || !active) CloseShare();
                else if (request.MachineScope != null && !WindowsSharing.Enabled(request.MachineScope))
                    EndSupport(null, EventArgs.Empty);
#endif
            };
            timer.Start();
            var visible = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            _ = Task.Run(async () =>
            {
                try
                {
                    await handshake;
                    using var tools = transport.UserTools && request.MachineScope != null
                        ? new ConsoleUserOperations(Vault.DefaultRoot, () => closed is { IsCompleted: false } && Authorized())
                        : null;
                    await ServeAsync(transport, sender, control, visible.Task, tools, ct);
                }
                catch (Exception) when (ct.IsCancellationRequested) { }
                catch (Exception) { lifetime.Cancel(); }
            });
            notice.Shown += async (_, _) =>
            {
#if !RD_NATIVE_DESKTOP
                notice.Refresh();
#endif
                try
                {
                    await handshake;
                    if (ct.IsCancellationRequested || !Authorized()) { CloseShare(); return; }
                    closed = control.ReadAsync(new byte[1], ct).AsTask();
                    if (closed.IsCompleted) { CloseShare(); return; }
                    // Interrupt in-flight tools as soon as the verified control pipe closes.
                    _ = closed.ContinueWith(_ => lifetime.Cancel(), ct, TaskContinuationOptions.ExecuteSynchronously, TaskScheduler.Default);
                    lifetime.CancelAfter(Timeout.InfiniteTimeSpan);
                    visible.SetResult();
                    ShowActiveTray(tray, EndSupport);
                }
                catch (Exception) { CloseShare(); }
            };
            if (!Authorized() || ct.IsCancellationRequested) return 3;
            notice.Show();
            Forms.Application.Run(context);
            details?.Dispose();
            return 0;
        }
        catch (Exception ex) { Trace.WriteLine("Desktop share closed: " + ex.GetType().Name); return 2; }
        finally { lifetime.Cancel(); if (!presenceTray) Native.ReleaseAllInput(); }
    }

    private static async Task ServeAsync(DesktopTransport transport, DesktopStreamSender sender, Stream control,
        Task? visible, ConsoleUserOperations? tools, CancellationToken ct)
    {
        while (!ct.IsCancellationRequested)
        {
            var pipe = AgentServer.CreateDesktopPipe(transport);
            try
            {
                if (visible != null) await visible.WaitAsync(ct);
                var accepting = pipe.WaitForConnectionAsync(ct);
                if (visible != null) { await Wire.WriteAsync(control, true, ct); visible = null; }
                await accepting;
            }
            catch { pipe.Dispose(); throw; }
            _ = ServeOneAsync(pipe, transport, sender, tools, ct);
        }
    }

    private static async Task ServeOneAsync(NamedPipeServerStream pipe, DesktopTransport transport, DesktopStreamSender sender,
        ConsoleUserOperations? tools, CancellationToken ct)
    {
        using (pipe)
        try
        {
            await AgentServer.VerifyDesktopClientAsync(pipe, transport, ct);
            var r = await Wire.ReadAsync<Request>(pipe, ct);
            if (!IsDesktopOperation(r.Operation))
            {
                if (tools != null) await tools.ServeAsync(pipe, r, ct);
                else await Wire.WriteAsync(pipe, Reply.Failure(r.Id, "screen_share_only", "Only screen sharing is available."), ct);
                return;
            }
            if (!Guid.TryParse(r.Id, out _) || !DesktopCapture.UserDesktopIsActive ||
                InteractiveProcessLauncher.ActiveConsoleSessionId != transport.DesktopProcess.SessionId) return;
            if (r.Operation == "screen.stream")
            {
                try { await sender.StreamAsync(pipe, r, ct, false); }
                finally { Native.ReleaseAllInput(); }
                return;
            }
            object result;
            if (r.Operation == "monitors") result = DesktopCapture.Monitors();
            else if (r.Operation == "screenshot")
            {
                using var buffer = new CaptureBuffer(allowPrivileged: false);
                result = DesktopCapture.CaptureStream(r.Args.Int("monitor"), r.Args.Int("maxWidth"), r.Args.Int("quality", 85), 0, null, buffer).Frame!;
            }
            else if (r.Operation == "ui.input")
            {
                ValidateInputRequest(r);
                ct.ThrowIfCancellationRequested();
                result = Input(r.Args);
                sender.WakeCapture(false);
            }
            else { sender.WakeCapture(); result = new { requested = true }; }
            await Wire.WriteAsync(pipe, Reply.Success(r.Id, result), ct);
        }
        catch (Exception ex) { Trace.WriteLine("Desktop share request closed: " + ex.GetType().Name); }
    }

    internal static void ValidateInputRequest(Request request)
    {
        if (request.Operation != "ui.input" || !Guid.TryParse(request.Id, out _) || request.Args.GetRawText().Length > 32768)
            throw new ArgumentException("Expected a bounded desktop input request.");
    }

    private static object Input(JsonElement args)
    {
        if (args.Str("kind") == "batch")
        {
            var events = args.GetProperty("events");
            if (events.GetArrayLength() is < 1 or > 16 || events.EnumerateArray().Any(e => e.Str("kind") is "batch" or "release"))
                throw new ArgumentException("Invalid input batch.");
            if (events.GetArrayLength() == 2 && Operations.IsStationaryClick(events[0], events[1]) &&
                !events[0].TryGetProperty("focusedPasswordField", out _) && !events[1].TryGetProperty("focusedPasswordField", out _))
                return Input(Operations.StationaryClick(events[0]));
            bool applied = true;
            foreach (var item in events.EnumerateArray())
                if (Input(item) is SharedPointerReply { Applied: false }) applied = false;
            return new { sent = true, applied };
        }
        if (args.Str("kind") is not ("move" or "down" or "up" or "click" or "wheel" or "pointer" or "pointerLeave" or
            "keyDown" or "keyUp" or "text" or "keepAlive" or "release") || args.TryGetProperty("focusedPasswordField", out _))
            throw new UnauthorizedAccessException("Only desktop input is available.");
        return Native.HandleSharedInput(args);
    }
}
