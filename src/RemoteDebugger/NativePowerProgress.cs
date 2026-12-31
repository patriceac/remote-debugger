#if RD_NATIVE_DESKTOP
using System.Globalization;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// The modeless window can outlive the async operation. Rust owns the HWND,
// timer and controls. The UI thread routes notifications until WM_NCDESTROY.
internal sealed class NativePowerProgress : IDisposable
{
    private enum Event { Countdown = 1, Reconnect, Finish, Stage, Show, Hide, Close }
    private delegate void Notify(nint window, int cancel);
    private delegate nint Create(nint owner, byte[] input, nuint length, Notify notify);
    private delegate int Update(nint window, Event action, long value, byte[] message, nuint length);
    private static readonly Create Open = NativeFrames.Export<Create>("rd_power_progress_open");
    private static readonly Update Send = NativeFrames.Export<Update>("rd_power_progress_update");
    private static readonly Notify OnEvent = Receive;
    [ThreadStatic] private static Dictionary<nint, NativePowerProgress>? windows;

    private readonly byte[] options;
    private Action? cancel;
    private nint window;
    internal bool Finished { get; private set; }

    internal NativePowerProgress(bool restart, string expectation, Action cancelOperation)
    {
        cancel = cancelOperation;
        string language = UiCulture.Resolve(UiCulture.ApplicationLanguage ?? CultureInfo.CurrentUICulture).TwoLetterISOLanguageName;
        options = JsonSerializer.SerializeToUtf8Bytes(new { restart, expectation, language, dark = AppTheme.Dark });
    }

    private static void Receive(nint hwnd, int request)
    {
        if (windows == null || !windows.TryGetValue(hwnd, out var panel)) return;
        if (request == 0)
        {
            windows.Remove(hwnd);
            panel.window = 0;
            panel.cancel = null;
            return;
        }
        try { panel.cancel?.Invoke(); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine("Power cancellation failed: " + ex.GetType().Name); }
    }

    internal void Show(Forms.IWin32Window owner)
    {
        if (window != 0) throw new InvalidOperationException();
        window = Open(owner.Handle, options, (nuint)options.Length, OnEvent);
        if (window == 0) throw new InvalidOperationException("Unable to create the power progress window.");
        (windows ??= []).Add(window, this);
        try { Dispatch(Event.Show); }
        catch { CloseAfterOperation(); throw; }
    }

    private void Dispatch(Event action, long value = 0, string? text = null)
    {
        if (window == 0) return;
        byte[] bytes = text == null ? [] : Encoding.UTF8.GetBytes(text);
        if (Send(window, action, value, bytes, (nuint)bytes.Length) != 1)
            throw new InvalidOperationException("Unable to update the power progress window.");
    }

    internal void SetDeadline(DateTimeOffset value, bool countdown) =>
        Dispatch(countdown ? Event.Countdown : Event.Reconnect, value.ToUnixTimeMilliseconds());
    internal void SetStage(int stage, string message) => Dispatch(Event.Stage, stage, message);
    internal void Hide() => Dispatch(Event.Hide);
    internal void Complete(string message)
    {
        Dispatch(Event.Finish, text: message);
        Finished = true;
        cancel = null;
    }
    internal void CloseAfterOperation() => Dispatch(Event.Close);
    public void Dispose() => CloseAfterOperation();
}
#endif
