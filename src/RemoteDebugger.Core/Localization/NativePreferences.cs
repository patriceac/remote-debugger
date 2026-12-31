#if RD_NATIVE_DESKTOP
using System.Resources;
using System.Runtime.InteropServices;
using System.Text.Json;

namespace RemoteDebugger.Core;

// No native library lookup in Core. The signed host supplies either its
// application image or the installer's short-lived verified image.
internal static class NativePreferences
{
    internal const string Export = "rd_host_preferences";
    internal delegate int Query(byte[] request, nuint length, NativeSecurity.Emit emit);
    private static readonly object lifetime = new();
    internal static Query Bootstrap { private get; set; } = null!;
    private static Query? application;
    internal static int WithImage(Query read, Func<int> run)
    {
        lock (lifetime) application = read;
        try { return run(); }
        finally { lock (lifetime) application = null; }
    }

    internal static string Read(object request)
    {
        byte[] bytes = JsonSerializer.SerializeToUtf8Bytes(request);
        string? value = null;
        int Copy(nint data, nuint length)
        {
            try { value = Marshal.PtrToStringUTF8(data, checked((int)length)); return 1; }
            catch { return 0; }
        }
        // A setup module may be unloaded immediately after selecting the
        // requested operation. Only the application call owns a shared image.
        int? status;
        lock (lifetime)
            status = application?.Invoke(bytes, (nuint)bytes.Length, Copy);
        status ??= Bootstrap(bytes, (nuint)bytes.Length, Copy);
        return status switch
        {
            1 when value != null => value,
            -1 => throw new MissingManifestResourceException("Unknown desktop resource."),
            -2 => throw new UnauthorizedAccessException("Cannot save the desktop preference."),
            _ => throw new IOException("Cannot access the desktop preference.")
        };
    }
}
#endif
