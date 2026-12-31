using System.Buffers;
using System.IO.Pipes;
using System.Security.Principal;
using System.Text.Json;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using Wire = RemoteDebugger.NativeRpc;
#endif

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private readonly DesktopTransport? desktopTransport;
    private long attachedGeneration;
    internal bool UsesDesktopTransport => desktopTransport != null;

    // The desktop process owns support operations after sign-in. The service
    // attests both pipe endpoints, while the old process keeps the network TLS.
    internal static NamedPipeServerStream CreateDesktopPipe(DesktopTransport transport)
    {
        var security = SupportPipeSecurity.Create(transport.DesktopProcess.UserSid);
        security.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(transport.DesktopProcess.UserSid),
            PipeAccessRights.CreateNewInstance, System.Security.AccessControl.AccessControlType.Allow));
        return NamedPipeServerStreamAcl.Create(transport.Name, PipeDirection.InOut, NamedPipeServerStream.MaxAllowedServerInstances,
            PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 0, 0, security);
    }

    private async Task AcceptDesktopAsync(DesktopTransport transport)
    {
        try
        {
            while (!stop.IsCancellationRequested)
            {
                var pipe = CreateDesktopPipe(transport);
                try { await pipe.WaitForConnectionAsync(stop.Token); }
                catch { pipe.Dispose(); throw; }
                if (!slots.Wait(0)) { pipe.Dispose(); continue; }
                _ = ServeDesktopAsync(pipe, transport);
            }
        }
        catch (OperationCanceledException) when (stop.IsCancellationRequested) { }
        catch (Exception ex)
        {
            Status?.Invoke("Desktop support channel unavailable: " + ex.GetType().Name);
            await TerminateAsync();
        }
    }

    internal static async Task VerifyDesktopClientAsync(NamedPipeServerStream pipe, DesktopTransport transport, CancellationToken ct)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        deadline.CancelAfter(TimeSpan.FromSeconds(5));
        if (!SupportPipeIdentity.GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid) || pid != transport.NetworkProcessId ||
            !Safety.Equal(await Wire.ReadAsync<string>(pipe, deadline.Token), transport.Proof))
            throw new UnauthorizedAccessException("Unverified desktop transport.");
    }

    private async Task ServeDesktopAsync(NamedPipeServerStream pipe, DesktopTransport transport)
    {
        using (pipe)
        {
            bool forwarded = false;
            try
            {
                await VerifyDesktopClientAsync(pipe, transport, stop.Token);
                CancellationToken lifetime = default;
                if (transport is { ServiceOwned: true, PendingRestartBinding: not null })
                {
                    if (UnattendedSupport.IsWorker || !DesktopIsCurrent(transport)) return;
                    forwarded = true;
                    await ServeAsync(pipe); // Full TLS, private access, and power.resume checks.
                    return;
                }
                if (transport.ServiceOwned)
                {
                    using var setup = CancellationTokenSource.CreateLinkedTokenSource(stop.Token);
                    setup.CancelAfter(TimeSpan.FromSeconds(5));
                    var message = await Wire.ReadAsync<JsonElement>(pipe, setup.Token);
                    if (message.ValueKind == JsonValueKind.Object)
                    {
                        // A synchronous capture can block during a display change. Keep the
                        // bounded pipe listener available for the next desktop in the meantime.
                        await Task.Yield();
                        await ServeTransitionAsync(pipe, transport, message, setup);
                        return;
                    }
                    if (message.ValueKind == JsonValueKind.True)
                    {
                        var handoff = await Wire.ReadAsync<DesktopHandoff>(pipe, setup.Token);
                        await Task.Yield(); // Let the listener accept a sign-in frame request during verification.
                        await ControlDesktopAsync(pipe, transport, handoff);
                        return;
                    }
                    if (message.ValueKind != JsonValueKind.False || !DesktopIsCurrent(transport)) return;
                    lock (authLock)
                    {
                        if (attachedGeneration == 0 || !Session.Connected || !SupportEnabled || tokenHash.Length == 0) return;
                        lifetime = grantLifetime.Token;
                    }
                }
                forwarded = true; // ServeAsync releases the slot.
                await ServeAsync(pipe, localDesktop: true, desktopLifetime: lifetime);
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or OperationCanceledException or
                ObjectDisposedException or InvalidDataException or System.Text.Json.JsonException or System.ComponentModel.Win32Exception) { }
            finally { if (!forwarded) slots.Release(); }
        }
    }

    private static bool DesktopIsCurrent(DesktopTransport transport, bool? expectedLock = null)
    {
        var desktop = transport.DesktopProcess;
        if (desktop.SessionId <= 0 || desktop.SessionId != InteractiveProcessLauncher.ActiveConsoleSessionId) return false;
        if (!UnattendedSupport.IsWorker) return desktop.UserSid != UnattendedSupport.SystemSid;
        if (UnattendedSupport.IsPresence || desktop.UserSid != UnattendedSupport.SystemSid) return false;
        var console = InteractiveProcessLauncher.ConsoleSession();
        return console.Id == desktop.SessionId && ((expectedLock ?? UnattendedSupport.IsLockScreenOnly)
            ? console.UserSid != null && InteractiveProcessLauncher.SessionLocked(console.Id) == true
            : console.UserSid == null);
    }

