using System.Text.Json;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

public sealed partial class MainForm
{
    private readonly Forms.Timer directUpdateTimer = new();
    private readonly DirectUpdateSchedule directUpdateSchedule = new(DateTimeOffset.UtcNow);
    private CancellationTokenSource? directUpdateLifetime;

    private FleetDevice[] PendingDirectUpdates() => fleet.Values.Where(device => device.CanUseDirectUpdates &&
        (device.KnownDirectAddress ?? DeviceWanAddress.Load(root, device.Peer.Fingerprint)) is { } route &&
        device.NeedsDirectUpdate(ExecutableIdentity.Sha256, route)).ToArray();

    private void ScheduleDirectUpdates()
    {
        if (IsDisposed) return;
        directUpdateTimer.Stop();
        if (NativeStandby.Trial || UpdateTrial.IsPending || AttendedRestartTarget != null || !shown || !PrivateInternet || !isUpdateAdmin || quitting || terminating || directUpdateLifetime != null ||
            RosterBusy || fleetRefreshing || FleetBusy) return;
        var pending = PendingDirectUpdates();
        string Key(FleetDevice device) => DeviceKey(device.Peer) + ":" + ExecutableIdentity.Sha256;
        directUpdateSchedule.Refresh(pending.Select(Key), DateTimeOffset.UtcNow, pending.Where(device => device.Online).Select(Key));
        if (directUpdateSchedule.DueUtc is not { } due) return;
        directUpdateTimer.Interval = (int)Math.Clamp((due - DateTimeOffset.UtcNow).TotalMilliseconds, 1, int.MaxValue);
        directUpdateTimer.Start();
    }

    internal static async Task<(FleetDevice Device, JsonElement Inspection)> InspectDirectUpdateAsync(
        FleetDevice device, Func<Peer, Task<JsonElement>> inspect, Lazy<Task<List<Peer>>> nearby, CancellationToken ct)
    {
        var saved = device.DirectPeer;
        try { return (device, await inspect(saved)); }
        catch (IOException) when (!ct.IsCancellationRequested && device.KnownDirectAddress != null)
        {
            var peer = PeerDiscovery.Rebind(saved, await nearby.Value);
            if (peer == null || (peer.Host == saved.Host && peer.Port == saved.Port)) throw;
            var inspection = await inspect(peer);
            return (device.Observe(peer with { Name = device.Peer.Name, Platform = device.Peer.Platform }), inspection);
        }
    }

    private async Task RunDirectUpdatesAsync()
    {
        directUpdateTimer.Stop();
        if (directUpdateLifetime != null || RosterBusy || fleetRefreshing || FleetBusy) return;
        using var lifetime = new CancellationTokenSource();
        directUpdateLifetime = lifetime;
        try
        {
            if (!PrivateInternet || !new UpdateAdminStore(root).CanControl || quitting || terminating ||
                FleetBusy || fleetRefreshing || RosterBusy || pairingBusy || clientUpdateBusy || action != null) return;
            var pending = PendingDirectUpdates();
            if (pending.Length == 0) return;
            await RefreshFleetVersionsAsync(lifetime.Token, pending);
            lifetime.Token.ThrowIfCancellationRequested();
            await (fleetUpdateTask = UpdateAllDevicesAsync(pending.Select(device => fleet[DeviceKey(device.Peer)]).ToArray()));
        }
        catch (OperationCanceledException) when (lifetime.IsCancellationRequested) { }
        catch (Exception ex)
        {
            diagnostics.Record("direct_auto_update_failed", DiagnosticContext(), (ex as RemoteOperationException)?.Code, ex, incident: true);
        }
        finally
        {
            directUpdateLifetime = null;
            directUpdateSchedule.Defer(DateTimeOffset.UtcNow);
            ScheduleDirectUpdates();
        }
    }
}
