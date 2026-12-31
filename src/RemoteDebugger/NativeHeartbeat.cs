#if RD_NATIVE_DESKTOP
using System.Net.Sockets;
using System.Runtime.ExceptionServices;
using System.Runtime.InteropServices;
using System.Security.Authentication;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
using static RemoteDebugger.NativeHeartbeat;

namespace RemoteDebugger;

internal static class NativeHeartbeat
{
    [Flags] internal enum Report { Windows = 1, Android = 2, Upgrade = 4, Shutdown = 8, Persistent = 16 }
    [Flags] internal enum Facts : uint
    {
        Legacy = 1, Discover = 2, Channel = 4, Changed = 8, Phone = 16, Persistent = 32,
        Ending = 64, Failed = 128, Transient = 256
    }
    internal enum Step
    {
        Start, Restore, Refresh, Drop, Open, Reuse, Legacy, Downgrade, Stop, CloseHeartbeat,
        CloseInput, CloseUpdate, End, Disconnect, Delay, ClosePhone, Done
    }
    [StructLayout(LayoutKind.Sequential)]
    internal struct Plan { internal Step Action; internal int DeadlineMs, Seconds; }
    private delegate int Read(byte[] input, nuint length);
    private delegate void Advance(Step previous, Facts facts, out Plan result);
    private static readonly Read Decode = NativeFrames.Export<Read>("rd_heartbeat_reply");
    private static readonly Advance Move = NativeFrames.Export<Advance>("rd_heartbeat_step");

    internal static Plan Next(Step previous, Facts facts = 0)
    {
        Move(previous, facts, out var result);
        if ((uint)result.Action > (uint)Step.Done) throw new InvalidDataException("Invalid session transition.");
        return result;
    }

    internal static Report Inspect(JsonElement data)
    {
        var input = Encoding.UTF8.GetBytes(data.GetRawText());
        int flags = Decode(input, (nuint)input.Length);
        return flags < 0 ? throw new InvalidDataException("Invalid heartbeat reply.") : (Report)flags;
    }
}

public sealed partial class RemoteClient
{
    internal static bool WindowsSessionReady(JsonElement heartbeat) => Inspect(heartbeat).HasFlag(Report.Windows);
    internal static bool RequiresLegacyUpdate(JsonElement heartbeat) => Inspect(heartbeat).HasFlag(Report.Upgrade);
    internal static bool CompatibleTarget(Connection target, JsonElement heartbeat) =>
        Inspect(heartbeat).HasFlag(target.IsAndroid ? Report.Android : Report.Windows);

    private static Report CheckShutdown(JsonElement data)
    {
        var report = Inspect(data);
        if (report.HasFlag(Report.Shutdown))
            throw new RemoteOperationException("device_shutting_down", "The remote device is shutting down.");
        return report;
    }

