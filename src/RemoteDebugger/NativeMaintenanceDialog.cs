#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;
using Forms = System.Windows.Forms;

namespace RemoteDebugger;

// Empty modal owner for the signed host's confirmation and file picker.
// The DLL owns every child HWND. The host resolves indices against its own
// model and reads the bounded edit text only for a user-requested search.
internal abstract class NativeMaintenanceDialog : Forms.Form
{
    private delegate ulong CreateView(nint host, nint owner, [In] byte[] bytes, uint size);
    private delegate uint UpdateView(ulong token, [In] byte[] bytes, uint size);
    private delegate ulong ReadEvent(ulong token);
    private delegate uint CloseView(ulong token);
    private delegate uint ReadQuery(ulong token, [Out] ushort[] buffer, uint size);
    private static class Window
    {
        private static readonly nint Module = SupportInstaller.UpdateGuard.LoadNotice();
        private static T Export<T>(string name) where T : Delegate =>
            Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(Module, name));
        internal static readonly CreateView Open = Export<CreateView>("rd_maintenance_open");
        internal static readonly UpdateView Update = Export<UpdateView>("rd_maintenance_update");
        internal static readonly ReadEvent Poll = Export<ReadEvent>("rd_maintenance_poll");
        internal static readonly CloseView Close = Export<CloseView>("rd_maintenance_close");
        internal static readonly ReadQuery Query = Export<ReadQuery>("rd_maintenance_query");
        internal static readonly CloseView FocusQuery = Export<CloseView>("rd_maintenance_focus_query");
    }

    protected sealed record ResultRow(string Name, string Id, string Version);
    protected sealed record ReviewView(string Title, string[] Labels, string[] Values, string Verified,
        string TitleTip, string PublisherTip, string SourceTip);
    protected sealed class ApplicationView
    {
        public string Placeholder = T("SearchHint"), Secondary = UiText.Cancel;
        public ResultRow[] Rows = [];
        public int Index = -1;
        public ReviewView? Review;
    }

    private sealed class Display
    {
        public string Title = "", Target = "", Close = "", First = "", Second = "", Heading = "", Identity = "",
            Caption = "", VersionLabel = "", Version = "", Hint = "", Action = "", Status = "", Detail = "";
        public List<string> Options = [];
        public int Selected;
        public bool Debugger, Busy, CanChoose, CanSubmit, Failed, Done, Dark, HighContrast;
        public ApplicationView? Add;
    }
    private static readonly JsonSerializerOptions Json = new() { IncludeFields = true };
    private readonly Display view;
    private readonly Forms.Form owner;
    private readonly Forms.Timer poll = new() { Interval = 30 };
    private ulong token;
    private Size rounded;
    private Action<bool>? switchTab;
    private Action<int>? choose;
    private Func<Task>? submit;
    protected readonly CancellationTokenSource Lifetime = new();
    protected static string T(string key) => UiText.Get("Maint" + key);
    protected bool CanSubmit
    {
        get => token != 0 && !Lifetime.IsCancellationRequested && !view.Busy && view.CanSubmit;
        set => view.CanSubmit = value;
    }

    protected NativeMaintenanceDialog(Forms.Form owner, string title, string target, string glyph, string first, string second)
    {
        this.owner = owner;
        view = new() { Title = title, Target = target, First = first, Second = second, Close = UiText.Get("Close") };
        Text = title + " · " + target;
        AutoScaleMode = Forms.AutoScaleMode.None;
        FormBorderStyle = Forms.FormBorderStyle.None;
        ShowInTaskbar = false;
        StartPosition = Forms.FormStartPosition.Manual;
        Location = owner.Location;
        BackColor = AppTheme.Background(Color.White);
        poll.Tick += Read;
    }

    protected void Bind(Action<bool> tabs, Action<int> choice, Func<Task> primary) =>
        (switchTab, choose, submit) = (tabs, choice, primary);
    protected void SetPage(ApplicationView page, string hint, string primary)
    {
        view.Add = page;
        view.Debugger = false;
        view.Hint = hint;
        view.Action = primary;
    }
    protected void SelectTab(bool browse) { view.Debugger = browse; Present(); }
    protected void FocusSearch()
    {
        if (token != 0 && !Lifetime.IsCancellationRequested) Window.FocusQuery(token);
    }
    protected string QueryText
    {
        get
        {
            ushort[] buffer = new ushort[101];
            uint size = Window.Query(token, buffer, (uint)buffer.Length);
            if (size is 0 or > 101) { Cancel(); return ""; }
            return new string(MemoryMarshal.Cast<ushort, char>(buffer.AsSpan(0, (int)size - 1)));
        }
    }
    protected virtual Task<bool> ApplicationEvent(ulong action) => Task.FromResult(false);
    protected void SetChoices(bool second, string heading, string caption, List<string> options, int index) =>
        (view.Debugger, view.Heading, view.Caption, view.Options, view.Selected) = (second, heading, caption, options, index);
    protected void SetFields(string account, string label, string available, string hint, string action, bool enabled) =>
        (view.Identity, view.VersionLabel, view.Version, view.Hint, view.Action, view.CanChoose) =
        (account, label, available, hint, action, enabled);
    protected void SetBusyState(bool busy)
    {
        view.Busy = busy;
        view.CanChoose = !busy;
        if (!busy) Present();
    }
    protected void SetStatus(string text, bool failed = false, bool done = false, string? detail = null)
    {
        (view.Status, view.Failed, view.Done, view.Detail) = (text, failed, done, detail ?? text);
        Present();
    }
    private byte[] Snapshot()
    {
        view.Dark = AppTheme.Dark;
        view.HighContrast = Forms.SystemInformation.HighContrast;
        return JsonSerializer.SerializeToUtf8Bytes(view, Json);
    }
    protected void Present()
    {
        if (token == 0) return;
        try
        {
            var bytes = Snapshot();
            if (Window.Update(token, bytes, (uint)bytes.Length) == 1) return;
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); }
        Cancel();
    }

    // Let modal prompts run on this UI thread. A submitted operation disables
    // its buttons synchronously, while both Close controls remain available.
    private async void Read(object? sender, EventArgs e)
    {
        if (token == 0 || !Enabled || Lifetime.IsCancellationRequested) return;
        try
        {
            if (view.Dark != AppTheme.Dark || view.HighContrast != Forms.SystemInformation.HighContrast) Present();
            if (token == 0) return;
            ulong action = Window.Poll(token);
            if (view.Add != null)
            {
                if (action == 1 || await ApplicationEvent(action)) return;
                Cancel();
                return;
            }
            switch (action)
            {
                case 1: return;
                case 3 or 4 when !view.Busy && switchTab != null: switchTab(action == 4); return;
                case 6 when CanSubmit && submit != null: await submit(); return;
                default:
                    if ((uint)action == 5 && view.CanChoose && !view.Busy &&
                        (action >> 32) < (uint)view.Options.Count && choose != null)
                    {
                        choose((int)(action >> 32));
                        return;
                    }
                    break;
            }
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); }
        Cancel();
    }

    internal Forms.DialogResult ShowModal(Forms.Form parent)
    {
        if (parent != owner || owner.IsDisposed || Lifetime.IsCancellationRequested) return Forms.DialogResult.Cancel;
        using var shade = new Forms.Form { FormBorderStyle = Forms.FormBorderStyle.None, ShowInTaskbar = false,
            StartPosition = Forms.FormStartPosition.Manual, Bounds = owner.RectangleToScreen(owner.ClientRectangle),
            BackColor = Color.FromArgb(13, 27, 50), Opacity = .40 };
        shade.Show(owner);
        return ShowDialog(shade);
    }

    protected override void OnLoad(EventArgs e)
    {
        base.OnLoad(e);
        try
        {
            var bytes = Snapshot();
            token = Window.Open(Handle, owner.Handle, bytes, (uint)bytes.Length);
            if (token != 0)
            {
                ControlRegions.ApplyRounded(this, ref rounded, (int)Math.Round(ClientSize.Width * 10 / 674d));
                return;
            }
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); }
        Cancel();
    }
    protected override void OnShown(EventArgs e)
    {
        if (token == 0 || Lifetime.IsCancellationRequested) return;
        poll.Start();
        base.OnShown(e);
    }
    private void Cancel()
    {
        Stop();
        DialogResult = Forms.DialogResult.Cancel;
    }
    private void Stop()
    {
        if (Lifetime.IsCancellationRequested) return;
        poll.Stop();
        var old = token;
        token = 0;
        Lifetime.Cancel();
        if (old != 0) Window.Close(old);
    }
    protected override void OnFormClosed(Forms.FormClosedEventArgs e)
    {
        Stop();
        base.OnFormClosed(e);
    }
    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            Stop();
            poll.Dispose();
            Lifetime.Dispose();
        }
        base.Dispose(disposing);
    }
}
#endif
