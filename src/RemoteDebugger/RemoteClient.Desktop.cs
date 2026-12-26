using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class RemoteClient
{
    internal bool DesktopReady { get; private set; } = true;
    internal bool FollowsDesktop { get; private set; }
    internal bool ClipboardAvailable { get; private set; } = true;
    // A control message can retire a decoder before its replacement paints. The window
    // belongs to this single service stream handoff, never to the next user desktop.
    internal volatile object? TransitionWindow;
    internal volatile WindowsPreview? TransitionSource;
    internal sealed class WindowsPreview(object window, string progress)
    {
        internal bool CanHold { get; } = progress is "welcome" or "signing_out";
        internal bool Visible(object? currentWindow, bool currentSource, long ageMs) =>
            window == currentWindow && ageMs >= 0 && (CanHold ? ageMs < 6000 : currentSource && ageMs < 500);
    }
    private long desktopObservations;
    private readonly object desktopGate = new();
    private TaskCompletionSource? desktopObserved;
    internal readonly SemaphoreSlim DesktopChanged = new(0, 1);
    internal void SignalDesktopChange()
    {
        ScreenSwitchingDesktop = true;
        try { DesktopChanged.Release(); }
        catch (SemaphoreFullException) { } // A heartbeat is already pending.
    }

    private async Task WaitForDesktopAsync(long previous, CancellationToken ct)
    {
        // A pipe can close before the broker reports logoff. Wait for a ready
        // heartbeat, including when Windows replaces a helper on the same desktop.
        long observed = Volatile.Read(ref desktopObservations);
        while (!DesktopReady || DesktopGeneration == previous && Volatile.Read(ref desktopObservations) == observed)
            await Task.Delay(50, ct).ConfigureAwait(false);
    }

    internal async Task ClearDesktopChannelsAsync()
    {
        try { await Task.WhenAll(commands.ClearAsync(), CloseInputChannelAsync()).ConfigureAwait(false); }
        catch (Exception ex) when (ex is IOException or OperationCanceledException or ObjectDisposedException)
        { /* Closing an already disconnected desktop must not interrupt the heartbeat. */ }
    }

    internal (bool Changed, bool Resume) ObserveDesktopHeartbeat(JsonElement heartbeat)
    {
        lock (desktopGate)
        {
            var result = ApplyDesktopHeartbeat(heartbeat);
            desktopObserved?.TrySetResult();
            desktopObserved = null;
            return result;
        }
    }

    private (bool Changed, bool Resume) ApplyDesktopHeartbeat(JsonElement heartbeat)
    {
        ClipboardAvailable = !heartbeat.TryGetProperty("clipboardAvailable", out var clipboard) || clipboard.ValueKind == JsonValueKind.True;
        if (heartbeat.TryGetProperty("screenShareOnly", out var sharing))
            ScreenShareOnly = sharing.ValueKind == JsonValueKind.True;
        long next = heartbeat.Long("desktopGeneration");
        if (Connection.IsAndroid || next <= 0) return default;

        bool ready = heartbeat.TryGetProperty("desktopReady", out var state) && state.ValueKind == JsonValueKind.True;
        // The helper may exit before Windows reports a change of console.
        bool changed = DesktopGeneration > 0 && (DesktopGeneration != next || DesktopReady && !ready);
        bool resume = ready && (changed || !DesktopReady);
        DesktopGeneration = next;
        DesktopReady = ready;
        FollowsDesktop = heartbeat.TryGetProperty("followDesktop", out var follow) && follow.ValueKind == JsonValueKind.True;
        SignInDesktopInput = heartbeat.TryGetProperty("signedOut", out var signedOut) && signedOut.ValueKind == JsonValueKind.True;
        Interlocked.Increment(ref desktopObservations);
        return (changed, resume);
    }
}