    public async Task<JsonElement> HeartbeatAsync(CancellationToken ct = default)
    {
        if (discoverRoutes) await access.RequireAsync(AdminRoot, Connection.Fingerprint, ct).ConfigureAwait(false);
        RequireController();
        var plan = Next(Step.Start);
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(plan.DeadlineMs);
        await heartbeatGate.WaitAsync(timeout.Token).ConfigureAwait(false);
        try
        {
            JsonElement data = default;
            while (plan.Action != Step.Done)
            {
                Facts facts = 0;
                switch (plan.Action)
                {
                    case Step.Restore:
                        await RestoreLanAfterUpdateAsync(timeout.Token).ConfigureAwait(false);
                        break;
                    case Step.Refresh:
                        await RefreshRoutesIfNeededAsync(timeout.Token).ConfigureAwait(false);
                        break;
                    case Step.Legacy:
                        data = Require(await CallAsync("session.heartbeat", ct: timeout.Token, seconds: plan.Seconds).ConfigureAwait(false));
                        HeartbeatRouteName = ActiveRoute;
                        CheckShutdown(data);
                        break;
                    case Step.Drop:
                    case Step.Downgrade:
                        await heartbeatChannel!.DisposeAsync().ConfigureAwait(false);
                        heartbeatChannel = null;
                        legacyHeartbeats = plan.Action == Step.Downgrade;
                        break;
                    case Step.Reuse:
                        if (plan.DeadlineMs > 0) timeout.CancelAfter(plan.DeadlineMs);
                        data = Require(await heartbeatChannel!.CallAsync("session.heartbeat", null, timeout.Token, plan.Seconds).ConfigureAwait(false));
                        CheckShutdown(data);
                        break;
                    case Step.Open:
                        string openingRoute = "";
                        heartbeatChannel = new PersistentChannel(await OpenTransportAsync(timeout.Token, route => openingRoute = route).ConfigureAwait(false),
                            Connection.Token, controllerBinarySha256, "session.heartbeat");
                        heartbeatRoute = Connection;
                        data = await heartbeatChannel.OpenAsync(timeout.Token, plan.Seconds).ConfigureAwait(false);
                        if (CheckShutdown(data).HasFlag(Report.Persistent)) facts |= Facts.Persistent;
                        HeartbeatRouteName = openingRoute;
                        break;
                    default: throw new InvalidDataException("Invalid heartbeat transition.");
                }
                if (plan.Action is Step.Restore or Step.Refresh)
                {
                    facts = (legacyHeartbeats ? Facts.Legacy : 0) | (discoverRoutes ? Facts.Discover : 0) |
                        (heartbeatChannel != null ? Facts.Channel : 0) | (heartbeatRoute != Connection ? Facts.Changed : 0) |
                        (heartbeatRoute?.PhoneWan != null ? Facts.Phone : 0);
                }
                plan = Next(plan.Action, facts);
            }
            return data;
        }
        catch
        {
            var failed = heartbeatChannel;
            heartbeatChannel = null;
            if (failed != null) { try { await failed.DisposeAsync().ConfigureAwait(false); } catch { } }
            throw;
        }
        finally { heartbeatGate.Release(); }
    }

    public Task EndSessionAsync(CancellationToken ct = default) => FinishSessionAsync(Facts.Ending, ct);
    public Task DisconnectAsync(CancellationToken ct = default) => FinishSessionAsync(0, ct);

    private async Task FinishSessionAsync(Facts mode, CancellationToken ct)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(ct);
        ExceptionDispatchInfo? failure = null;
        var plan = Next(Step.Stop, mode);
        while (plan.Action != Step.Done)
        {
            var facts = mode;
            try
            {
                switch (plan.Action)
                {
                    case Step.CloseHeartbeat: await CloseHeartbeatChannelAsync().ConfigureAwait(false); break;
                    case Step.ClosePhone: ClosePhoneWan(); break;
                    case Step.CloseInput: await CloseInputChannelAsync().ConfigureAwait(false); break;
                    case Step.CloseUpdate: await CloseUpdateChannelAsync().ConfigureAwait(false); break;
                    case Step.Disconnect:
                        Require(await CallAsync("session.disconnect", ct: ct, seconds: plan.Seconds).ConfigureAwait(false));
                        break;
                    case Step.End:
                        if (plan.DeadlineMs > 0) deadline.CancelAfter(plan.DeadlineMs);
                        Require(await CallAsync("session.end", ct: deadline.Token, seconds: plan.Seconds).ConfigureAwait(false));
                        break;
                    case Step.Delay: await Task.Delay(plan.DeadlineMs, deadline.Token).ConfigureAwait(false); break;
                    default: throw new InvalidDataException("Invalid session transition.");
                }
            }
            catch (Exception ex)
            {
                facts |= Facts.Failed;
                if (ex is SocketException or IOException or AuthenticationException) facts |= Facts.Transient;
                failure = ExceptionDispatchInfo.Capture(ex);
            }
            plan = Next(plan.Action, facts);
            if (plan.Action == Step.Delay) failure = null;
        }
        failure?.Throw();
    }
}
#endif
