using RemoteDebugger.Core;
using System.Text.Json;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private enum Route { Deny, Shutdown, UpdateOnly, Release, Resume, SignIn, Switching, UserTools, ScreenOnly, Follow, Desktop, Local }
    private enum Admission { Accept, Changed, Disabled, Limited, Phone }

#if RD_NATIVE_DESKTOP
    private static class ReceiverApi
    {
        internal delegate Admission Gate(int facts, long requested, long attached);
        internal unsafe delegate Route Select(char* op, int length, int facts, long requested, long current, long initial);
        internal delegate int Continue(int facts);
        internal delegate int Register(ref int roles, ChannelRole role, int open);
        internal delegate int Duration(int requested, int worker, int live);
        internal static readonly Gate Admit = NativeFrames.Export<Gate>("rd_receiver_admit");
        internal static readonly Select Dispatch = NativeFrames.Export<Select>("rd_receiver_route");
        internal static readonly Continue Next = NativeFrames.Export<Continue>("rd_receiver_next");
        internal static readonly Register Bind = NativeFrames.Export<Register>("rd_receiver_bind");
        internal static readonly Duration Seconds = NativeFrames.Export<Duration>("rd_receiver_stream_seconds");
    }
#endif

    // Only the transport and verified desktop can supply these facts. Never
    // derive a capability from a requested operation or a prior RPC on the socket.
    private Reply? RejectRequest(Request r, DesktopBinding? binding, bool local, bool enabled, bool mobile)
    {
        bool service = IsServiceDesktop;
        bool worker = UnattendedSupport.IsWorker;
        bool desktop = service && DesktopRequestAllowed(worker ? ReceiverMode.SignedOut : ReceiverMode.Registered, r.Operation);
        bool limited = UnattendedSupport.ScreenOnly && (binding == null || UpdateAdminProof.IsAdminRequest(r.Operation));
        long attached = Volatile.Read(ref attachedGeneration);
#if RD_NATIVE_DESKTOP
        var check = ReceiverApi.Admit((service ? 1 : 0) | (local ? 2 : 0) | (desktop ? 4 : 0) | (enabled ? 8 : 0) |
            (limited ? 16 : 0) | (limited && AllowsPresenceRequest(r.Operation) ? 32 : 0) | (mobile ? 64 : 0) |
            (privateProfile != null ? 128 : 0) | (mobile && MobileController.Allows(r.Operation) ? 256 : 0) |
            (worker ? 512 : 0) | (UnattendedSupport.IsPresence ? 1024 : 0) | (binding?.SignIn == true ? 2048 : 0),
            r.DesktopGeneration, attached);
#else
        var check = service && (!local || !desktop || attached <= 0 || r.DesktopGeneration != 0 && r.DesktopGeneration != attached)
            ? Admission.Changed : !enabled ? Admission.Disabled :
            limited && !AllowsPresenceRequest(r.Operation) ? Admission.Limited :
            mobile && (privateProfile == null || !MobileController.Allows(r.Operation) ||
                worker && (!UnattendedSupport.IsPresence || binding?.SignIn == true)) ? Admission.Phone : Admission.Accept;
#endif
        return check switch
        {
            Admission.Accept => null,
            Admission.Disabled => Reply.Failure(r.Id, "support_disabled", "Receiving support is disabled on this device."),
            Admission.Limited => Reply.Failure(r.Id, "screen_share_only", "Only screen sharing is available with this Windows user."),
            Admission.Phone => Reply.Failure(r.Id, "mobile_unavailable", worker
                ? "Phone support requires a signed-in Windows desktop." : "This operation requires a Windows controller."),
            _ => Reply.Failure(r.Id, "session_changed", "Windows changed desktops.")
        };
    }

    private unsafe Route SelectRoute(Request r, DesktopBinding? binding, bool mobile, bool authorized, bool resuming, bool tools)
    {
        if (!authorized || session.ShouldExit) return Route.Deny;
        bool signIn = UnattendedSupport.IsWorker && !UnattendedSupport.IsPresence;
        bool follow = binding != null && !mobile && r.Operation == "screen.stream" && r.DesktopGeneration > 0 &&
            r.Args.Str("codec") == "auto" && r.Args.TryGetProperty("followDesktop", out var value) && value.ValueKind == JsonValueKind.True;
#if RD_NATIVE_DESKTOP
        int facts = 1 | (streamSender.Shutdown.IsCancellationRequested ? 2 : 0) | (updateOnly ? 4 : 0) |
            (IsUpdateSessionOperation(r.Operation) ? 8 : 0) | (resuming ? 16 : 0) | (signIn ? 32 : 0) |
            (signIn && IsSignInOperation(r.Operation, restartAuthorization != null) ? 64 : 0) |
            (binding != null ? 128 : 0) | (binding is { Ready: true, Available: true } ? 256 : 0) |
            (follow && CanRetryDesktopStart(r) ? 512 : 0) | (tools && ConsoleShare.IsUserOperation(r.Operation) ? 1024 : 0) |
            (binding != null && DesktopRequestAllowed(binding.State.Mode, r.Operation) ? 2048 : 0) |
            (follow ? 4096 : 0) | (binding?.State.Mode == ReceiverMode.Presence ? 8192 : 0) | (mobile ? 16384 : 0);
        fixed (char* name = r.Operation)
            return ReceiverApi.Dispatch(name, r.Operation.Length, facts, r.DesktopGeneration, binding?.State.Generation ?? 0, initialDesktop);
#else
        if (streamSender.Shutdown.IsCancellationRequested && r.Operation is "session.heartbeat" or "screen.stream") return Route.Shutdown;
        if (updateOnly && !IsUpdateSessionOperation(r.Operation)) return Route.UpdateOnly;
        if (r.Operation == "update.release") return Route.Release;
        if (resuming && r.Operation is not ("update.open" or "update.resume" or "update.cancel" or "update.status" or
            "power.resume" or "power.cancelWait" or "session.end" or "revoke")) return Route.Resume;
        if (signIn && !IsSignInOperation(r.Operation, restartAuthorization != null)) return Route.SignIn;
        if (binding == null || OwnerOperation(r.Operation)) return Route.Local;
        if ((!binding.Ready || !binding.Available || !MatchesDesktop(r.DesktopGeneration, binding.State.Generation, initialDesktop)) &&
            !(!mobile && CanRetryDesktopStart(r) && DesktopRequestAllowed(binding.State.Mode, r.Operation))) return Route.Switching;
        if (tools && ConsoleShare.IsUserOperation(r.Operation)) return Route.UserTools;
        if (!DesktopRequestAllowed(binding.State.Mode, r.Operation)) return Route.ScreenOnly;
        if (follow) return Route.Follow;
        return binding.State.Mode != ReceiverMode.Presence ? Route.Desktop : Route.Local;
#endif
    }

    private enum ChannelRole { Input = 1, Update = 2, Heartbeat = 4, Command = 8 }
    private struct ReceiverConnection
    {
        private int roles;
        internal readonly bool Heartbeat => (roles & (int)ChannelRole.Heartbeat) != 0;
        internal bool Bind(ChannelRole role, bool requested, CancellationTokenSource timeout)
        {
#if RD_NATIVE_DESKTOP
            int plan = ReceiverApi.Bind(ref roles, role, requested ? 1 : 0);
            if (plan < 0) throw new InvalidDataException("Unknown receiver channel.");
            if (plan != 0) timeout.CancelAfter(TimeSpan.FromSeconds(plan & 0xffff));
            return (plan & 0x10000) != 0;
#else
            bool active = (roles & (int)role) != 0;
            if (!requested && !active) return false;
            roles |= (int)role;
            timeout.CancelAfter(role switch
            {
                ChannelRole.Heartbeat => SupportSession.HeartbeatTimeout,
                ChannelRole.Command => TimeSpan.FromMinutes(6),
                _ => TimeSpan.FromHours(12)
            });
            return !active;
#endif
        }

        internal static TimeSpan StreamDuration(int requested, bool live) =>
#if RD_NATIVE_DESKTOP
            TimeSpan.FromSeconds(ReceiverApi.Seconds(requested, UnattendedSupport.IsWorker ? 1 : 0, live ? 1 : 0));
#else
            UnattendedSupport.IsWorker ? TimeSpan.FromHours(1) : TimeSpan.FromSeconds(StreamPolicy.StreamSeconds(requested, live));
#endif

        internal readonly (bool Read, bool Keep) Next(bool ok, bool disconnect, bool updateReply = false)
        {
#if RD_NATIVE_DESKTOP
            int result = ReceiverApi.Next(roles | (ok ? 16 : 0) | (disconnect ? 32 : 0) | (updateReply ? 64 : 0));
            return ((result & 1) != 0, (result & 2) != 0);
#else
            bool command = (roles & (int)ChannelRole.Command) != 0;
            bool keep = command && ok && !disconnect;
            return (!disconnect && (updateReply ? (roles & (int)ChannelRole.Update) != 0 || keep :
                roles != 0 && (ok || !(Heartbeat || command))), keep);
#endif
        }
    }
}
