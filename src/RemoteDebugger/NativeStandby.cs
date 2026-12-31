using System.Buffers.Binary;
using System.Diagnostics;
using System.IO.Pipes;
using System.Net.Sockets;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Opt in at build time. A local experimental controller must never distribute
// itself, even via direct sync or a command-line client.
internal static class NativeStandby
{
    internal const string ServiceName = "RemoteDebuggerStandby";
    internal static string ServicePath => Path.Combine(SupportPlatformPaths.InstallDirectory, "RemoteDebugger.Standby.exe");
    internal static string TrayPath => Path.Combine(SupportPlatformPaths.ProductDirectory, "RemoteDebugger.Tray.exe");
    private const string TrayEvent = @"Local\RemoteDebugger.NativeTray.Quit";
    internal static bool LocalRequest => Installed && Environment.GetCommandLineArgs().Contains("--local-request");
#if RD_NATIVE_STANDBY
    internal static bool Trial => true;
#else
    internal static bool Trial => false;
#endif
    // Future signed app updates retain the installed receiver and its ports.
    // Only the private test build is forbidden from distributing itself.
    internal static bool Installed { get; } =
        (string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase) ||
         string.Equals(Environment.ProcessPath, SupportPlatformPaths.ServiceExecutable, StringComparison.OrdinalIgnoreCase)) &&
        (Trial || SupportServiceRegistration.HasStandby);

    internal static void RequireDistributableBuild()
    {
        if (Trial) throw new InvalidOperationException("This local trial cannot update other PCs. Both PCs need the same published version.");
    }

    internal static void QuitTray()
    {
        if (!Installed) return;
        try
        {
            if (EventWaitHandle.TryOpenExisting(TrayEvent, out var quit))
                using (quit) quit.Set();
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { Trace.WriteLine(ex.GetType().Name); }
    }

#if !RD_NATIVE_DESKTOP
    internal static bool StartTray()
    {
        if (!Installed || !File.Exists(TrayPath)) return false;
        try
        {
            if (EventWaitHandle.TryOpenExisting(TrayEvent, out var existing)) { existing.Dispose(); return true; }
            using var tray = Process.Start(new ProcessStartInfo(TrayPath, "--startup") { UseShellExecute = false });
            return tray != null;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or System.ComponentModel.Win32Exception)
        { return false; }
    }

    // The local API still talks to the real, same-user, verified desktop.
    // A cold status request can wake it only while our tray is running.
    internal static bool WakeForLocalStatus()
    {
        if (!Installed || !Environment.UserInteractive || Native.IsElevated() ||
            !EventWaitHandle.TryOpenExisting(TrayEvent, out var tray)) return false;
        using (tray)
        using (var desktop = Process.Start(new ProcessStartInfo(SupportPlatformPaths.ApplicationExecutable,
            "--machine-startup --local-request") { UseShellExecute = false })) return desktop != null;
    }

#endif

    internal static bool Busy
    {
        get
        {
            if (!Trial && !Installed) return false;
            try
            {
                if (EventWaitHandle.TryOpenExisting(WindowsFeed.SessionEvent, out var active))
                    using (active) return active.WaitOne(0);
                return false;
            }
            catch (Exception ex) when (ex is UnauthorizedAccessException or IOException) { return true; }
        }
    }

#if !RD_NATIVE_DESKTOP
    // The Rust service owns idle discovery and the one outbound registration.
    // The existing broker accepts events only from the actual SCM process. Its
    // attested network worker receives socket handles via WSADuplicateSocket.
    internal static async Task ListenAsync(UnattendedSupportHost host, CancellationToken ct)
    {
        var security = SupportPipeSecurity.Create(UnattendedSupport.SystemSid);
        while (!ct.IsCancellationRequested)
        {
            try
            {
                await using var pipe = NamedPipeServerStreamAcl.Create("RemoteDebugger.Standby.v1", PipeDirection.InOut,
                    1, PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.FirstPipeInstance, 0, 0, security);
                await pipe.WaitForConnectionAsync(ct);
                using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
                timeout.CancelAfter(TimeSpan.FromSeconds(3));
                var token = timeout.Token;
                if (!SupportPipeIdentity.GetNamedPipeClientProcessId(pipe.SafePipeHandle, out uint pid)) continue;
                ServiceProcessIdentity.VerifyStandby(checked((int)pid));
                int target = host.NativeTarget;
                var hello = new byte[4];
                BinaryPrimitives.WriteInt32LittleEndian(hello, target);
                await pipe.WriteAsync(hello, token);
                if (target == 0) continue;
                var delivery = await Wire.ReadAsync<NativeDelivery>(pipe, token);
                bool accepted = target == delivery.Worker && host.Enqueue(delivery);
                await pipe.WriteAsync(new byte[] { accepted ? (byte)1 : (byte)0 }, token);
            }
            catch (Exception ex) when (!ct.IsCancellationRequested)
            {
                Trace.WriteLine("Standby handoff deferred: " + ex.GetType().Name);
                await Task.Delay(100, ct);
            }
        }
    }
#endif
}

internal sealed record NativeDelivery(int Worker, string Fingerprint, string SupportId, bool Connected,
    string PublicIp, byte[]? Socket = null, string? Channel = null, string? ControllerIp = null)
{
    internal bool IsRequest => Socket != null || Channel != null;
}

