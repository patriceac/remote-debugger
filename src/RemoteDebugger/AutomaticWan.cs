using System.Net;
using System.Net.NetworkInformation;
using System.Net.Sockets;
#if RD_NATIVE_DESKTOP
using TcpListener = RemoteDebugger.NativeTcpListener;
#endif

namespace RemoteDebugger;

internal sealed record PortLease(IPAddress ExternalAddress, int ExternalPort, int LifetimeSeconds,
    Func<CancellationToken, Task<PortLease?>> RenewAsync, Func<CancellationToken, Task> DeleteAsync);

// One mapping per support grant. Its owner is the host, never an individual RPC socket.
internal sealed class AutomaticWan(bool phoneCallback = false)
{
    private const int LeaseSeconds = 120;
    // Re-adding a live UPnP rule resets existing TCP flows on some Liveboxes.
    // Keep an active mapping longer, but remove an unverified one within a minute.
    private const int UpnpLeaseSeconds = 1800;
    internal static int RenewalSeconds(int granted) =>
#if RD_NATIVE_DESKTOP
        NativeNetwork.RenewalSeconds(granted);
#else
        Math.Clamp(granted / 2, 1, UpnpLeaseSeconds / 2);
#endif
    internal static int RetrySeconds(int failures) =>
#if RD_NATIVE_DESKTOP
        NativeNetwork.RetrySeconds(failures);
#else
        failures switch { 1 => 2, 2 => 5, 3 => 15, 4 => 30, _ => 60 };
#endif
    private readonly object sync = new();
    private CancellationTokenSource? lifetime;
    private volatile Task worker = Task.CompletedTask;
    private TaskCompletionSource? ready;
    private volatile DirectEndpoint? endpoint;
    internal TcpListener? CallbackListener { get; private set; }
    private IPAddress? controller;
    private volatile bool directVerified;
    private int failures;
    private CancellationToken currentGrant;
    private long retryAt;

    private static string DisabledMarker(string root) => Path.Combine(root, "automatic-wan.disabled");
    internal static bool Enabled(string root) => !File.Exists(DisabledMarker(root));
    internal static void SetEnabled(string root, bool enabled)
    {
        Directory.CreateDirectory(root);
        if (enabled) File.Delete(DisabledMarker(root));
        else File.WriteAllText(DisabledMarker(root), "");
    }

    internal static bool IsPrivate(IPAddress address) =>
#if RD_NATIVE_DESKTOP
        NativeNetwork.IsPrivate(address);
#else
        address.GetAddressBytes() is
        [10, _, _, _] or [172, >= 16 and <= 31, _, _] or [192, 168, _, _];
#endif

    internal static bool IsPublic(IPAddress address) =>
#if RD_NATIVE_DESKTOP
        NativeNetwork.IsPublic(address);
#else
        !IsPrivate(address) &&
        address.GetAddressBytes() is [> 0 and < 224 and not 127, _, _, _] and not
            ([100, >= 64 and <= 127, _, _] or [169, 254, _, _] or [192, 0, 0 or 2, _] or
             [198, 18 or 19, _, _] or [198, 51, 100, _] or [203, 0, 113, _]);
#endif

    internal async Task<DirectEndpoint?> RequestAsync(string source, string publicIp, CancellationToken grant, CancellationToken stop)
    {
        if (!IPAddress.TryParse(source, out var remote) || !IsPublic(remote) || remote.ToString() == publicIp ||
            grant.IsCancellationRequested || stop.IsCancellationRequested) return null;
        Task signal;
        lock (sync)
        {
            if (!worker.IsCompleted && !remote.Equals(controller)) lifetime!.Cancel();
            if (worker.IsCompleted)
            {
                if (!remote.Equals(controller) || grant != currentGrant) failures = 0;
                else if (Environment.TickCount64 < retryAt) return null;
                currentGrant = grant;
                lifetime?.Dispose();
                lifetime = CancellationTokenSource.CreateLinkedTokenSource(grant, stop);
                controller = remote;
                directVerified = false;
                ready = new(TaskCreationOptions.RunContinuationsAsynchronously);
                worker = Task.Run(() => RunAsync(remote, publicIp, lifetime.Token));
            }
            if (lifetime!.IsCancellationRequested) return null;
            signal = ready!.Task;
        }
        try { await signal.WaitAsync(TimeSpan.FromSeconds(6), stop).ConfigureAwait(false); }
        catch (TimeoutException) { return null; }
        lock (sync) return signal == ready?.Task && !lifetime!.IsCancellationRequested ? endpoint : null;
    }

    internal Task Stop()
    {
        lock (sync)
        {
            lifetime?.Cancel();
            return worker;
        }
    }

    internal bool Active => !worker.IsCompleted;

    internal void ObserveDirect(IPAddress source)
    {
        if (endpoint != null && source.Equals(controller)) directVerified = true;
    }

