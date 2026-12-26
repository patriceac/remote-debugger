using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// One observation authorizes one action. No image or keystrokes are retained here.
internal sealed record ViewerFrame(string Id, string Session, long Generation, bool SignedOut,
    DesktopGeometry Geometry, int Width, int Height, long Taken)
{
    internal static int VirtualKey(string key) => key switch
    {
        "enter" => 13, "escape" => 27, "tab" => 9, "space" => 32, "backspace" => 8,
        "left" => 37, "up" => 38, "right" => 39, "down" => 40,
        { Length: 1 } when char.IsAsciiDigit(key[0]) => key[0], _ => 0
    };

    internal static object Consume(ref ViewerFrame? last, LocalCommand command, long generation, bool signedOut,
        DesktopGeometry geometry, long now)
    {
        var seen = Interlocked.Exchange(ref last, null);
        if (seen == null || seen.Id != command.FrameId || seen.Session != command.SessionId ||
            seen.Generation != generation || seen.SignedOut != signedOut || seen.Geometry != geometry ||
            now - seen.Taken is < 0 or > 20000)
            throw new RemoteOperationException("stale_frame", "Inspect the current Windows viewer again.");
        if (command.Operation == "local.viewer_key" && VirtualKey(command.Key) is > 0 and var key)
        {
            // The unshifted number row produces punctuation on layouts such as French AZERTY.
            if (key is >= '0' and <= '9') return new { kind = "text", text = command.Key, viewerLogon = signedOut };
            object Key(string kind) => new { kind, virtualKey = key, viewerLogon = signedOut };
            return new { kind = "batch", events = new[] { Key("keyDown"), Key("keyUp") } };
        }
        if (command.Operation != "local.viewer_click" || command.X < 0 || command.Y < 0 ||
            command.X >= seen.Width || command.Y >= seen.Height)
            throw new ArgumentException("Point outside the observed frame.");
        int x = geometry.X + (int)((long)command.X * geometry.Width / seen.Width);
        int y = geometry.Y + (int)((long)command.Y * geometry.Height / seen.Height);
        object Mouse(string kind) => new { kind, x, y, geometry.LayoutId, button = "left",
            sharedPointer = true, pointerName = CursorUserName.Current, viewerLogon = signedOut };
        return new { kind = "batch", events = new[] { Mouse("down"), Mouse("up") } };
    }
}

public sealed partial class MainForm
{
    private ViewerFrame? viewerFrame;

    private async Task<object> ViewerCommandAsync(LocalCommand request, CancellationToken ct)
    {
        var target = client;
        var stream = liveStream;
        long generation = target?.DesktopGeneration ?? 0;
        bool signedOut = chatSignedOutFrame;
        bool Current() => target != null && isUpdateAdmin && PrivateInternet && clientUpToDate && !target.Connection.IsAndroid &&
            request.SessionId == ControllerId() && ReferenceEquals(client, target) && generation > 0 &&
            generation == target.DesktopGeneration && signedOut == target.SignInDesktopInput && signedOut == chatSignedOutFrame &&
            CanSendFocusedInput() && !powerBusy && !controlling && !TransitionVisible && controllerPages.SelectedIndex == 1 &&
            ReferenceEquals(liveStream, stream) && stream is { IsCancellationRequested: false } &&
            WindowState != System.Windows.Forms.FormWindowState.Minimized && screen.Image != null && geometry != null;
        bool Enabled() => inputState.Enabled && !inputState.Suspended;
        if (target == null || !Current())
            throw new RemoteOperationException("session_changed", "Check the active Windows viewer and session.");
        if (request.Operation == "local.viewer_frame")
        {
            viewerFrame = null;
            long taken = Environment.TickCount64;
            var data = RemoteClient.Require(await target.CallAsync("screenshot", new { monitor = MonitorValue(), maxWidth = 1120, quality = 80 }, ct, seconds: 5));
            var frame = data.Deserialize<ScreenFrame>(Json.Options)!;
            if (!Current() || frame.Geometry != geometry || frame.EncodedWidth <= 0 || frame.EncodedHeight <= 0)
                throw new RemoteOperationException("session_changed", "Wait for the current desktop to appear.");
            var id = Guid.NewGuid().ToString("N");
            if (Enabled()) viewerFrame = new(id, request.SessionId, generation, signedOut, frame.Geometry, frame.EncodedWidth, frame.EncodedHeight, taken);
            return new { request.SessionId, frameId = id, signedOut, inputAllowed = Enabled(),
                frame.EncodedWidth, frame.EncodedHeight, frame.CapturedUtc, frame.Data };
        }
        if (!Enabled()) throw new RemoteOperationException("input_disabled", "The viewer is in view-only mode.");
        var input = ViewerFrame.Consume(ref viewerFrame, request, generation, signedOut, geometry!, Environment.TickCount64);
        var result = RemoteClient.Require(await target.SendInputAsync(input, ct, seconds: 5, fromSignInDesktop: signedOut));
        return new { request.SessionId, request.FrameId, applied = result.TryGetProperty("applied", out var flag) && flag.ValueKind == JsonValueKind.True };
    }
}
