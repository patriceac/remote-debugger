using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private int consoleVideos;
    internal bool WatchingConsoleVideo => Volatile.Read(ref consoleVideos) > 0 && UnattendedSupport.IsPresence &&
        privateProfile != null && Volatile.Read(ref privateRemoved) == 0 && SupportEnabled && !updateOnly &&
        Session is { Connected: true, Ready: true } && AccessCurrent(false);

    internal sealed class TransitionTiming
    {
        private readonly Dictionary<string, long> waits = new();
        private long lastCheck;
        private string? state;
        internal string State { set => Mark(value, Environment.TickCount64); }
        internal void Mark(string value, long now)
        {
            if (state != null) waits[state] = waits.GetValueOrDefault(state) + now - lastCheck;
            state = value;
            lastCheck = now;
        }
        internal void Begin(long lost) { if (state == null) Mark("initial_source", lost); }
        internal long? Event, First, Last, NewConsole, NewPipe;
        internal int Count;
        internal long MaxGap;
        private long lastPull, maxPull, maxBetweenPulls;
        private int busyReplies;
        internal void Pulled(long started, long finished, string? result)
        {
            if (lastPull != 0) maxBetweenPulls = Math.Max(maxBetweenPulls, started - lastPull);
            maxPull = Math.Max(maxPull, finished - started);
            lastPull = finished;
            if (result?.StartsWith("busy_", StringComparison.Ordinal) == true) busyReplies++;
        }
        internal TransitionVideoTiming? Snapshot()
        {
            if (state == null) return null;
            State = state;
            return new(state, Event, First, Last, Count, MaxGap, waits, busyReplies, maxPull, maxBetweenPulls, NewConsole, NewPipe);
        }
        internal void Reset()
        {
            state = null; waits.Clear(); Event = First = Last = NewConsole = NewPipe = null;
            Count = busyReplies = 0;
            MaxGap = lastPull = maxPull = maxBetweenPulls = 0;
        }
    }

#if RD_NATIVE_DESKTOP
    internal static bool MatchesTransition(WindowsConsoleChange? change, int session, bool fromSignIn, long lostAt, long now) =>
        NativeVideoHandoff.Matches(change, session, fromSignIn, lostAt, now);
    internal static bool MatchesVideoSource(WindowsConsoleChange? change, int lostSession, int activeSession, bool signedOut) =>
        NativeVideoHandoff.Source(change, lostSession, activeSession, signedOut);
    internal static bool EndingWindow(int lostSession, int session, long lost, long now, long deadline, bool ending) =>
        NativeVideoHandoff.Ending(lostSession, session, lost, now, deadline, ending);
#else
    internal static bool MatchesTransition(WindowsConsoleChange? change, int session, bool fromSignIn, long lostAt, long now) =>
        change != null && change.SessionId == session && change.IsFresh(now) && change.SignedOut != fromSignIn &&
        lostAt > 0 && now >= lostAt && now - lostAt < 12_000 && change.At >= lostAt - 1500;

    // A replacement console can display only the verified sign-in screen for the user who just logged off.
    internal static bool MatchesVideoSource(WindowsConsoleChange? change, int lostSession, int activeSession, bool signedOut) =>
        change != null && lostSession > 0 && activeSession > 0 && change.SessionId == lostSession &&
        (activeSession == lostSession || change.SignedOut && signedOut);

    internal static bool EndingWindow(int lostSession, int session, long lost, long now, long deadline, bool ending) =>
        ending && lostSession > 0 && lostSession == session && lost > 0 && now >= lost && now - lost < 12_000 && now < deadline;
#endif

    private sealed record TransitionReply(string State, EncodedJpeg? Image = null);

    // Exercise only the local codec and serializer. No desktop, pipe or retained image.
    internal static void PrepareTransitionCapture()
    {
        try
        {
            _ = DesktopCapture.LayoutId(); // Warm monitor geometry without capturing the desktop.
            using var blank = new CapturedDesktop(new System.Drawing.Bitmap(16, 16), DateTimeOffset.UtcNow,
                new(0, 0, 16, 16, ""), "", 0);
            _ = DesktopCapture.HasVisiblePixels(blank.Bitmap);
            var jpeg = DesktopCapture.EncodeJpeg(blank, 1280, 68, 0, includeBase64: false);
            _ = JsonSerializer.SerializeToUtf8Bytes(new TransitionReply("live", jpeg), Json.Options);
        }
        catch (Exception ex) when (ex is System.Runtime.InteropServices.ExternalException or ArgumentException or
            InvalidOperationException or NotSupportedException or IOException)
        { System.Diagnostics.Trace.WriteLine("Transition preparation deferred: " + ex.GetType().Name); }
    }

    internal const int TransitionTimeoutMs = 1500;
    internal static bool FreshSample(long requested, long now) =>