    private async Task RunAsync(IPAddress remote, string publicIp, CancellationToken ct)
    {
        PortLease? lease = null;
        void NetworkChanged(object? sender, EventArgs args) => _ = Stop();
        try
        {
            NetworkChange.NetworkAddressChanged += NetworkChanged;
#if RD_NATIVE_DESKTOP
            var selected = await NativeUdp.RouteAsync(remote, ct).ConfigureAwait(false);
            if (selected == null) return;
            var (local, gateway) = selected.Value;
#else
            // UDP connect selects the OS route without sending anything to the controller.
            using var route = new Socket(AddressFamily.InterNetwork, SocketType.Dgram, ProtocolType.Udp);
            route.Connect(remote, 443);
            var local = ((IPEndPoint)route.LocalEndPoint!).Address;
            if (!IsPrivate(local)) return;
            var adapter = NetworkInterface.GetAllNetworkInterfaces().Where(n => n.OperationalStatus == OperationalStatus.Up)
                .Select(n => n.GetIPProperties()).FirstOrDefault(n => n.UnicastAddresses.Any(a => a.Address.Equals(local)));
            var gateway = adapter?.GatewayAddresses.Select(g => g.Address).FirstOrDefault(IsPrivate);
            if (gateway == null) return;
#endif

            using var start = CancellationTokenSource.CreateLinkedTokenSource(ct);
            start.CancelAfter(TimeSpan.FromSeconds(9));
            // The broker checks the Private profile before we contact the router.
            using var firewall = await WanFirewall.OpenAsync(local, remote, phoneCallback, start.Token).ConfigureAwait(false);
            var closed = firewall.ReadAsync(new byte[1], ct).AsTask();
            int port = phoneCallback ? WanFirewall.CallbackPort : WanFirewall.ReceiverPort;
            using var listener = phoneCallback ? new TcpListener(local, port) { ExclusiveAddressUse = true } : null;
            listener?.Start(8);
            using var stopListener = listener == null ? default : ct.Register(listener.Dispose);
            CallbackListener = listener;
            // A responsive IGD can grant the lease before two silent UDP protocols time out.
            lease = await UpnpPortMapper.TryMapAsync(local, gateway, port, UpnpLeaseSeconds, start.Token).ConfigureAwait(false)
                ?? await UdpPortMapper.TryMapAsync(local, gateway, port, LeaseSeconds, start.Token).ConfigureAwait(false);
            // Give a transient discovery failure one more chance inside the original request.
            if (lease == null && failures == 0 && !closed.IsCompleted)
                lease = await UpnpPortMapper.TryMapAsync(local, gateway, port, UpnpLeaseSeconds, start.Token).ConfigureAwait(false);
            while (lease != null && !ct.IsCancellationRequested && !closed.IsCompleted)
            {
                IPAddress.TryParse(publicIp, out var observed);
#if RD_NATIVE_DESKTOP
                if (!NativeNetwork.WanMatch(lease.ExternalAddress, remote, observed)) break;
#else
                if (!IsPublic(lease.ExternalAddress) || lease.ExternalAddress.Equals(remote) ||
                    observed != null && IsPublic(observed) && !observed.Equals(lease.ExternalAddress)) break;
#endif
                endpoint = new(lease.ExternalAddress.ToString(), lease.ExternalPort);
                ready!.TrySetResult();
                var refresh = Task.Delay(TimeSpan.FromSeconds(RenewalSeconds(lease.LifetimeSeconds)), ct);
                // A router's successful reply does not prove that the controller can reach us.
                if (!directVerified)
                    await Task.WhenAny(refresh, closed, Task.Delay(TimeSpan.FromSeconds(60), ct)).ConfigureAwait(false);
                if (!directVerified) break;
                if (await Task.WhenAny(refresh, closed).ConfigureAwait(false) == closed) break;
                ct.ThrowIfCancellationRequested();
                using var renewal = CancellationTokenSource.CreateLinkedTokenSource(ct);
                renewal.CancelAfter(TimeSpan.FromSeconds(5));
                var renewed = await lease.RenewAsync(renewal.Token).ConfigureAwait(false);
                if (renewed == null) break;
                lease = renewed;
            }
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Automatic WAN unavailable: " + ex.Message); }
        finally
        {
            NetworkChange.NetworkAddressChanged -= NetworkChanged;
            CallbackListener = null;
            endpoint = null;
            ready!.TrySetResult();
            if (directVerified || ct.IsCancellationRequested) failures = 0;
            retryAt = ct.IsCancellationRequested ? 0 : Environment.TickCount64 + RetrySeconds(++failures) * 1000;
            if (lease != null)
            {
                using var cleanup = new CancellationTokenSource(TimeSpan.FromSeconds(2));
                try { await lease.DeleteAsync(cleanup.Token).ConfigureAwait(false); }
                catch (Exception) { /* A router that went offline will expire its finite lease. */ }
            }
        }
    }
}
