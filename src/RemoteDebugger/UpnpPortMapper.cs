using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Text;
using System.Xml;
using System.Xml.Linq;

namespace RemoteDebugger;

internal static class UpnpPortMapper
{
    private const string Service = "urn:schemas-upnp-org:service:";
    private static readonly HttpClient Http = new(new HttpClientHandler { AllowAutoRedirect = false, UseProxy = false, UseCookies = false })
        { Timeout = TimeSpan.FromMilliseconds(1500), MaxResponseContentBufferSize = 128 * 1024 };

    internal static async Task<PortLease?> TryMapAsync(IPAddress local, IPAddress gateway, int port, int lifetimeSeconds, CancellationToken ct)
    {
        try
        {
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
            timeout.CancelAfter(1500);
            using var udp = new UdpClient(new IPEndPoint(local, 0));
            udp.Client.SetSocketOption(SocketOptionLevel.IP, SocketOptionName.MulticastInterface, local.GetAddressBytes());
            var group = new IPEndPoint(IPAddress.Parse("239.255.255.250"), 1900);
            foreach (var target in new[] { "urn:schemas-upnp-org:device:InternetGatewayDevice:1", Service + "WANIPConnection:1", Service + "WANPPPConnection:1" })
            {
                string search = $"M-SEARCH * HTTP/1.1\r\nHOST: {group}\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {target}\r\n\r\n";
                await udp.SendAsync(Encoding.ASCII.GetBytes(search), group, timeout.Token);
            }
            while (true)
            {
                var reply = await udp.ReceiveAsync(timeout.Token);
                if (!reply.RemoteEndPoint.Address.Equals(gateway) || reply.Buffer.Length > 8192) continue;
                string? location = DiscoveryLocation(reply.Buffer);
                if (!Uri.TryCreate(location, UriKind.Absolute, out var url) || !OnGateway(url, gateway)) continue;
                timeout.CancelAfter(2500);
                return await MapAsync(Http, url, local, gateway, port, lifetimeSeconds, timeout.Token);
            }
        }
        catch (Exception ex) when (ex is SocketException or HttpRequestException or IOException or XmlException or OperationCanceledException)
        {
            ct.ThrowIfCancellationRequested();
            return null;
        }
    }

    private static string? DiscoveryLocation(byte[] packet)
    {
#if RD_NATIVE_DESKTOP
        if (NativeStandby.Installed) return NativeNetwork.DiscoveryLocation(packet);
#endif
        var lines = Encoding.ASCII.GetString(packet).Split('\n');
        if (!lines[0].StartsWith("HTTP/1.1 200 ", StringComparison.OrdinalIgnoreCase)) return null;
        return lines.FirstOrDefault(l => l.StartsWith("LOCATION:", StringComparison.OrdinalIgnoreCase))?[9..].Trim();
    }

    private static bool OnGateway(Uri url, IPAddress gateway) =>
        url.Scheme == "http" && url.UserInfo.Length == 0 && url.Host == gateway.ToString() && url.Port > 0;

    private static string Field(XElement? element, string name) =>
        element?.Elements().FirstOrDefault(e => e.Name.LocalName == name)?.Value.Trim() ?? "";

    private static async Task<XElement> ReadAsync(HttpResponseMessage response, CancellationToken ct)
    {
        using var reader = XmlReader.Create(await response.Content.ReadAsStreamAsync(ct), new XmlReaderSettings { DtdProcessing = DtdProcessing.Prohibit });
        return XElement.Load(reader);
    }

    internal static async Task<PortLease?> MapAsync(HttpClient client, Uri location, IPAddress local, IPAddress gateway,
        int port, int lifetimeSeconds, CancellationToken ct)
    {
        if (!OnGateway(location, gateway) || port is < 1 or > 65535 || lifetimeSeconds is < 1 or > 604800) return null;
        using var response = await client.GetAsync(location, ct);
        var root = await ReadAsync(response.EnsureSuccessStatusCode(), ct);
        if (!Uri.TryCreate(location, Field(root, "URLBase"), out var baseUrl) || !OnGateway(baseUrl, gateway)) return null;
        foreach (var service in root.Descendants().Where(e => e.Name.LocalName == "service"))
        {
            string type = Field(service, "serviceType"), path = Field(service, "controlURL");
            if (type is not (Service + "WANIPConnection:1" or Service + "WANIPConnection:2" or Service + "WANPPPConnection:1") ||
                path.Length == 0 || !Uri.TryCreate(baseUrl, path, out var control) || !OnGateway(control, gateway)) continue;
            var router = new Router(client, control, type);
            var address = await router.ExternalAsync(ct);
            if (address == null) continue;
            // Some gateways reserve whole port ranges. Try one free port in each part
            // of the dynamic range before abandoning this gateway discovery.
            var alternatives = Enumerable.Range(0, 4).Select(i => 65535 - i * 4096 - Random.Shared.Next(4096));
            foreach (int external in alternatives.Prepend(port))
            {
                var mapping = new Mapping(router, local, port, external, lifetimeSeconds);
                if (await mapping.EntryAsync(ct) != null) continue;
                try { return await mapping.AddAsync(address, ct); }
                catch (PortConflictException) { } // Some gateways hide reserved ports from the lookup.
            }
        }
        return null;
    }