internal sealed partial class UnattendedSupportHost
{
#if RD_NATIVE_DESKTOP
    private static int PendingDeliveries => NativeSupportBroker.Pending;
    private static void ResetDeliveries() => NativeSupportBroker.Reset();
    private NativeSupervisor.Standby standbyState = new();
#else
    private readonly Queue<NativeDelivery> nativeQueue = new();
    private NativeDelivery? nativeStatus;
    private int PendingDeliveries => nativeStatus == null ? -1 : nativeQueue.Count;
    private void ResetDeliveries() { nativeQueue.Clear(); nativeStatus = null; }
    private long lastNativeUpdate;
    private long activeUntil = Environment.TickCount64 + 10_000;
    private bool parking;
#endif
    private VerifiedProcessIdentity? workspace;
    internal void NoteWorkspace(VerifiedProcessIdentity caller) => Volatile.Write(ref workspace, caller);

    internal bool TryPark()
    {
        var current = Volatile.Read(ref workspace);
        if (DesktopIsAlive(current)) return false;
        lock (sync)
        {
            int pending = PendingDeliveries;
#if RD_NATIVE_DESKTOP
            return Volatile.Read(ref workspace) == current && standbyState.TryPark(pending, Enabled);
#else
            if (Volatile.Read(ref workspace) != current || Environment.TickCount64 < Volatile.Read(ref activeUntil) || pending is > 0 or < -1 ||
                Enabled && (pending < 0 || Environment.TickCount64 - lastNativeUpdate >= 5_000)) return false;
            // Atomically stop accepting handoffs before SCM begins the shutdown.
            // A simultaneous connection stays queued in Rust for the next worker.
            parking = true;
            return true;
#endif
        }
    }
#if RD_NATIVE_DESKTOP
    internal void KeepActive() { lock (sync) standbyState.KeepActive(); }
#else
    internal void KeepActive() => Volatile.Write(ref activeUntil, Environment.TickCount64 + 30_000);
#endif
    internal int NativeTarget
    {
        get
        {
            // The one-time boot handoff has a dedicated signed-out worker.
            // It is still the broker's exact SYSTEM child, never a desktop client.
            lock (sync) return workerIdentity is { UserSid: UnattendedSupport.SystemSid } owner && worker is { HasExited: false } &&
#if RD_NATIVE_DESKTOP
                standbyState.Accepting(PendingDeliveries, Enabled) && stopping == 0 && disposed == 0 && !shuttingDown ? owner.ProcessId : 0;
#else
                !parking && PendingDeliveries is >= -1 and < 12 && Enabled && stopping == 0 && disposed == 0 && !shuttingDown ? owner.ProcessId : 0;
#endif
        }
    }

#if RD_NATIVE_DESKTOP
    internal int AcceptStandby(int workerId, nint body, int size)
    {
        lock (sync)
        {
            // A worker can retire between the pipe greeting and the final byte.
            if (workerId <= 0 || NativeTarget != workerId) return 0;
            int result = NativeSupportBroker.Push(workerId, body, size);
            if (result <= 0) return 0;
            standbyState.Delivered();
            if (result == 2) { KeepActive(); NotifyDesktopChange(); }
            return 1;
        }
    }

    private static NativeDelivery[]? DrainStandby() => NativeSupportBroker.Drain();
#else
    internal bool Enqueue(NativeDelivery delivery)
    {
        lock (sync)
        {
            if (delivery.Worker <= 0 || NativeTarget != delivery.Worker || nativeQueue.Count >= 12) return false;
            lastNativeUpdate = Environment.TickCount64;
            nativeStatus = delivery with { Channel = null, Socket = null, ControllerIp = null };
            if (delivery.IsRequest)
            {
                nativeQueue.Enqueue(delivery);
                KeepActive();
                NotifyDesktopChange();
            }
            return true;
        }
    }

    private NativeDelivery[]? DrainStandby()
    {
        if (!NativeStandby.Installed || nativeStatus == null) return null;
        if (nativeQueue.Count == 0) return [nativeStatus];
        var batch = nativeQueue.ToArray();
        nativeQueue.Clear();
        return batch;
    }
#endif
}

public sealed partial class AgentServer
{
    private readonly bool nativeReceiver = NativeStandby.Installed && UnattendedSupport.IsWorker && !UnattendedSupport.ServiceDesktopWorker;

    internal void ReceiveFromStandby(JsonElement deliveries)
    {
        if (!nativeReceiver || Internet == null) throw new UnauthorizedAccessException();
        foreach (var delivery in deliveries.Deserialize<NativeDelivery[]>(Json.Options) ?? throw new InvalidDataException())
        {
            if (delivery.Worker != Environment.ProcessId || delivery.Fingerprint != Fingerprint ||
                delivery.SupportId != Internet.SupportId) throw new InvalidDataException("Stale machine receiver.");
            Internet.ReceiveFromStandby(delivery);
            if (delivery.Socket == null) continue;
#if RD_NATIVE_DESKTOP
            var socket = NativeTcp.Import(delivery.Socket);
#else
            var socket = new Socket(new SocketInformation
            {
                Options = SocketInformationOptions.Connected, ProtocolInformation = delivery.Socket
            });
#endif
            if (stop.IsCancellationRequested || !SupportEnabled || !slots.Wait(0)) { socket.Dispose(); continue; }
            _ = ServeAcceptedAsync(socket);
        }
    }

#if RD_NATIVE_DESKTOP
    private async Task ServeAcceptedAsync(NativeTcp socket)
    {
        using (socket) await ServeAsync(socket, directSource: socket.RemoteEndPoint.Address).ConfigureAwait(false);
    }
#else
    private async Task ServeAcceptedAsync(Socket socket)
    {
        using (socket)
        {
            NetworkStream stream;
            System.Net.IPAddress? address;
            try
            {
                address = (socket.RemoteEndPoint as System.Net.IPEndPoint)?.Address;
                stream = new NetworkStream(socket);
            }
            catch (Exception ex) when (ex is IOException or SocketException or ArgumentException)
            { slots.Release(); return; }
            using (stream) await ServeAsync(stream, directSource: address);
        }
    }
#endif
}
