using System.Globalization;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;

namespace RemoteDebugger;

internal static class WindowsFeed
{
    internal static readonly TimeSpan CheckInterval = TimeSpan.FromHours(12);
    internal static TimeSpan StartupDelay(TimeSpan elapsed) =>
        elapsed < TimeSpan.FromMinutes(10) ? TimeSpan.FromMinutes(10) - elapsed : TimeSpan.Zero;
    internal const string Origin = "https://remote-debugger-relay.pmelekian.workers.dev";
    internal const string ServiceName = "RemoteDebuggerUpdater";
    internal const int CheckNowCommand = 128;
    internal const string FileName = "RemoteDebugger.Updater.exe";
    internal const string SessionEvent = @"Global\RemoteDebugger.ActiveSupport";
    internal static string Install => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "RemoteDebugger", "Updater");
    internal static string Data => Path.Combine(Install, "Private");
    internal static string Identity => Path.Combine(Install, "identity.txt");
    internal static string Enrolled => Path.Combine(Install, "enrolled.txt");
    internal static string Receipt => Path.Combine(Install, "ready.json");
    internal static string Pending => Path.Combine(Install, "applying.json");

#if !RD_NATIVE_DESKTOP
    internal static Dictionary<string, string> Headers(X509Certificate2 cert, string method, string path, byte[] body, string? sessionKey = null)
    {
        using var key = cert.GetRSAPrivateKey() ?? throw new CryptographicException("Missing device key.");
        string time = DateTimeOffset.UtcNow.ToUnixTimeSeconds().ToString(CultureInfo.InvariantCulture);
        string nonce = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
        string message = string.Join("\n", "RD.Device.1", method, path, Convert.ToHexString(SHA256.HashData(body)),
            time, nonce, sessionKey ?? "");
        byte[] proof = key.SignData(Encoding.UTF8.GetBytes(message), HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
        return new()
        {
            ["X-Device-Certificate"] = Convert.ToBase64String(cert.RawData),
            ["X-Device-Time"] = time,
            ["X-Device-Nonce"] = nonce,
            ["X-Device-Signature"] = Convert.ToBase64String(proof)
        };
    }
#endif
}
