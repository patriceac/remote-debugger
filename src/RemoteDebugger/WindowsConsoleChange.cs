using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record WindowsConsolePosition(int SessionId, long Tick, long BootMs, bool SignedOut)
{
    internal static WindowsConsolePosition? Read(JsonElement data) =>
        data.TryGetProperty("console", out var item) && item.ValueKind == JsonValueKind.Object
            ? item.Deserialize<WindowsConsolePosition>(Json.Options) : null;

    // The old listener can close several seconds before WTS reports logoff.
    // Only poll authenticated status. Pairing is attempted once, after a match.
    internal async Task<string?> WaitForChangeAsync(string fingerprint,
        Func<CancellationToken, Task<JsonElement>> inspect, CancellationToken ct)
    {
        using var window = CancellationTokenSource.CreateLinkedTokenSource(ct);
        window.CancelAfter(TimeSpan.FromSeconds(18));
        while (!window.IsCancellationRequested)
        {
            using var attempt = CancellationTokenSource.CreateLinkedTokenSource(window.Token);
            attempt.CancelAfter(TimeSpan.FromSeconds(5));
            try
            {
                var state = await inspect(attempt.Token);
                if (state.Str("fingerprint") != fingerprint || state.GetProperty("busy").GetBoolean() ||
                    state.GetProperty("updating").GetBoolean()) return null;
                if (NextChange(fingerprint, state) is { } id) return id;
            }
            catch (Exception ex) when (ex is IOException or System.Net.Sockets.SocketException or OperationCanceledException) { }
            await Task.Delay(750, window.Token);
        }
        return null;
    }

    internal string? NextChange(string fingerprint, JsonElement inspection)
    {
        if (!AgentServer.ValidPrivateIdentity(fingerprint) || inspection.Str("fingerprint") != fingerprint ||
            !inspection.TryGetProperty("busy", out var busy) || busy.ValueKind != JsonValueKind.False ||
            !inspection.TryGetProperty("updating", out var updating) || updating.ValueKind != JsonValueKind.False ||
            Read(inspection) is not { } next || next.SessionId <= 0 || BootMs <= 0 || next.BootMs <= 0 || Math.Abs(next.BootMs - BootMs) > 2000 ||
            !inspection.TryGetProperty("consoleChange", out var item) || item.ValueKind != JsonValueKind.Object ||
            item.Deserialize<WindowsConsoleChange>(Json.Options) is not { } change ||
            !change.Matches(SessionId, Tick, SignedOut, next.Tick) || next.SignedOut != change.SignedOut ||
            inspection.Str("receiverMode") != (change.SignedOut ? "signedOut" : "presence")) return null;
        return change.Id;
    }
}

// A short-lived observation from Windows, never an authorization to share a desktop.
internal sealed record WindowsConsoleChange(int SessionId, long At, bool SignedOut, string Id)
{
    private const int LifetimeMs = 35_000;

    internal bool IsFresh(long now) => SessionId > 0 && At > 0 && now >= At && now - At <= LifetimeMs &&
        Id is { Length: 32 } && Guid.TryParseExact(Id, "N", out var id) && id != Guid.Empty;

    // Windows may allocate a new console session for the sign-in screen after logoff.
    internal bool AppliesTo(ReceiverMode mode, int consoleId, long now) => IsFresh(now) && consoleId > 0 &&
        (SignedOut ? mode == ReceiverMode.SignedOut : mode == ReceiverMode.Presence && SessionId == consoleId);

    internal bool Matches(int previousSessionId, long previousTick, bool wasSignedOut, long now) =>
        IsFresh(now) && SessionId == previousSessionId && SignedOut != wasSignedOut &&
        previousTick > 0 && previousTick < At && now - previousTick <= LifetimeMs;
}
