#if RD_NATIVE_DESKTOP
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// The parent modal thread lends its HWND to the existing confirmation and
// Add Application dialogs. Rust owns the selection and pending operation.
internal sealed class MaintenanceForm : NativeMaintenanceDialog
{
    private delegate nint OpenPage(byte[] input, nuint length);
    private delegate int Advance(SafeHandle page, ulong action, byte[] input, nuint length, out nint data);
    private delegate void ClosePage(nint page);
    private static readonly OpenPage Open = NativeFrames.Export<OpenPage>("rd_maintenance_page_open");
    private static readonly Advance Step = NativeFrames.Export<Advance>("rd_maintenance_page_step");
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
    private readonly MaintenanceClient client;

    internal MaintenanceForm(nint owner, string root, string computer, string fingerprint) : base(owner)
    {
        client = new(root);
        int language = UiCulture.Resolve(UiCulture.ApplicationLanguage ?? CultureInfo.CurrentUICulture)
            .TwoLetterISOLanguageName switch { "fr" => 1, "es" => 2, _ => 0 };
        page = new(JsonSerializer.SerializeToUtf8Bytes(new { root = Path.GetFullPath(root), computer, fingerprint, language }));
        PageEvent(0);
    }

    protected override unsafe void PageEvent(ulong action)
    {
        byte[] input = [];
        while (!IsDisposed)
        {
            int length = Step(page, action, input, (nuint)input.Length, out nint data);
            if (length == 0) return;
            if (length < 0 || data == 0) throw new InvalidDataException("Invalid maintenance action.");
            var reply = JsonSerializer.Deserialize<JsonElement>(new ReadOnlySpan<byte>((void*)data, length));
            GC.KeepAlive(page);
            if (reply.TryGetProperty("confirm", out var message))
                action = Confirm(message.GetString()!) ? 7UL : 8UL;
            else if (reply.TryGetProperty("browse", out var browse))
            {
                using var dialog = new AddApplicationForm(Handle, client, browse.GetBoolean());
                if (dialog.ShowModal() && dialog.Added is { } entry)
                {
                    action = 9;
                    input = JsonSerializer.SerializeToUtf8Bytes(entry, Json.Options);
                }
                else action = 8;
            }
            else
            {
                SetDisplay(reply.GetProperty("view"));
                return;
            }
        }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) page.Dispose();
        base.Dispose(disposing);
    }
}
#endif
