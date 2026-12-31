using System.ComponentModel;
using System.Runtime.InteropServices;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using ClipboardWindow = RemoteDebugger.NativeClipboard.Window;
#else
using Forms = System.Windows.Forms;
#endif

namespace RemoteDebugger;

/// <summary>Event-driven STA clipboard access; no startup reads, history or persisted payloads.</summary>
internal sealed class DesktopClipboard(Func<bool> authorized) : IDisposable
{
    private readonly object gate = new();
#if RD_NATIVE_DESKTOP
    private readonly NativeClipboard state = new();
#else
    private readonly SessionClipboard state = new();
    private long appliedVersion;
    private string session = "";
#endif
    private Task<ClipboardWindow>? window;
    private TaskCompletionSource pulse = NewPulse();
    private bool disposed, applying;
    private static TaskCompletionSource NewPulse() => new(TaskCreationOptions.RunContinuationsAsynchronously);

    public async Task<string> BeginAsync(CancellationToken ct)
    {
        return await InvokeAsync(_ =>
        {
            lock (gate)
            {
                if (!authorized()) throw new InvalidOperationException("Clipboard sharing requires a connected support session.");
                ObjectDisposedException.ThrowIf(disposed, this);
#if RD_NATIVE_DESKTOP
                var session = state.Begin();
#else
                state.Begin(GetClipboardSequenceNumber()); appliedVersion = 0;
                session = Guid.NewGuid().ToString("N");
#endif
                Signal(); return session;
            }
        }, ct);
    }

    public void Pause()
    {
        lock (gate)
        {
            state.Pause();
#if !RD_NATIVE_DESKTOP
            session = "";
#endif
            Signal();
        }
    }

    public async Task<ClipboardChange?> ReadAsync(string id, long after, CancellationToken ct)
    {
        Task changed;
        lock (gate)
        {
            RequireSession(id);
            if (LatestAfter(after) is { } latest) return latest;
            changed = pulse.Task;
        }
        try { await changed.WaitAsync(TimeSpan.FromSeconds(20), ct); }
        catch (TimeoutException) { }
        lock (gate)
        {
            RequireSession(id);
            return LatestAfter(after);
        }
    }

    private ClipboardChange? LatestAfter(long after) =>
#if RD_NATIVE_DESKTOP
        state.LatestAfter(after);
#else
        state.Latest is { } latest && latest.Version > after ? latest : null;
#endif

    public async Task ApplyAsync(string id, ClipboardChange change, CancellationToken ct)
    {
        if (change.Text.Length > SessionClipboard.MaximumTextLength) throw new ArgumentException("Clipboard text exceeds 1 MiB.");
#if RD_NATIVE_DESKTOP
        // Match the Windows clipboard's busy retries, rechecking the grant
        // before each attempt and never sleeping under the session lock.
        for (int attempt = 0; ; attempt++)
        {
            int delay = await InvokeAsync(control =>
            {
                lock (gate)
                {
                    RequireSession(id);
                    applying = true;
                    try { return state.Apply(control.Handle, change, attempt); }
                    finally { applying = false; }
                }
            }, ct);
            if (delay == 0) return;
            await Task.Delay(delay, ct);
        }
#else
        await InvokeAsync(_ =>
        {
            lock (gate)
            {
                RequireSession(id);
                if (change.Version <= appliedVersion) return false;
                applying = true;
                try
                {
                    if (change.Text.Length == 0) Forms.Clipboard.Clear();
                    else Forms.Clipboard.SetText(change.Text, Forms.TextDataFormat.UnicodeText);
                    state.Suppress(GetClipboardSequenceNumber());
                    appliedVersion = change.Version;
                }
                finally { applying = false; }
                return true;
            }
        }, ct);
#endif
    }