#if RD_NATIVE_DESKTOP
    private static class DesktopHandoffApi
    {
        internal delegate int Grant(long generation, long remainingTicks, int facts);
        internal delegate DesktopStart Start(long generation, int facts);
        internal delegate int Interrupted(int facts);
        internal static readonly Grant Eligible = NativeFrames.Export<Grant>("rd_receiver_desktop_grant");
        internal static readonly Start Options = NativeFrames.Export<Start>("rd_receiver_desktop_start");
        internal static readonly Interrupted Lost = NativeFrames.Export<Interrupted>("rd_receiver_desktop_interrupted");
    }
#endif

    internal static bool ValidDesktopGrant(DesktopHandoff grant, string fingerprint, string binary, bool signIn, DateTimeOffset now) =>
#if RD_NATIVE_DESKTOP
        DesktopHandoffApi.Eligible(grant.DesktopGeneration, (grant.ExpiresUtc - now).Ticks,
            (grant.UpdateOnly ? 1 : 0) | (grant.AcceptedRestartTicketHash != null ? 2 : 0) |
            (grant.MobileKey != null ? 4 : 0) | (signIn ? 8 : 0)) == 1 &&
#else
        grant.DesktopGeneration > 0 && !grant.UpdateOnly && grant.AcceptedRestartTicketHash == null &&
        grant.ExpiresUtc > now && grant.ExpiresUtc <= now.AddSeconds(35) &&
