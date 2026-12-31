#if RD_NATIVE_DESKTOP
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativePower
{
    private delegate nint Acquire(int update, out int error);
    private delegate void Free(nint lease);
    private delegate Plan Decide(int flags, long remaining, long countdown, int tracked, int changed);
    private static readonly Acquire Hold = NativeFrames.Export<Acquire>("rd_power_hold");
    private static readonly Free Release = NativeFrames.Export<Free>("rd_power_release");
    private static readonly Decide Next = NativeFrames.Export<Decide>("rd_power_plan");
    private delegate int Check(byte[] input, nuint length);
    private static readonly Check Verify = NativeFrames.Export<Check>("rd_restart_authorized");
    private static readonly Check CheckDesktop = NativeFrames.Export<Check>("rd_attended_restart");
    private static readonly Check CheckReturn = NativeFrames.Export<Check>("rd_restart_return");

    internal enum Reply { Deny, Complete, Resume, Pending, Acknowledge }

    internal static Reply Returning(object request)
    {
        var metadata = JsonSerializer.SerializeToUtf8Bytes(request, Json.Options);
        return (Reply)CheckReturn(metadata, (nuint)metadata.Length);
    }

    internal static MainForm.RestartSignInCheck Attended(object observation)
    {
        var metadata = JsonSerializer.SerializeToUtf8Bytes(observation, Json.Options);
        return (MainForm.RestartSignInCheck)CheckDesktop(metadata, (nuint)metadata.Length);
    }

    // Pass only the journal's hashes and identifiers. The broker owns the raw
    // request, including the password used by an optional Windows prompt.
    internal static bool Authorized(string check, RestartAuthorization grant, DateTimeOffset now,
        string? boot = null, string? binary = null, string? operation = null, string? revoked = null)
    {
        var metadata = JsonSerializer.SerializeToUtf8Bytes(new
            { check, grant, remaining = (grant.ExpiresUtc - now).Ticks, binary, boot, operation, revoked }, Json.Options);
        return Verify(metadata, (nuint)metadata.Length) == 1;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct State { internal int Tracked, Unlocked, EarlySession, Claimed; }
    private enum Event { Begin = 1, Remember, Claim, Returned, Cleanup, Sample, Change }
    [Flags] private enum Effect { Probe = 1, Clear = 2, Save = 4, Current = 8, Early = 16 }
    private delegate Effect Advance(ref State state, Event action, int session, int observation, long remaining);
    private static readonly Advance Step = NativeFrames.Export<Advance>("rd_restart_step");

    // A single instance lives under the broker's existing journal lock. Keep
    // the immutable grant in the host, with its one-shot binding owned by Rust.
    internal sealed class Handoff
    {
        private State state;
        private RestartAuthorization? early;
        internal int Tracked => state.Tracked;
        internal bool Unlocked => state.Unlocked == 1;

        private void Observe(Effect effect, int session, string? sid)
        {
            if (effect.HasFlag(Effect.Clear)) early = null;
            if (effect.HasFlag(Effect.Probe) && sid != null)
                Step(ref state, Event.Sample, session, InteractiveProcessLauncher.IsConsoleUnlocked(session, sid) ? 1 : 0, 0);
        }

        internal void Begin(int session, bool eligible) =>
            Observe(Step(ref state, Event.Begin, session, eligible ? 1 : 0, 0), session, null);

        internal void Countdown(string sid)
        {
            if (state.Tracked > 0) Observe(Effect.Probe, state.Tracked, sid);
        }

        internal void Changed(SupportSessionChange change, PowerJournal? journal, bool tracking) =>
            Observe(Step(ref state, Event.Change, change.SessionId, (int)change.Reason, tracking ? 1 : 0), change.SessionId, journal?.UserSid);

        internal void Remember(int session, Func<RestartAuthorization?> current)
        {
            if (state.Claimed != 0 || current() is not { } grant) return;
            if (Step(ref state, Event.Remember, session, 1, 0).HasFlag(Effect.Save)) early = grant;
        }

        internal RestartAuthorization? Claim(int session, Func<RestartAuthorization?> current)
        {
            if (state.Claimed != 0 || session <= 0) return null;
            var live = current();
            var saved = early;
            var effect = Step(ref state, Event.Claim, session, live != null ? 1 : 0,
                saved == null ? 0 : (saved.ExpiresUtc - DateTimeOffset.UtcNow).Ticks);
            if (effect.HasFlag(Effect.Clear)) early = null;
            return effect.HasFlag(Effect.Current) ? live : effect.HasFlag(Effect.Early) ? saved : null;
        }

        internal void Returned(int session, bool registered) =>
            Observe(Step(ref state, Event.Returned, session, registered ? 1 : 0, 0), session, null);
        internal void Cleanup() => Step(ref state, Event.Cleanup, 0, 0, 0);
    }

    internal abstract class Lease : SafeHandle
    {
        protected Lease(bool update) : base(0, true)
        {
            SetHandle(Hold(update ? 1 : 0, out int error));
            if (IsInvalid) throw new Win32Exception(error, update
                ? "Windows could not hold system sleep during update."
                : "Windows could not keep this session awake.");
        }
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { Release(handle); return true; }
    }

    [Flags]
    internal enum Plan { Pending = 1, Preserve = 2, RememberUnlocked = 4, Track = 8, Cleanup = 16, Abandon = 32 }

    internal static Plan Evaluate(PowerJournal journal, DateTimeOffset now, int tracked = 0, int changed = 0,
        bool windowsShutdown = false, bool unlocked = false, bool returned = false) =>
        Next((journal.Issued ? 1 : 0) | (journal.Action == "restart" ? 2 : 0) |
            (journal.Restart != null ? 4 : 0) | (journal.OneTimeLogin ? 8 : 0) |
            (windowsShutdown ? 16 : 0) | (unlocked ? 32 : 0) | (returned ? 64 : 0),
            (journal.ExpiresUtc - now).Ticks, (journal.CountdownEndUtc - now).Ticks, tracked, changed);
}
#endif
