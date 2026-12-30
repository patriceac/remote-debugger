#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class UserPackage
{
    internal const int ChunkSize = 16 * 1024 * 1024;
    internal static string AppRoot => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        "Programs", "Solitaire Collection");

    private enum Action { Parse, VerifyInstaller, Installed, Inspect, ResumeActivation, Language }
    private delegate int PackageCall(Action action, byte[] manifest, nuint length, byte[] context, nuint count,
        [Out] byte[] output, nuint capacity);
    private static readonly PackageCall Call = NativeFrames.Export<PackageCall>("rd_user_package");

    private sealed record Details(string Product, string Version, string Sha256, int Size);
    private readonly Details release;
    private readonly byte[] manifest;
    internal string Product => release.Product;
    internal string Version => release.Version;
    internal string Sha256 => release.Sha256;
    internal int Size => release.Size;

    private UserPackage(Details release, byte[] manifest) => (this.release, this.manifest) = (release, manifest);

    private static int Invoke(Action action, byte[] bytes, byte[] context, byte[] output)
    {
        int result = Call(action, bytes, (nuint)bytes.Length, context, (nuint)context.Length, output, (nuint)output.Length);
        return result switch
        {
            -2 => throw new IOException("Unable to read application files."),
            < 0 => throw new InvalidDataException("Invalid application release or installation."),
            _ => result
        };
    }

    internal static UserPackage Parse(byte[] bytes, MaintenanceOrder? order = null)
    {
        if (bytes.Length is 0 or > 16384) throw new InvalidDataException("Invalid package metadata.");
        var manifest = (byte[])bytes.Clone();
        var output = new byte[512];
        int length = Invoke(Action.Parse, manifest, order == null ? [] : JsonSerializer.SerializeToUtf8Bytes(order, Json.Options), output);
        return new(JsonSerializer.Deserialize<Details>(output.AsSpan(0, length), Json.Options)
            ?? throw new InvalidDataException(), manifest);
    }

    internal static string SetupLanguage()
    {
        var locale = System.Globalization.CultureInfo.CurrentUICulture.TwoLetterISOLanguageName;
        var output = new byte[16];
        int length = Invoke(Action.Language, [], Encoding.UTF8.GetBytes(locale), output);
        return Encoding.UTF8.GetString(output, 0, length);
    }

    private int Run(Action action, string path) => Invoke(action, manifest, Encoding.UTF8.GetBytes(path), []);
    internal void VerifyInstaller(string path) => Run(Action.VerifyInstaller, path);
    internal void ResumeActivation() => Run(Action.ResumeActivation, AppRoot);
    internal SoftwareExit? Installed(bool inspect)
    {
        int exit = Run(inspect ? Action.Inspect : Action.Installed, AppRoot);
        return exit == 0 ? null : (SoftwareExit)exit;
    }
}
#endif
