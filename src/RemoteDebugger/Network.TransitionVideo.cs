using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private int consoleVideos;
    internal bool WatchingConsoleVideo => Volatile.Read(ref consoleVideos) > 0 && UnattendedSupport.IsPresence &&
        privateProfile != null && Volatile.Read(ref privateRemoved) == 0 && SupportEnabled && !updateOnly &&
        Session is { Connected: true, Ready: true } && AccessCurrent(false);

    private sealed class TransitionTiming
    {
        internal string? State;
        internal long? Event, First, Last;
        internal int Count;
        internal long MaxGap;
        internal TransitionVideoTiming? Snapshot() => State == null ? null : new(State, Event, First, Last, Count, MaxGap);
        internal void Reset() { State = null; Event = First = Last = null; Count = 0; MaxGap = 0; }
    }

    internal static bool MatchesTransition(WindowsConsoleChange? change, int session, bool fromSignIn, long lostAt, long now) =>
        change != null && change.SessionId == session && change.IsFresh(now) && change.SignedOut != fromSignIn &&
        lostAt > 0 && now >= lostAt && now - lostAt < 12_000 && change.At >= lostAt - 1500;

    private sealed record TransitionReply(string State, EncodedJpeg? Image = null);

    // This request exists only on the attested local pipe. It has no controller
    // command, monitor selector, desktop grant, stored image, or input path.
    private async Task ReplyWithTransitionFrameAsync(Stream pipe, DesktopTransport transport, JsonElement message, CancellationToken ct)
    {
        if (!UnattendedSupport.IsWorker || UnattendedSupport.IsPresence || !transport.ServiceOwned ||
            transport.DesktopProcess.UserSid != UnattendedSupport.SystemSid || !SupportEnabled || privateProfile == null ||
            PrivateAccess.IsRemoved(securityRoot, privateProfile) || !WindowsSharing.Enabled(WindowsSharingScope)) return;
        var id = message.Str("transition");
        int sessionId = transport.DesktopProcess.SessionId;
        if (UnattendedSupport.TransitionChange?.Id != id && !await UnattendedSupport.PublishHandoffAsync(this, ct)) return;
        if (UnattendedSupport.TransitionChange is not { } change || change.Id != id || change.SessionId != sessionId ||
            Environment.TickCount64 - change.At > 13500 || sessionId != InteractiveProcessLauncher.ActiveConsoleSessionId) return;
        var result = new TransitionReply("no_confirmed_logon_ui");
        try
        {
            if (!DesktopCapture.SignInDesktopIsActive) result = new("desktop_changed");
            else if (SignedOutDesktop.CaptureLogonUi(sessionId) is { } image &&
                UnattendedSupport.TransitionChange == change && WindowsSharing.Enabled(WindowsSharingScope))
                result = new("live", image);
        }
        catch (Exception ex) when (ex is System.ComponentModel.Win32Exception or InvalidOperationException or
            ArgumentException or InputBlockedException or System.Runtime.InteropServices.ExternalException) { }
        await Wire.WriteAsync(pipe, result, ct);
    }

    private async Task<bool> SendTransitionFrameAsync(Stream network, ConsoleVideo video, CancellationToken ct)
    {
        var timing = video.Transition;
        if (video.LostAt is not { } lost || !WatchingConsoleVideo ||
            UnattendedSupport.TransitionTransport is not { ServiceOwned: true } pipe ||
            pipe.NetworkProcessId != Environment.ProcessId || pipe.DesktopProcess.UserSid != UnattendedSupport.SystemSid ||
            pipe.DesktopProcess.SessionId != InteractiveProcessLauncher.ActiveConsoleSessionId)
        { timing.State ??= "no_source"; return false; }
        var change = UnattendedSupport.TransitionChange;
        if (!MatchesTransition(change, pipe.DesktopProcess.SessionId, video.FromSignIn, lost, Environment.TickCount64))
        { if (timing.Event == null) timing.State = "no_matching_change"; return false; }
        timing.Event ??= change!.At - lost;
        TransitionReply reply;
        try
        {
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
            timeout.CancelAfter(400);
            await using var local = await OpenDesktopAsync(pipe, timeout.Token);
            await Wire.WriteAsync(local, new { transition = change!.Id }, timeout.Token);
            reply = await Wire.ReadAsync<TransitionReply>(local, timeout.Token);
        }
        catch (Exception ex) when (!ct.IsCancellationRequested && ex is IOException or OperationCanceledException or
            UnauthorizedAccessException or InvalidOperationException or ArgumentException or System.ComponentModel.Win32Exception)
        { timing.State = "pipe_closed"; return false; }
        timing.State = reply.State;
        if (reply.Image is not { } jpeg || !WatchingConsoleVideo || serviceDesktop is { Ready: true, Available: true } ||
            UnattendedSupport.TransitionTransport != pipe || UnattendedSupport.TransitionChange != change ||
            !WindowsSharing.Enabled(WindowsSharingScope) || pipe.DesktopProcess.SessionId != InteractiveProcessLauncher.ActiveConsoleSessionId)
            return false;
        if (!video.ShowingTransition)
        {
            await streamSender.SendStreamControlAsync(network, video.Acks, new { type = "transition_video", geometry = jpeg.Frame.Geometry }, ct);
            video.ShowingTransition = true;
        }
        await Wire.WriteStreamPacketAsync(network, new(StreamPacketKind.Jpeg, video.Sequence, jpeg.Frame.CapturedUtc,
            jpeg.Frame.CaptureEncodeMs, jpeg.Bytes), ct);
        await video.Acks.AddAsync(video.Sequence++);
        long offset = Environment.TickCount64 - lost;
        if (timing.Last is { } last) timing.MaxGap = Math.Max(timing.MaxGap, offset - last);
        timing.Last = offset;
        timing.First ??= timing.Last;
        timing.Count++;
        return true;
    }
}
