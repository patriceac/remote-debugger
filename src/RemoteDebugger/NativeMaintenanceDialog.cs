#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Rust owns the modal window and its message loop. The signed caller owns the
// catalog, selection, authorization checks and cancellable service requests.
internal abstract class NativeMaintenanceDialog : IDisposable
{
    private delegate int Tick(nint host, ulong token);
    private delegate int Contrast();
    private delegate uint Modal(nint owner, [In] byte[] bytes, uint size, Tick tick);
    private delegate int ConfirmView(ulong token, [MarshalAs(UnmanagedType.LPWStr)] string message,
        [MarshalAs(UnmanagedType.LPWStr)] string title);
    private delegate int BrowseView(ulong token, [MarshalAs(UnmanagedType.LPWStr)] string title,
        [In] ushort[] filter, [Out] ushort[] path);
    private delegate uint UpdateView(ulong token, [In] byte[] bytes, uint size);
    private delegate ulong ReadEvent(ulong token);
    private delegate uint CloseView(ulong token);
    private delegate uint ReadQuery(ulong token, [Out] ushort[] buffer, uint size);
    private static class Window
    {
        private static readonly nint Module = SupportInstaller.UpdateGuard.LoadNotice();
        private static T Export<T>(string name) where T : Delegate =>
            Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(Module, name));
        internal static readonly Modal Show = Export<Modal>("rd_maintenance_modal");
        internal static readonly Contrast HighContrast = Export<Contrast>("rd_maintenance_contrast");
        internal static readonly ConfirmView Confirm = Export<ConfirmView>("rd_maintenance_confirm");
        internal static readonly BrowseView Browse = Export<BrowseView>("rd_maintenance_browse");
        internal static readonly UpdateView Update = Export<UpdateView>("rd_maintenance_update");
        internal static readonly ReadEvent Poll = Export<ReadEvent>("rd_maintenance_poll");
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
    private readonly nint owner;
    private ulong token;
    private bool accepted;
    protected nint Handle { get; private set; }
    protected bool IsDisposed => Lifetime.IsCancellationRequested;
    protected event EventHandler? Shown;
    protected Action? OnTick;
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

    protected NativeMaintenanceDialog(nint owner, string title, string target, string glyph, string first, string second)
    {
        this.owner = owner;
        view = new() { Title = title, Target = target, First = first, Second = second, Close = UiText.Get("Close") };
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
        view.HighContrast = Window.HighContrast() != 0;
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
    private async void Read()
    {
        if (token == 0 || Lifetime.IsCancellationRequested) return;
        try
        {
            if (view.Dark != AppTheme.Dark || view.HighContrast != (Window.HighContrast() != 0)) Present();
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

    protected bool Confirm(string message) => token != 0 && Window.Confirm(token, message, T("Title")) == 1;
    protected string? PickInstaller()
    {
        ushort[] path = new ushort[32768];
        var filter = MemoryMarshal.Cast<char, ushort>((T("Installer") + "\0*.exe;*.msi;*.msix\0\0").AsSpan()).ToArray();
        if (token == 0 || Window.Browse(token, T("Browse"), filter, path) == 0) return null;
        int length = Array.IndexOf(path, (ushort)0);
        return length <= 0 ? null : new string(MemoryMarshal.Cast<ushort, char>(path.AsSpan(0, length)));
    }

    private int Pump(nint host, ulong id)
    {
        if (IsDisposed || accepted) return 0;
        try
        {
            if (token == 0)
            {
                Handle = host;
                token = id;
                Shown?.Invoke(this, EventArgs.Empty);
            }
            else
            {
                OnTick?.Invoke();
                Read();
            }
            return IsDisposed || accepted ? 0 : 1;
        }
        catch (Exception ex) { System.Diagnostics.Trace.WriteLine(ex.GetType().Name); return 0; }
    }

    internal bool ShowModal()
    {
        if (owner == 0 || IsDisposed || token != 0) return false;
        try
        {
            var bytes = Snapshot();
            return Window.Show(owner, bytes, (uint)bytes.Length, Pump) == 1 && accepted;
        }
        finally { Cancel(); }
    }

    protected void Accept() => accepted = true;
    private void Cancel()
    {
        token = 0;
        Handle = 0;
        if (!IsDisposed) Lifetime.Cancel();
    }

    public void Dispose()
    {
        Dispose(true);
        GC.SuppressFinalize(this);
    }

    protected virtual void Dispose(bool disposing)
    {
        if (!disposing) return;
        Cancel();
        Lifetime.Dispose();
    }
}
#endif
