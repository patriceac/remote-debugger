#if RD_NATIVE_DESKTOP
global using SessionNotice = RemoteDebugger.NativeSessionNotice;
using System.Globalization;
using System.Runtime.InteropServices;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The policy, session lifetime and approval dialog remain with the broker.
// The Rust window only reports local presentation events on its owning UI thread.
internal sealed class NativeSessionNotice(bool stayOpen = false) : IDisposable
{
    private delegate ulong ShowWindow(uint language, uint dark, uint details);
    private delegate int CheckInvitation();
    private delegate uint ShowPrompt(uint language, uint dark, CheckInvitation current);
    private delegate int Question([MarshalAs(UnmanagedType.LPWStr)] string message, [MarshalAs(UnmanagedType.LPWStr)] string title);
    private delegate uint WindowAction(ulong token);
    private delegate void Notify(ulong token, uint tray, uint result);
    private delegate int Watch(ulong token, uint tray, Notify report);
    private delegate ulong ShareStart();
    private delegate void ShareClose(ulong token);
    private static class Window
    {
        private static readonly nint Module = SupportInstaller.UpdateGuard.LoadNotice();
        private static T Export<T>(string name) where T : Delegate =>
            Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(Module, name));
        internal static readonly ShowWindow Open = Export<ShowWindow>("rd_notice_show");
        internal static readonly WindowAction Read = Export<WindowAction>("rd_notice_poll");
        internal static readonly WindowAction Activate = Export<WindowAction>("rd_notice_activate");
        internal static readonly WindowAction Close = Export<WindowAction>("rd_notice_close");
        internal static readonly ShowPrompt Ask = Export<ShowPrompt>("rd_invitation_run");
        internal static readonly Question Sharing = Export<Question>("rd_sharing_question");
        internal static readonly ShareStart StartShare = Export<ShareStart>("rd_share_begin");
        internal static readonly Watch Listen = Export<Watch>("rd_notice_watch");
        internal static readonly ShareClose CloseShare = Export<ShareClose>("rd_share_close");
    }

    [ThreadStatic] private static Dictionary<(ulong, uint), Action<uint>>? listeners;
    private static readonly Notify Report = (id, tray, result) =>
    {
        try { if (listeners != null && listeners.Remove((id, tray), out var handler)) handler(result); }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); }
    };

    private static bool Subscribe(ulong id, uint tray, Action<uint> handler)
    {
        listeners ??= [];
        if (!listeners.TryAdd((id, tray), handler)) return false;
        if (Window.Listen(id, tray, Report) == 1) return true;
        listeners.Remove((id, tray));
        return false;
    }
    private ulong token;
    internal bool IsDisposed { get; private set; }
    internal event EventHandler? ViewSessionRequested, EndSupportRequested, Shown, FormClosed;
    internal static void Prepare() => _ = Window.Open;
    internal static void BindActiveTray(System.ComponentModel.IComponent tray, EventHandler end)
    {
        ulong share = Window.StartShare();
        if (share == 0) return; // The original notice still owns its End button.
        if (!Subscribe(share, 1, _ => end(tray, EventArgs.Empty))) { Window.CloseShare(share); return; }
        tray.Disposed += (_, _) => { listeners?.Remove((share, 1)); Window.CloseShare(share); };
    }
    internal void Activate() { if (token != 0 && stayOpen) Window.Activate(token); }

    private static uint Language => UiCulture.Resolve(UiCulture.ApplicationLanguage ??
        CultureInfo.CurrentUICulture).TwoLetterISOLanguageName switch { "fr" => 1u, "es" => 2u, _ => 0u };

    internal static bool ConfirmSharing(string message, string title) => Window.Sharing(message, title) == 1;

    internal static bool AskToShare(Func<bool> active, CancellationToken ct)
    {
        if (ct.IsCancellationRequested || !active()) return false;
        var lifetime = System.Diagnostics.Stopwatch.StartNew();
        int Current()
        {
            try { return !ct.IsCancellationRequested && lifetime.Elapsed.TotalSeconds < 10 && active() ? 1 : 0; }
            catch (Exception) { return 0; }
        }
        return Window.Ask(Language, AppTheme.Dark ? 1u : 0u, Current) == 6 && Current() == 1;
    }

    internal void Show()
    {
        ObjectDisposedException.ThrowIf(IsDisposed, this);
        if (token != 0) return;
        try
        {
            token = Window.Open(Language, AppTheme.Dark ? 1u : 0u, stayOpen ? 1u : 0u);
            if (token == 0 || Window.Read(token) != 1 || !Subscribe(token, 0, OnAction))
                throw new InvalidOperationException("The support notice could not be displayed.");
        }
        catch
        {
            Close();
            EndSupportRequested?.Invoke(this, EventArgs.Empty);
            throw;
        }
        Shown?.Invoke(this, EventArgs.Empty);
    }

    private void OnAction(uint result)
    {
        if (token == 0) return;
        Close();
        if (result == 5 && !stayOpen) ViewSessionRequested?.Invoke(this, EventArgs.Empty);
        else if (result is not (2 or 3)) EndSupportRequested?.Invoke(this, EventArgs.Empty);
    }

    internal void Close() => Dispose();
    public void Dispose()
    {
        if (IsDisposed) return;
        IsDisposed = true;
        listeners?.Remove((token, 0));
        if (token != 0) Window.Close(token);
        token = 0;
        FormClosed?.Invoke(this, EventArgs.Empty);
    }
}
#else
global using SessionNotice = RemoteDebugger.SupportConnectionNotice;
#endif