#if RD_NATIVE_DESKTOP
        NativeVideoHandoff.Fresh(requested, now);
#else
        now >= requested && now - requested < 500;
#endif
    private readonly TransitionGate sampling = new();
    internal sealed class TransitionRead(JsonElement message)
    {
        internal readonly JsonElement Message = message;
        internal volatile string Stage = "desktop";
    }

    // One active read and at most one expired native call still unwinding.
    internal sealed class TransitionGate
    {
        private TransitionRead? active, retiring;
        private long started;
        internal string? Begin(TransitionRead read, long now)
        {
            lock (this)
            {
                if (active != null)
                {
#if RD_NATIVE_DESKTOP
                    if (retiring != null || active == read ||
                        !NativeVideoHandoff.CanRetire(now - started, SameTransition(active.Message, read.Message))) return active.Stage;
#else
                    if (retiring != null || active == read || now - started < TransitionTimeoutMs ||
                        !SameTransition(active.Message, read.Message)) return active.Stage;
#endif
                    retiring = active;
                }
                else if (retiring != null && !SameTransition(retiring.Message, read.Message)) return retiring.Stage;
                active = read;
                started = now;
                read.Stage = "desktop";
                return null;
            }
        }

        internal bool End(TransitionRead read)
        {
            lock (this)
            {
                if (retiring == read) retiring = null;
                if (active != read) return false;
                active = null;
                return true;
            }
        }
    }

    // This request exists only on the attested local pipe. It has no controller
    // command, monitor selector, desktop grant, stored image, or input path.
    private async Task ServeTransitionAsync(Stream pipe, DesktopTransport transport, JsonElement message, CancellationTokenSource setup)
    {
        var ct = setup.Token;
        if (!UnattendedSupport.IsWorker || UnattendedSupport.IsPresence || !transport.ServiceOwned ||
            transport.DesktopProcess.UserSid != UnattendedSupport.SystemSid || !SupportEnabled || privateProfile == null ||
            PrivateAccess.IsRemoved(securityRoot, privateProfile) || !WindowsSharing.Enabled(WindowsSharingScope)) return;
        var id = message.Str("transition");
        int sessionId = transport.DesktopProcess.SessionId;
        if (sessionId != InteractiveProcessLauncher.ActiveConsoleSessionId) return;
        // Windows closes the user app before WTS sends SessionLogoff. Only a
        // positive OS shutdown signal in this exact leased console can bridge it.
        bool ending = id == "ending";
        int lostSession = message.Int("session");
        long lost = message.Long("lost");
        bool fromSignIn = FromSignIn(message);
        if ((UnattendedSupport.TransitionDeadline <= Environment.TickCount64 || !ending && UnattendedSupport.TransitionChange?.Id != id)
            && !await UnattendedSupport.PublishHandoffAsync(this, ct)) return;
        var change = UnattendedSupport.TransitionChange;
        bool Current() => ending
            ? EndingWindow(lostSession, sessionId, lost, Environment.TickCount64,
                UnattendedSupport.TransitionDeadline, SignedOutDesktop.SessionEnding)
            : Environment.TickCount64 < UnattendedSupport.TransitionDeadline &&
                change != null && change.Id == id && UnattendedSupport.TransitionChange == change &&
                MatchesTransition(change, lostSession, fromSignIn, lost, Environment.TickCount64) &&
                MatchesVideoSource(change, lostSession, sessionId,
                    change.SessionId != sessionId && !UnattendedSupport.IsLockScreenOnly && DesktopIsCurrent(transport, false));
        bool Allowed() => !ct.IsCancellationRequested && SupportEnabled && Current() &&
            sessionId == InteractiveProcessLauncher.ActiveConsoleSessionId && !PrivateAccess.IsRemoved(securityRoot, privateProfile) &&
            WindowsSharing.Enabled(WindowsSharingScope);
        if (!Current()) { await Wire.WriteAsync(pipe, new TransitionReply(ending ? "not_ending" : "change_expired"), ct); return; }
        // A new verified pipe may replace a timed-out sample from this same transition.
        var read = new TransitionRead(message);
        if (sampling.Begin(read, Environment.TickCount64) is { } stage)
        {
            await Wire.WriteAsync(pipe, new TransitionReply("busy_" + stage), ct);
            return;
        }
        string Capture()
        {
            if (UnattendedSupport.LockScreenSession is { } locked &&
                (sessionId != locked || InteractiveProcessLauncher.SessionLocked(locked) != true)) return "blocked_desktop_not_locked";
            // Stay on one desktop-bound thread for this single Windows transition.
            // Each new read still requires the service's next matching request.
            return SignedOutDesktop.Invoke(() =>
            {
                using var pixels = new GdiFrameBuffer();
                using var scaler = new CaptureBuffer(jpegWidth: 1280);
                read.Stage = "permission";
                while (Allowed())
                {
                    read.Stage = "desktop_check";
                    if (!DesktopCapture.OnSignInDesktop) return "desktop_changed";
                    var image = SignedOutDesktop.CaptureLogonUi(sessionId, pixels, scaler, value => read.Stage = value, out bool blank);
                    read.Stage = "lease";
                    if (!Allowed()) return "change_expired";
                    // The JPEG owns its bytes. An idle pipe must not hold up the next capture.
                    if (!sampling.End(read)) return "superseded";
                    // Losing the foreground for a sample must not destroy the bound capture thread.
                    var state = blank ? "blank_surface" : image == null ? "no_sample" : ending ? "ending_live" : "live";
                    Wire.WriteAsync(pipe, new TransitionReply(state, image), ct).GetAwaiter().GetResult();
                    setup.CancelAfter(TimeSpan.FromSeconds(2));
                    var next = Wire.ReadAsync<JsonElement>(pipe, ct).GetAwaiter().GetResult();
                    if (!SameTransition(message, next)) return "change_expired";
                    if (sampling.Begin(read, Environment.TickCount64) is { } busy) return "busy_" + busy;
                    read.Stage = "permission";
                }
                return "change_expired";
            });
        }
        string result;
        try { result = Capture(); }
        catch (Exception ex) when (ex is System.ComponentModel.Win32Exception or InvalidOperationException or
            ArgumentException or InputBlockedException or System.Runtime.InteropServices.ExternalException)
        {
            // Report only the local capture stage and reason, never window titles or exception text.
            string reason = ex switch
            {
                InputBlockedException => "desktop_unavailable",
                System.ComponentModel.Win32Exception win => "win32_" + win.NativeErrorCode,
                _ => "failed"
            };
            result = $"blocked_{read.Stage}_{reason}";
        }
        finally { sampling.End(read); }
        await Wire.WriteAsync(pipe, new TransitionReply(result), ct);
    }

    private static bool FromSignIn(JsonElement message) =>
        message.TryGetProperty("fromSignIn", out var from) && from.ValueKind == JsonValueKind.True;

    internal static bool SameTransition(JsonElement first, JsonElement next) =>
        first.Str("transition") == next.Str("transition") && first.Int("session") == next.Int("session") &&
        first.Long("lost") == next.Long("lost") && FromSignIn(first) == FromSignIn(next);

    private async Task<bool> SendTransitionFrameAsync(Stream network, ConsoleVideo video, DesktopBinding? waiting, CancellationToken ct)
    {
        var timing = video.Transition;
        if (video.LostAt is not { } lost || !WatchingConsoleVideo)
        { timing.State = "inactive"; return false; }
        timing.Begin(lost);
        uint active = InteractiveProcessLauncher.ActiveConsoleSessionId;
        if (active is 0 or uint.MaxValue)
        { timing.State = "console_detached"; return false; }
        bool replacement = active != video.LostSession;
        if (replacement) timing.NewConsole ??= Environment.TickCount64 - lost;
        if (UnattendedSupport.TransitionTransport is not { ServiceOwned: true } pipe ||
            pipe.NetworkProcessId != Environment.ProcessId || pipe.DesktopProcess.UserSid != UnattendedSupport.SystemSid ||
            pipe.DesktopProcess.SessionId != active)
        { timing.State = active != video.LostSession ? "new_console" : serviceDesktop?.State.Mode + "_" + UnattendedSupport.VideoSource; return false; }
        var change = UnattendedSupport.TransitionChange;
        long now = Environment.TickCount64;
        bool ending = !MatchesTransition(change, video.LostSession, video.FromSignIn, lost, now) ||
            !MatchesVideoSource(change, video.LostSession, pipe.DesktopProcess.SessionId,
                waiting?.State.Mode == ReceiverMode.SignedOut && waiting.State.Transport == pipe);
        if (ending && (video.FromSignIn || video.LostSession != pipe.DesktopProcess.SessionId || now - lost >= 12_000))
        { timing.State = "no_matching_change"; return false; }
        if (!ending) timing.Event ??= change!.At - lost;
        TransitionReply? reply = null;
        var stage = "connect";
        string id = ending ? "ending" : change!.Id;
        bool CurrentSource() => serviceDesktop == waiting && serviceDesktop is not { Ready: true, Available: true } &&
            UnattendedSupport.TransitionTransport == pipe && UnattendedSupport.TransitionChange == change &&
            pipe.DesktopProcess.SessionId == InteractiveProcessLauncher.ActiveConsoleSessionId;
        long requestedAt = now;
        try
        {
            var changed = waiting?.CaptureChanged.Token ?? default;
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct, streamSender.Shutdown,
                changed.IsCancellationRequested ? default : changed);
            if (video.Source != pipe || video.SourceChange != id)
            {
                if (timing.Count == 0) timing.State = "initial_pipe";
                video.ReleaseSource();
                timeout.CancelAfter(replacement ? 1500 : 400);
                video.Reader = await OpenDesktopAsync(pipe, timeout.Token);
                video.Source = pipe;
                video.SourceChange = id;
                requestedAt = Environment.TickCount64;
                if (replacement) timing.NewPipe ??= requestedAt - lost;
            }
            if (!CurrentSource()) return false;
            var local = video.Reader!;
            stage = "capture";
            if (timing.Count == 0) timing.State = "initial_capture";
            // One pull in flight. Its lifetime follows the source, independently of image freshness.
            timeout.CancelAfter(TransitionTimeoutMs);
            await Wire.WriteAsync(local, new { transition = id, session = video.LostSession, lost, fromSignIn = video.FromSignIn }, timeout.Token);
            var pull = Wire.ReadAsync<TransitionReply>(local, timeout.Token);
            while (!pull.IsCompleted && await Task.WhenAny(pull, Task.Delay(50, timeout.Token)) != pull)
            {
                if (timeout.IsCancellationRequested || !CurrentSource()) { timeout.Cancel(); break; }
            }
            reply = await pull;
        }
        catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or OperationCanceledException or
            UnauthorizedAccessException or InvalidOperationException or ArgumentException or System.ComponentModel.Win32Exception)
        {
            timing.State = serviceDesktop != waiting || waiting is { Ready: true } ? "source_changed" :
                ex is OperationCanceledException ? stage + "_timeout" : "pipe_closed";
            return false;
        }
        finally { timing.Pulled(now, Environment.TickCount64, reply?.State); }
        timing.State = reply.State;
        bool Allowed() => CurrentSource() && WatchingConsoleVideo && WindowsSharing.Enabled(WindowsSharingScope);
        if (!Allowed()) return false;
        if (reply.Image is not { } jpeg) return reply.State is "no_sample" or "blank_surface";
        if (!FreshSample(requestedAt, Environment.TickCount64)) { timing.State = "late_sample"; return true; }
        // Only a confirmed progress screen on the outgoing console may span a source gap.
        // Never extend a credential screen from a freshly attached replacement console.
