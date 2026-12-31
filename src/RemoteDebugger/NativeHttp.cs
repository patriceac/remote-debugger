using System.Net;
using System.Net.Http;
#if RD_NATIVE_DESKTOP
using System.Security.Cryptography;
using System.Text.Json;
#endif

namespace RemoteDebugger;

// Keep the signed request and its cancellation budget together. Only the
// gateway client is allowed to use plaintext HTTP, always without a proxy.
internal static class RdHttp
{
    internal static HttpClient Create(TimeSpan timeout, int limit, bool gateway = false) =>
#if RD_NATIVE_DESKTOP
        new(new Handler(limit, gateway)) { Timeout = timeout, MaxResponseContentBufferSize = limit };
#else
        new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false, UseProxy = !gateway })
        { Timeout = timeout, MaxResponseContentBufferSize = limit };
#endif

#if RD_NATIVE_DESKTOP
    internal static string? Proxy(Uri address)
    {
        if (address.Scheme == "wss")
            address = new UriBuilder(address) { Scheme = "https", Port = address.Port }.Uri;
        var settings = HttpClient.DefaultProxy;
        if (settings.IsBypassed(address)) return null;
        var proxy = settings.GetProxy(address);
        if (proxy == null || proxy == address) return null;
        if (proxy.Scheme is not ("http" or "https") || proxy.UserInfo.Length != 0)
            throw new IOException("Unsupported relay proxy.");
        return proxy.GetLeftPart(UriPartial.Authority);
    }

    private sealed class Handler(int limit, bool gateway) : HttpMessageHandler
    {
        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            ct.ThrowIfCancellationRequested();
            var uri = request.RequestUri!;
            if (uri.Scheme != (gateway ? "http" : "https") || uri.UserInfo.Length != 0 || uri.Fragment.Length != 0)
                throw new HttpRequestException("Invalid network endpoint.");
            var content = request.Content;
            byte[] body = content == null ? [] : await content.ReadAsByteArrayAsync(ct).ConfigureAwait(false);
            var headers = request.Headers.Select(h => new[] { h.Key, string.Join(", ", h.Value) }).ToList();
            if (content?.Headers.ContentType is { } type) headers.Add(["Content-Type", type.ToString()]);
            try
            {
                var input = JsonSerializer.SerializeToUtf8Bytes(new
                {
                    method = request.Method.Method,
                    url = new UriBuilder(uri) { Host = uri.IdnHost }.Uri.AbsoluteUri,
                    proxy = gateway ? null : Proxy(uri),
                    headers, body
                });
                NativeIo.Reply reply;
                try { reply = await NativeIo.RunAsync(gateway ? 301 : 300, 0, input, limit, ct).ConfigureAwait(false); }
                finally { CryptographicOperations.ZeroMemory(input); }
                if (reply.Data.Length < 2 || reply.Data.Length - 2 > limit) throw new IOException("Invalid HTTP response.");
                var status = System.Buffers.Binary.BinaryPrimitives.ReadUInt16BigEndian(reply.Data);
                return new HttpResponseMessage((HttpStatusCode)status)
                {
                    RequestMessage = request,
                    Content = new ByteArrayContent(reply.Data, 2, reply.Data.Length - 2)
                };
            }
            catch (IOException ex) { throw new HttpRequestException("Network request failed.", ex); }
        }
    }
#endif
}