    private void Changed(nint hwnd)
    {
        lock (gate)
        {
            if (disposed || applying || !state.Connected) return;
            if (!authorized()) { Pause(); return; }
#if RD_NATIVE_DESKTOP
            if (state.Changed(hwnd)) Signal();
#else
            uint sequence = GetClipboardSequenceNumber();
            if (!state.HasNewSequence(sequence)) return;
            try
            {
                // File drag/drop is independent of text clipboard synchronization.
                if (!Forms.Clipboard.ContainsText(Forms.TextDataFormat.UnicodeText)) { state.Suppress(sequence); return; }
                string text = Forms.Clipboard.GetText(Forms.TextDataFormat.UnicodeText);
                uint readSequence = GetClipboardSequenceNumber();
                if (readSequence != sequence) return;
                if (state.Capture(sequence, text) != null) Signal();
            }
            catch (ExternalException) { /* Busy clipboard: a later change is still independently eligible. */ }
#endif
        }
    }

    private void RequireSession(string id)
    {
        if (!authorized()) Pause();
#if RD_NATIVE_DESKTOP
        if (disposed || !state.Active(id))
#else
        if (disposed || session.Length == 0 || id != session || !state.Connected)
#endif
            throw new InvalidOperationException("Clipboard connection ended; establish a fresh baseline.");
    }
    private void Signal() { var previous = pulse; pulse = NewPulse(); previous.TrySetResult(); }

    private async Task<T> InvokeAsync<T>(Func<ClipboardWindow, T> action, CancellationToken ct)
    {
        Task<ClipboardWindow> ready;
        lock (gate)
        {
            ObjectDisposedException.ThrowIf(disposed, this);
            ready = window ??= StartWindow();
        }
        var control = await ready.WaitAsync(ct);
        var result = new TaskCompletionSource<T>(TaskCreationOptions.RunContinuationsAsynchronously);
        control.BeginInvoke(() =>
        {
            try { ct.ThrowIfCancellationRequested(); result.TrySetResult(action(control)); }
            catch (Exception ex) { result.TrySetException(ex); }
        });
        return await result.Task.WaitAsync(ct);
    }

    private Task<ClipboardWindow> StartWindow()
    {
        var ready = new TaskCompletionSource<ClipboardWindow>(TaskCreationOptions.RunContinuationsAsynchronously);
        var thread = new Thread(() =>
        {
            try
            {
                using var control = new ClipboardWindow(Changed);
                if (control.Handle == 0) throw new InvalidOperationException("Clipboard listener unavailable.");
                ready.TrySetResult(control);
#if RD_NATIVE_DESKTOP
                control.Run();
#else
                Forms.Application.Run();
#endif
            }
            catch (Exception ex) { ready.TrySetException(ex); }
        }) { IsBackground = true, Name = "Session clipboard" };
        thread.SetApartmentState(ApartmentState.STA); thread.Start();
        return ready.Task;
    }

    public void Dispose()
    {
        Task<ClipboardWindow>? ready;
        lock (gate) { if (disposed) return; disposed = true; Pause(); ready = window; }
        if (ready != null) _ = CloseAsync(ready);
    }
    private static async Task CloseAsync(Task<ClipboardWindow> ready)
    {
        try
        {
            var control = await ready;
#if RD_NATIVE_DESKTOP
            control.Close();
#else
            control.BeginInvoke(Forms.Application.ExitThread);
#endif
        }
        catch (Exception ex) when (ex is InvalidOperationException or Win32Exception) { }
    }

#if !RD_NATIVE_DESKTOP
    private sealed class ClipboardWindow(Action<nint> changed) : Forms.Control
    {
        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            if (!AddClipboardFormatListener(Handle)) throw new Win32Exception(Marshal.GetLastWin32Error());
        }
        protected override void OnHandleDestroyed(EventArgs e) { RemoveClipboardFormatListener(Handle); base.OnHandleDestroyed(e); }
        protected override void WndProc(ref Forms.Message m)
        {
            if (m.Msg == 0x031D) { changed(Handle); return; }
            base.WndProc(ref m);
        }
    }
    [DllImport("user32.dll", SetLastError = true)] private static extern bool AddClipboardFormatListener(IntPtr hwnd);
    [DllImport("user32.dll")] private static extern bool RemoveClipboardFormatListener(IntPtr hwnd);
    [DllImport("user32.dll")] private static extern uint GetClipboardSequenceNumber();
#endif
}
