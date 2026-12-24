using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class RemoteClient
{
    internal bool DesktopReady { get; private set; } = true;

    internal async Task ClearDesktopChannelsAsync()
    {
        try { await Task.WhenAll(commands.ClearAsync(), CloseInputChannelAsync()).ConfigureAwait(false); }
        catch (Exception ex) when (ex is IOException or OperationCanceledException or ObjectDisposedException)
        { /* Closing an already disconnected desktop must not interrupt the heartbeat. */ }
    }

    internal (bool Changed, bool Resume) ObserveDesktopHeartbeat(JsonElement heartbeat)
    {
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
        SignInDesktopInput = heartbeat.TryGetProperty("signedOut", out var signedOut) && signedOut.ValueKind == JsonValueKind.True;
        return (changed, resume);
    }
}
