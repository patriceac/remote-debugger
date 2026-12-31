using System.Net.Http;

namespace RemoteDebugger;

// The same certificate authenticates the TLS listener and each private relay request.
internal static class DeviceProof
{
    internal static Dictionary<string, string> Sign(string root, string method, string path,
        byte[] body, string? sessionKey = null)
    {
#if RD_NATIVE_DESKTOP
        return NativeMobileIdentity.Headers(root, method, path, body, sessionKey);
#else
        using var cert = AgentServer.LoadIdentity(root);
        return WindowsFeed.Headers(cert, method, path, body, sessionKey);
#endif
    }

    internal static void Authorize(HttpRequestMessage request, byte[] body, string root, InternetSettings? controller = null)
    {
        string path = request.RequestUri!.PathAndQuery;
        foreach (var header in Sign(root, request.Method.Method, path, body)) request.Headers.Add(header.Key, header.Value);
        if (controller != null)
            foreach (var header in controller.ControllerHeaders(path, root)) request.Headers.Add(header.Key, header.Value);
    }
}
