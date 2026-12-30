#if RD_NATIVE_DESKTOP
global using SessionNotice = RemoteDebugger.NativeSessionNotice;
using System.Globalization;
using System.Runtime.InteropServices;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// The policy, session lifetime and approval dialog remain with the broker.
// The Rust window only reports local presentation events on its owning UI thread.
internal sealed class NativeSessionNotice(bool stayOpen = false) : IDisposable
{
    private delegate ulong ShowWindow(uint language, uint dark, uint details);
    private delegate ulong ShowPrompt(uint language, uint dark);
    private delegate uint WindowAction(ulong token);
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
        internal static readonly ShowPrompt Ask = Export<ShowPrompt>("rd_invitation_show");
        internal static readonly WindowAction Answer = Export<WindowAction>("rd_invitation_poll");
        internal static readonly ShareStart StartShare = Export<ShareStart>("rd_share_begin");
        internal static readonly WindowAction PollStop = Export<WindowAction>("rd_share_poll");
        internal static readonly ShareClose CloseShare = Export<ShareClose>("rd_share_close");
    }

    private readonly Forms.Timer timer = new() { Interval = 33 };
    private ulong token;
    internal bool IsDisposed { get; private set; }
    internal event EventHandler? ViewSessionRequested, EndSupportRequested, Shown, FormClosed;
    internal static void Prepare() => _ = Window.Open;
    internal static void BindActiveTray(Forms.NotifyIcon tray, EventHandler end)
    {
        ulong share = Window.StartShare();
        if (share == 0) return; // The original notice still owns its End button.
        var timer = new Forms.Timer { Interval = 100 };
        timer.Tick += (_, _) => { if (Window.PollStop(share) == 1) end(tray, EventArgs.Empty); };
        tray.Disposed += (_, _) => { timer.Dispose(); Window.CloseShare(share); };
        timer.Start();
    }
    internal void Activate() { if (token != 0 && stayOpen) Window.Activate(token); }

    private static uint Language => UiCulture.Resolve(UiCulture.ApplicationLanguage ??
        CultureInfo.CurrentUICulture).TwoLetterISOLanguageName switch { "fr" => 1u, "es" => 2u, _ => 0u };

    internal static bool AskToShare(Func<bool> active, CancellationToken ct)
    {
        if (ct.IsCancellationRequested || !active()) return false;
        using var context = new Forms.ApplicationContext();
        using var timer = new Forms.Timer { Interval = 33 };
        var lifetime = System.Diagnostics.Stopwatch.StartNew();
        bool current() => !ct.IsCancellationRequested && lifetime.Elapsed.TotalSeconds < 10 && active();
        bool accepted = false;
        ulong prompt = Window.Ask(Language, AppTheme.Dark ? 1u : 0u);
        if (prompt == 0) return false;
        try
        {
            if (!current() || Window.Answer(prompt) != 1) return false;
            timer.Tick += (_, _) =>
            {
                uint action = current() ? Window.Answer(prompt) : 0;
                if (action == 1) return;
                timer.Stop();
                accepted = action == 6 && current();
                context.ExitThread();
            };
            timer.Start();
            Forms.Application.Run(context);
            return accepted && current();
        }
        finally { timer.Stop(); Window.Close(prompt); }
    }

    internal void Show()
    {
        ObjectDisposedException.ThrowIf(IsDisposed, this);
        if (token != 0) return;
        try
        {
            token = Window.Open(Language, AppTheme.Dark ? 1u : 0u, stayOpen ? 1u : 0u);
            if (token == 0 || Window.Read(token) != 1)
                throw new InvalidOperationException("The support notice could not be displayed.");
        }
        catch
        {
            Close();
            EndSupportRequested?.Invoke(this, EventArgs.Empty);
            throw;
        }
        timer.Tick += Poll;
        timer.Start();
        Shown?.Invoke(this, EventArgs.Empty);
    }

    private void Poll(object? sender, EventArgs e)
    {
        if (token == 0) return;
        uint result = Window.Read(token);
        if (result == 1) return;
        Close();
        if (result == 5 && !stayOpen) ViewSessionRequested?.Invoke(this, EventArgs.Empty);
        else if (result is not (2 or 3)) EndSupportRequested?.Invoke(this, EventArgs.Empty);
    }

    internal void Close() => Dispose();
    public void Dispose()
    {
        if (IsDisposed) return;
        IsDisposed = true;
        timer.Dispose();
        if (token != 0) Window.Close(token);
        token = 0;
        FormClosed?.Invoke(this, EventArgs.Empty);
    }
}
#else
global using SessionNotice = RemoteDebugger.SupportConnectionNotice;
#endif