#if RD_NATIVE_DESKTOP
        var plan = video.Handoff.BeginPreview(replacement, ending);
        if (plan == NativeVideoHandoff.Preview.Reject) return false;
        string? progress = plan switch
        {
            NativeVideoHandoff.Preview.SigningOut => "signing_out",
            NativeVideoHandoff.Preview.Welcome => "welcome",
            _ => null
        };
        if (plan != NativeVideoHandoff.Preview.Continue)
#else
        string? progress = replacement ? null : ending ? "signing_out" : video.FromSignIn ? "welcome" : null;
        if (video.ShowingTransition && progress != video.Progress) return false;
        if (!video.ShowingTransition)
#endif
        {
            await streamSender.SendStreamControlAsync(network, video.Acks, new { type = "transition_video", geometry = jpeg.Frame.Geometry, windowsProgress = progress }, ct, frameFollows: true);
#if !RD_NATIVE_DESKTOP
            video.Progress = progress;
            video.ShowingTransition = true;
#endif
            if (!Allowed()) return false;
            if (!FreshSample(requestedAt, Environment.TickCount64)) return true;
        }
        await ReceiverWire.WriteStreamPacketAsync(network, new(StreamPacketKind.Jpeg, video.Sequence, jpeg.Frame.CapturedUtc,
            jpeg.Frame.CaptureEncodeMs, jpeg.Bytes), ct);
        await video.Acks.AddAsync(video.Sequence++);
        long presentedAt = Environment.TickCount64;
#if RD_NATIVE_DESKTOP
        video.Handoff.Sent(presentedAt);
#endif
        long offset = presentedAt - lost;
        if (timing.Last is { } last) timing.MaxGap = Math.Max(timing.MaxGap, offset - last);
        timing.Last = offset;
        timing.First ??= timing.Last;
        timing.Count++;
        return true;
    }
}
