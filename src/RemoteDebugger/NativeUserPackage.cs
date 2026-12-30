#if RD_NATIVE_DESKTOP
using System.Runtime.InteropServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record UserPackage(string Product, string Version, string Sha256)
{
    private delegate int PackageCall(byte[] manifest, nuint length, [Out] byte[] output, nuint capacity);

    internal static UserPackage Parse(byte[] bytes)
    {
        var output = new byte[512];
        int length = NativeFrames.Export<PackageCall>("rd_user_package")(bytes, (nuint)bytes.Length, output, (nuint)output.Length);
        if (length <= 0) throw new InvalidDataException("Invalid application release.");
        return JsonSerializer.Deserialize<UserPackage>(output.AsSpan(0, length), Json.Options)
            ?? throw new InvalidDataException();
    }
}
#endif
