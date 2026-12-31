#if RD_NATIVE_DESKTOP
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Both native modules are loaded through the installed desktop's update guard.
internal sealed class MaintenanceForm : IDisposable
{
    private delegate nint OpenPage(byte[] input, nuint length);
    private delegate int DarkMode();
    private delegate uint RunModal(nint owner, SafeHandle page, nint step, DarkMode dark);
    private delegate void ClosePage(nint page);
    private static readonly OpenPage Open = NativeFrames.Export<OpenPage>("rd_maintenance_page_open");
    private static readonly RunModal Run = Marshal.GetDelegateForFunctionPointer<RunModal>(
        NativeLibrary.GetExport(SupportInstaller.UpdateGuard.LoadNotice(), "rd_maintenance_run"));
    private static readonly ClosePage Release = NativeFrames.Export<ClosePage>("rd_maintenance_page_close");

    private sealed class Page : SafeHandle
    {
        internal Page(byte[] input) : base(0, true)
        {
            SetHandle(Open(input, (nuint)input.Length));
            if (IsInvalid) throw new InvalidDataException("Invalid maintenance page.");
        }
        public override bool IsInvalid => handle == 0;
        protected override bool ReleaseHandle() { Release(handle); return true; }
    }

    private readonly Page page;
    private readonly nint owner;

    internal MaintenanceForm(nint owner, string root, string computer, string fingerprint)
    {
        this.owner = owner;
        int language = UiCulture.Resolve(UiCulture.ApplicationLanguage ?? CultureInfo.CurrentUICulture)
            .TwoLetterISOLanguageName switch { "fr" => 1, "es" => 2, _ => 0 };
        page = new(JsonSerializer.SerializeToUtf8Bytes(new { root = Path.GetFullPath(root), computer, fingerprint, language }));
    }

    private static int IsDark()
    {
        try { return AppTheme.Dark ? 1 : 0; }
        catch { return 0; }
    }

    internal void ShowModal() => Run(owner, page, NativeFrames.MaintenanceStep, IsDark);
    public void Dispose() => page.Dispose();
}
#endif
