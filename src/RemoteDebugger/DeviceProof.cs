using System.Globalization;
using System.Net.Http;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;

namespace RemoteDebugger;

// The same certificate authenticates the TLS listener and each private relay request.
internal static class DeviceProof
{
    internal static Dictionary<string, string> Sign(string root, string method, string path,
        byte[] body, string? sessionKey = null)
    {
        using var cert = AgentServer.LoadIdentity(root);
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

    internal static void Authorize(HttpRequestMessage request, byte[] body, string root, InternetSettings? controller = null)
    {
        string path = request.RequestUri!.PathAndQuery;
        foreach (var header in Sign(root, request.Method.Method, path, body)) request.Headers.Add(header.Key, header.Value);
        if (controller != null)
            foreach (var header in controller.ControllerHeaders(path, root)) request.Headers.Add(header.Key, header.Value);
    }
}