    private sealed class PortConflictException : IOException { }

    private sealed class Router(HttpClient client, Uri control, string type)
    {
        public async Task<IPAddress?> ExternalAsync(CancellationToken ct) =>
            IPAddress.TryParse(Field(await CallAsync("GetExternalIPAddress", "", ct), "NewExternalIPAddress"), out var ip) &&
                ip.AddressFamily == AddressFamily.InterNetwork && !ip.Equals(IPAddress.Any) ? ip : null;

        public async Task<XElement?> CallAsync(string action, string args, CancellationToken ct)
        {
            string body = $"""
                <?xml version="1.0"?>
                <s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
                <s:Body><u:{action} xmlns:u="{type}">{args}</u:{action}></s:Body></s:Envelope>
                """;
            using var request = new HttpRequestMessage(HttpMethod.Post, control) { Content = new StringContent(body, Encoding.UTF8, "text/xml") };
            request.Headers.Add("SOAPAction", $"\"{type}#{action}\"");
            using var response = await client.SendAsync(request, ct);
            var envelope = await ReadAsync(response, ct);
            // Only fault 714 means the port is free. Never replace a rule after an inconclusive lookup.
            if (response.StatusCode == HttpStatusCode.InternalServerError)
            {
                var code = envelope.Descendants().FirstOrDefault(e => e.Name.LocalName == "errorCode")?.Value.Trim();
                int fault =
#if RD_NATIVE_DESKTOP
                    NativeStandby.Installed ? NativeNetwork.UpnpFault(action, code) :
#endif
                    action == "GetSpecificPortMappingEntry" && code == "714" ? 714 :
                    action == "AddPortMapping" && code == "718" ? 718 : 0;
                if (fault == 714) return null;
                if (fault == 718) throw new PortConflictException();
            }
            response.EnsureSuccessStatusCode();
            return envelope.Descendants().FirstOrDefault(e => e.Name.LocalName == action + "Response")
                ?? throw new IOException("Missing UPnP action response.");
        }
    }

    private sealed class Mapping(Router router, IPAddress local, int port, int external, int lifetime)
    {
        private readonly string description = "RD-" + Guid.NewGuid().ToString("N")[..12];
        private string Key => $"<NewRemoteHost></NewRemoteHost><NewExternalPort>{external}</NewExternalPort><NewProtocol>TCP</NewProtocol>";
        public Task<XElement?> EntryAsync(CancellationToken ct) => router.CallAsync("GetSpecificPortMappingEntry", Key, ct);
        private bool Owns(XElement? entry) => Field(entry, "NewInternalClient") == local.ToString() &&
            Field(entry, "NewInternalPort") == port.ToString() && Field(entry, "NewPortMappingDescription") == description;

        public async Task<PortLease?> AddAsync(IPAddress address, CancellationToken ct)
        {
            string args = Key + $"<NewInternalPort>{port}</NewInternalPort><NewInternalClient>{local}</NewInternalClient><NewEnabled>1</NewEnabled>" +
                $"<NewPortMappingDescription>{description}</NewPortMappingDescription><NewLeaseDuration>{lifetime}</NewLeaseDuration>";
            await router.CallAsync("AddPortMapping", args, ct);
            var entry = await EntryAsync(ct);
            if (!Owns(entry)) return null;
            if (Field(entry, "NewEnabled") is not ("1" or "true") || !int.TryParse(Field(entry, "NewLeaseDuration"), out int seconds) ||
                seconds < 1 || seconds > lifetime)
            {
                await router.CallAsync("DeletePortMapping", Key, ct);
                return null;
            }
            return new(address, external, seconds, RenewAsync, DeleteAsync);
        }

        private async Task<PortLease?> RenewAsync(CancellationToken ct) =>
            await router.ExternalAsync(ct) is { } address && Owns(await EntryAsync(ct)) ? await AddAsync(address, ct) : null;

        private async Task DeleteAsync(CancellationToken ct)
        {
            if (Owns(await EntryAsync(ct))) await router.CallAsync("DeletePortMapping", Key, ct);
        }
    }
}