#endif
        grant.Fingerprint == fingerprint && grant.BinaryHash == binary && ValidPrivateIdentity(grant.ControllerFingerprint) &&
        PairingExchange.ValidHash(grant.GrantHash) && PairingExchange.ValidHash(grant.ControllerHash) &&
        (grant.MobileKey == null || !signIn && grant.MobileKey.Length == 124 &&
            Convert.TryFromBase64String(grant.MobileKey, stackalloc byte[91], out int bytes) && bytes == 91);

    private async Task ControlDesktopAsync(Stream pipe, DesktopTransport transport, DesktopHandoff grant)
    {
        if (privateProfile == null || PrivateAccess.IsRemoved(securityRoot, privateProfile) ||
            ProcessIdentity.Capture(Environment.ProcessId) != transport.DesktopProcess || !DesktopIsCurrent(transport, grant.LockScreenOnly) ||
            !ValidDesktopGrant(grant, Fingerprint, ExecutableIdentity.Sha256, UnattendedSupport.IsWorker, DateTimeOffset.UtcNow)) return;
        CancellationToken lifetime;
        lock (authLock)
        {
            if (attachedGeneration != 0 || !SupportEnabled || privateRemoved != 0 || terminating != 0 || disposed != 0 ||
                tokenHash.Length != 0 || Session.HasPaired) return;
            if (UnattendedSupport.IsWorker)
                UnattendedSupport.SetLockScreenSession(grant.LockScreenOnly ? transport.DesktopProcess.SessionId : null);
            Volatile.Write(ref attachedGeneration, grant.DesktopGeneration);
            tokenHash = grant.GrantHash;
            controllerBinaryHash = grant.ControllerHash;
            controllerMobileKey = grant.MobileKey;
            BindController(grant.ControllerFingerprint);
            updates.ResetControllerSynchronization();
            lifetime = grantLifetime.Token;
            // A fresh local start ensures the usual visible notice on each desktop attachment.
            session.Pair(grant.MobileKey == null && Safety.Equal(controllerBinaryHash, ExecutableIdentity.Sha256),
                mobileController: grant.MobileKey != null);
        }
        try
        {
            using var control = CancellationTokenSource.CreateLinkedTokenSource(stop.Token, lifetime);
            control.CancelAfter(TimeSpan.FromSeconds(5));
            if (!UnattendedSupport.IsWorker) _ = Task.Run(() => StartMaintenanceAsync(lifetime), lifetime);
            Status?.Invoke(grant.MobileKey == null ? "Controller paired." : "Phone controller paired.");
            await Wire.WriteAsync(pipe, true, control.Token);
            while (true)
            {
                control.CancelAfter(TimeSpan.FromSeconds(5));
                bool connected = await Wire.ReadAsync<bool>(pipe, control.Token);
                if (!DesktopIsCurrent(transport)) return;
                if (connected) session.Observe();
                else session.Disconnect();
                await Wire.WriteAsync(pipe, await HeartbeatMaintenanceAsync(control.Token), control.Token);
            }
        }
        finally
        {
            // Only the local attachment ended. The listener remains available for a new grant.
            try { ClearActiveGrant(); }
            finally
            {
                lock (authLock)
                {
                    if (terminating == 0) session.ResetForPairing();
                    if (UnattendedSupport.IsWorker) UnattendedSupport.SetLockScreenSession(null);
                    Volatile.Write(ref attachedGeneration, 0);
                }
            }
        }
    }

    private static async Task<NamedPipeClientStream> OpenDesktopAsync(CancellationToken ct)
    {
        DesktopTransport? transport;
        while ((transport = UnattendedSupport.Desktop) == null) await Task.Delay(100, ct);
        return await OpenDesktopAsync(transport, ct);
    }

    private static async Task<NamedPipeClientStream> OpenDesktopAsync(DesktopTransport transport, CancellationToken ct)
    {
        var pipe = new NamedPipeClientStream(".", transport.Name, PipeDirection.InOut, PipeOptions.Asynchronous, TokenImpersonationLevel.Identification);
        try
        {
            await pipe.ConnectAsync(ct);
            if (!SupportPipeIdentity.GetNamedPipeServerProcessId(pipe.SafePipeHandle, out uint pid) ||
                pid != transport.DesktopProcess.ProcessId || ProcessIdentity.Capture((int)pid) != transport.DesktopProcess)
                throw new UnauthorizedAccessException("The desktop pipe does not belong to the registered agent.");
            await Wire.WriteAsync(pipe, transport.Proof, ct);
            return pipe;
        }
        catch { pipe.Dispose(); throw; }
    }

    private async Task ContinueDesktopScreenAsync(Stream network, Request request, StreamAcknowledgements? acknowledgements, CancellationToken ct)
    {
        if (acknowledgements == null) { await ForwardDesktopAsync(network, request, null, ct); return; }
        await streamSender.SendStreamControlAsync(network, acknowledgements, new { type = "desktop_switching" }, ct);
        Native.ReleaseAllInput();
        await using var desktop = await OpenDesktopAsync(ct);
        await Wire.WriteAsync(desktop, request, ct);
        var start = RemoteClient.Require(await Wire.ReadAsync<Reply>(desktop, ct));
        if (start.Str("type") != "stream_started") throw new InvalidDataException("Missing signed-in desktop negotiation.");
        await streamSender.SendStreamControlAsync(network, acknowledgements, new { type = "stream_geometry", codec = start.Str("codec"),
            geometry = start.GetProperty("geometry"), reason = start.Str("reason"), signedOut = false }, ct);
        await RelayDesktopAsync(network, desktop, ct);
    }

    private static async Task ForwardDesktopAsync(Stream network, Request next, Request? open, CancellationToken ct)
    {
        await using var desktop = await OpenDesktopAsync(ct);
        if (open != null)
        {
            await Wire.WriteAsync(desktop, open, ct);
            RemoteClient.Require(await Wire.ReadAsync<Reply>(desktop, ct));
        }
        await Wire.WriteAsync(desktop, next, ct);
        await RelayDesktopAsync(network, desktop, ct);
    }

    [Flags] private enum DesktopStart { None = 0, Follow = 1, Retry = 2 }
    private static DesktopStart DesktopStartOptions(Request r)
    {
        if (r.Operation != "screen.stream" || r.DesktopGeneration <= 0) return DesktopStart.None;
        bool Option(string key) => r.Args.ValueKind == JsonValueKind.Object &&
            r.Args.TryGetProperty(key, out var value) && value.ValueKind == JsonValueKind.True;
#if RD_NATIVE_DESKTOP
        return DesktopHandoffApi.Options(r.DesktopGeneration, 1 | (r.Args.Str("codec") == "auto" ? 2 : 0) |
            (Option("followDesktop") ? 4 : 0) | (Option("retryDesktopStart") ? 8 : 0));
#else
        if (r.Args.Str("codec") != "auto" || !Option("followDesktop")) return DesktopStart.None;
        return Option("retryDesktopStart") ? DesktopStart.Follow | DesktopStart.Retry : DesktopStart.Follow;
#endif
    }

    private static bool CanRetryDesktopStart(Request r) => DesktopStartOptions(r).HasFlag(DesktopStart.Retry);

    private static bool DesktopStartInterrupted(Exception ex, bool negotiating, CancellationToken ct, CancellationToken local) =>
#if RD_NATIVE_DESKTOP
        DesktopHandoffApi.Lost((negotiating ? 1 : 0) | (ct.IsCancellationRequested ? 2 : 0) |
            (ex is IOException ? 4 : 0) | (ex is OperationCanceledException ? 8 : 0) | (local.IsCancellationRequested ? 16 : 0)) == 1;
#else
        negotiating && !ct.IsCancellationRequested && (ex is IOException || ex is OperationCanceledException && local.IsCancellationRequested);
#endif

    // A single service-side stream owns the viewer's negotiation, frame sequence and
    // ACK window. Replacing a capture pipe never requires another viewer request.
    private sealed class ConsoleVideo(StreamAcknowledgements acks) : IDisposable
    {
        internal readonly StreamAcknowledgements Acks = acks;
        internal long Sequence;
#if RD_NATIVE_DESKTOP
        internal NativeVideoHandoff Handoff;
        internal bool Started => Handoff.Started;
        internal long? LostAt => Handoff.LostAt;
        internal int LostSession => Handoff.LostSession;
        internal bool FromSignIn => Handoff.FromSignIn;
#else
        internal bool Started;
        internal long? LostAt;
        internal int LostSession;
        internal bool FromSignIn, ShowingTransition;
        internal string? Progress;
#endif
        internal readonly TransitionTiming Transition = new();
        internal DesktopTransport? Source;
        internal string? SourceChange;
        internal Stream? Reader;
        internal void ReleaseSource()
        {
            Reader?.Dispose();
            Reader = null;
            Source = null;
            SourceChange = null;
        }
        public void Dispose() => ReleaseSource();
    }

    private async Task StreamConsoleAsync(Stream network, Request request, CancellationToken ct)
    {
        bool preview = request.Args.TryGetProperty("transitionVideo", out var enabled) && enabled.ValueKind == JsonValueKind.True;
        // The service-owned stream can outlive every tray process that held the PC awake.
        PowerHold? active = null;
        try { if (PowerHoldPolicy.ShouldHoldForAgent(Session)) active = PowerHold.Acquire(); }
        catch (System.ComponentModel.Win32Exception) { }
        using var hold = active;
        if (preview) Interlocked.Increment(ref consoleVideos);
        try { await FollowConsoleVideoAsync(network, request, preview, ct); }
        finally { if (preview) Interlocked.Decrement(ref consoleVideos); }
    }

    private async Task FollowConsoleVideoAsync(Stream network, Request request, bool preview, CancellationToken ct)
    {
        await using var acks = new StreamAcknowledgements(network, ct, session.Observe, interactive: true);
        using var video = new ConsoleVideo(acks);
#if !RD_NATIVE_DESKTOP
        long idleAt = 0;
#endif
        while (!ct.IsCancellationRequested)
        {
            if (streamSender.Shutdown.IsCancellationRequested)
            {
                if (video.Started) await streamSender.SendShutdownAsync(network, ct);
                else await Wire.WriteAsync(network, Reply.Failure(request.Id, "device_shutting_down", "Windows is shutting down."), ct);
                return;
            }
            var source = serviceDesktop;
            if (source is { Ready: true, Available: true } && DesktopRequestAllowed(source.State.Mode, request.Operation))
            {
                if (!Session.Ready || !SupportEnabled || updateOnly || controllerMobileKey != null ||
                    !await PermitPrivateRequestAsync(request.Operation, false, ct)) return;
                video.ReleaseSource();
                var args = request.Args.Deserialize<Dictionary<string, JsonElement>>(Json.Options)!;
                args["servicePull"] = Json.Element(true);
                var current = request with { DesktopGeneration = source.State.Generation };
                if (current.DesktopGeneration != request.DesktopGeneration && request.Args.Int("monitor") != 0)
                    args["monitor"] = Json.Element(0);
                current = current with { Args = Json.Element(args) };
#if !RD_NATIVE_DESKTOP
                var previousLoss = video.LostAt;
#endif
                if (!await StreamServiceDesktopAsync(network, current, source, ct, video)) return;
#if !RD_NATIVE_DESKTOP
                if (previousLoss != video.LostAt) idleAt = Environment.TickCount64 + 1000;
#endif
                if (source != serviceDesktop || streamSender.Shutdown.IsCancellationRequested) continue;
            }
            long tick = Environment.TickCount64;
            bool waiting = source is not { Ready: true, Available: true };
#if RD_NATIVE_DESKTOP
            bool pulled = waiting && preview && video.LostAt != null && await SendTransitionFrameAsync(network, video, source, ct);
            if (!pulled && waiting && serviceDesktop is { Ready: true, Available: true }) continue;
            if (!pulled) video.ReleaseSource();
            var wait = video.Handoff.Gap(tick, pulled, !waiting && source?.State.Mode == ReceiverMode.Presence);
            if (wait.Switching)
                await streamSender.SendStreamControlAsync(network, acks, new { type = "desktop_switching", serviceVideo = true, followDesktop = false }, ct);
            if (wait.Idle)
                await streamSender.SendStreamControlAsync(network, acks, new { type = "stream_idle" }, ct);
            if (wait.Delay == 0) continue;
            int delay = wait.Delay;
            using var retiring = wait.Retiring && source != null
                ? CancellationTokenSource.CreateLinkedTokenSource(ct, source.Stop.Token) : null;
#else
            bool initialGap = video.LostAt is { } lost && tick - lost < 350 && video.Transition.First == null;
            if (waiting && video.LostAt != null && preview && await SendTransitionFrameAsync(network, video, source, ct))
            {
                if (Environment.TickCount64 >= idleAt)
                {
                    if (video.Transition.Last is not { } last || tick - video.LostAt - last >= 900)
                        await streamSender.SendStreamControlAsync(network, acks, new { type = "stream_idle" }, ct);
                    idleAt = Environment.TickCount64 + 1000;
                }
                // A verified pipe can still return no sample or a blank surface.
                // Charge the pull against the short startup interval until the first live JPEG.
                int interval = initialGap && video.Transition.First == null ? 8 : 33;
                int remaining = (int)Math.Max(0, interval - (Environment.TickCount64 - tick));
                if (remaining > 0) await captureReady.WaitAsync(remaining, ct);
                continue;
            }
            if (waiting && serviceDesktop is { Ready: true, Available: true }) continue;
            video.ReleaseSource();
            if (video.ShowingTransition)
            {
                video.ShowingTransition = false;
                await streamSender.SendStreamControlAsync(network, acks, new { type = "desktop_switching", serviceVideo = true, followDesktop = false }, ct);
                idleAt = Environment.TickCount64 + 1000;
            }
            if (video.Started && Environment.TickCount64 >= idleAt)
            {
                await streamSender.SendStreamControlAsync(network, acks, new { type = "stream_idle" }, ct);
                idleAt = Environment.TickCount64 + 1000;
            }
            // The outgoing user's video can close before its consent pipe. Wake on
            // retirement, even if the replacement desktop is not ready yet.
            using var retiring = initialGap && !waiting && source is { State.Mode: ReceiverMode.Presence }
                ? CancellationTokenSource.CreateLinkedTokenSource(ct, source.Stop.Token) : null;
            int delay = initialGap ? 8 : 25;
#endif
            if (retiring != null && (!source!.Ready || serviceDesktop != source)) continue;
            try { await captureReady.WaitAsync(delay, retiring?.Token ?? ct); }
            catch (OperationCanceledException) when (retiring != null && !ct.IsCancellationRequested) { }
        }
    }

    private async Task<bool> StreamServiceDesktopAsync(Stream network, Request request, DesktopBinding binding, CancellationToken ct,
        ConsoleVideo? video = null)
    {
        using var local = CancellationTokenSource.CreateLinkedTokenSource(binding.Stop.Token, ct, streamSender.Shutdown);
        // A disappearing helper can interrupt negotiation before there is a packet stream to switch.
        // Never retry after beginning a network write, or after the controller grant is cancelled.
        bool negotiating = true;
        try
        {
            if (binding.Ready && binding.Available && MatchesDesktop(request.DesktopGeneration, binding.State.Generation, initialDesktop))
            {
                bool shared = binding.State.Mode == ReceiverMode.Presence;
                await using var pipe = shared ? await OpenShareAsync(request, local.Token) :
                    await OpenDesktopAsync(binding.State.Transport!, local.Token);
                if (!shared)
                {
                    await Wire.WriteAsync(pipe, false, local.Token);
                    await Wire.WriteAsync(pipe, request, local.Token);
                }
                var start = await Wire.ReadAsync<Reply>(pipe, local.Token);
                long repliedAt = Environment.TickCount64;
                local.Token.ThrowIfCancellationRequested();
                if (video != null)
                {
                    if (serviceDesktop != binding || !binding.Ready || !binding.Available) return true;
#if RD_NATIVE_DESKTOP
                    var decision = video.Handoff.Open(start.Ok, start.Error, start.Ok && start.Data.Str("type") == "stream_started");
                    if (decision == NativeVideoHandoff.Negotiation.Retry) return true;
                    negotiating = false;
                    if (decision is not (NativeVideoHandoff.Negotiation.First or NativeVideoHandoff.Negotiation.Geometry)) return false;
#else
                    if (!start.Ok && start.Error is "session_changed" or "stream_failed") return true;
                    negotiating = false;
                    if (!start.Ok || start.Data.Str("type") != "stream_started") return false;
#endif
                    var config = start.Data.Deserialize<Dictionary<string, JsonElement>>(Json.Options)!;
                    config["serviceVideo"] = Json.Element(true);
                    config["desktopGeneration"] = Json.Element(binding.State.Generation);
                    // Measure locally, including the pipe transit, never the offset between PCs.
                    long afterCapture = Math.Max(0, start.Data.Long("captureToReplyMs"));
                    config["desktopTiming"] = Json.Element(new DesktopHandoffTiming(binding.State.Generation,
                        video.LostAt is { } lost ? Math.Max(0, binding.ObservedAt - lost) : null,
                        binding.ReadyAt - binding.ObservedAt, Math.Max(0, repliedAt - binding.ReadyAt - afterCapture),
                        UserDesktopWaitMs: start.Data.Long("userDesktopWaitMs"), Transition: video.Transition.Snapshot(), Setup: binding.Setup));
#if RD_NATIVE_DESKTOP
                    if (decision == NativeVideoHandoff.Negotiation.First)
#else
                    video.ShowingTransition = false;
                    if (!video.Started)
#endif
                    {
                        await Wire.WriteAsync(network, Reply.Success(request.Id, config), ct);
#if !RD_NATIVE_DESKTOP
                        video.Started = true;
#endif
                    }
                    else
                    {
                        config["type"] = Json.Element("stream_geometry");
                        await streamSender.SendStreamControlAsync(network, video.Acks, config, ct, frameFollows: true);
                    }
                    bool Current() => serviceDesktop == binding && binding.Ready && binding.Available &&
                        SupportEnabled && !updateOnly && privateRemoved == 0 && Session is { Connected: true, Ready: true } &&
                        AccessCurrent(false) && (!shared || consentedDesktop != null);
                    video.Sequence = await DesktopStreamSender.ForwardFramesAsync(network, pipe, video.Acks, local.Token, ct,
                        video.Sequence, binding.State.Generation, Current, shared ? () => binding.Ready = false : null);
                    if (streamSender.Shutdown.IsCancellationRequested) return true;
#if RD_NATIVE_DESKTOP
                    video.Handoff.Lost(binding.State.SessionId, binding.SignIn);
#else
                    video.LostAt = Environment.TickCount64;
                    video.LostSession = binding.State.SessionId;
                    video.FromSignIn = binding.SignIn;
#endif
                    video.Transition.Reset();
                    await streamSender.SendStreamControlAsync(network, video.Acks,
                        new { type = "desktop_switching", serviceVideo = true, followDesktop = false }, ct, frameFollows: true);
                    return true;
                }
                negotiating = false;
                if (!start.Ok && start.Error == "session_changed" && CanRetryDesktopStart(request))
                    start = start with { KeepAlive = true };
                await Wire.WriteAsync(network, start, ct);
                if (!start.Ok) return start.KeepAlive;
                await streamSender.RelayScreenPacketsAsync(network, pipe, local.Token, ct);
                return true;
            }
        }
        catch (Exception ex) when (DesktopStartInterrupted(ex, negotiating, ct, local.Token)) { }
        if (video != null) return true;
        if (!CanRetryDesktopStart(request)) return false;
        await Wire.WriteAsync(network, Reply.Failure(request.Id, "session_changed", "Windows is switching desktops.") with { KeepAlive = true }, ct);
        return true;
    }

    private static async Task RelayDesktopAsync(Stream network, Stream desktop, CancellationToken ct)
    {
        using var lifetime = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var outbound = PumpAsync(network, desktop, lifetime.Token);
        var inbound = PumpAsync(desktop, network, lifetime.Token);
        var completed = await Task.WhenAny(outbound, inbound);
        lifetime.Cancel();
        try { await Task.WhenAll(inbound, outbound); }
        catch (OperationCanceledException) when (completed.IsCompletedSuccessfully && !ct.IsCancellationRequested) { }
    }

    private static async Task PumpAsync(Stream source, Stream destination, CancellationToken ct)
    {
        byte[] buffer = ArrayPool<byte>.Shared.Rent(65536);
        try
        {
            while (await source.ReadAsync(buffer.AsMemory(), ct) is var count && count > 0)
            {
                await destination.WriteAsync(buffer.AsMemory(0, count), ct);
                await destination.FlushAsync(ct);
            }
        }
        finally { ArrayPool<byte>.Shared.Return(buffer, clearArray: true); }
    }
}
