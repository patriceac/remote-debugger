using System.Net;
using System.Xml.Linq;
using RemoteDebugger;
using Xunit;

public sealed class UpnpPortMapperTests
{
    private static readonly IPAddress Local = IPAddress.Parse("192.168.1.23"), Gateway = IPAddress.Parse("192.168.1.1");
    private static Task<PortLease?> Map(HttpClient http) => UpnpPortMapper.MapAsync(http, new Uri("http://192.168.1.1/igd.xml"),
        Local, Gateway, 45832, 120, default);

    [Theory]
    [InlineData(1800, 900)]
    [InlineData(120, 60)]
    [InlineData(1, 1)]
    public void RenewalFollowsActualRouterLifetime(int granted, int delay) =>
        Assert.Equal(delay, AutomaticWan.RenewalSeconds(granted));

    [Fact]
    public void OneFailedSetupDoesNotDelayDirectHandoffForAMinute() =>
        Assert.Equal(new[] { 2, 5, 15, 30, 60, 60 }, Enumerable.Range(1, 6).Select(AutomaticWan.RetrySeconds));

    [Fact]
    public async Task IgdPreservesOccupiedPortsAndOnlyRenewsOrRemovesItsOwnLease()
    {
        var router = new FakeRouter();
        using var http = new HttpClient(router);
        var lease = Assert.IsType<PortLease>(await Map(http));
        Assert.Equal("203.0.113.1", lease.ExternalAddress.ToString());
        Assert.InRange(lease.ExternalPort, 49152, 65535);
        Assert.Equal(120, lease.LifetimeSeconds);
        Assert.Equal(lease.ExternalPort, (await lease.RenewAsync(default))?.ExternalPort);
        await lease.DeleteAsync(default);
        Assert.Equal((2, 1), (router.Adds, router.Deletes));
        var next = Assert.IsType<PortLease>(await Map(http));
        router.Owner = "reassigned";
        Assert.Null(await next.RenewAsync(default));
        await next.DeleteAsync(default);
        Assert.Equal((3, 1), (router.Adds, router.Deletes));
    }

    [Fact]
    public async Task IgdRetriesAnotherPortWhenAnApparentlyFreePortConflictsOnAdd()
    {
        var router = new FakeRouter { ConflictOnAdd = true, BlockedAlternatives = 2 };
        using var http = new HttpClient(router);
        var lease = Assert.IsType<PortLease>(await Map(http));
        Assert.InRange(lease.ExternalPort, 49152, 65535);
        Assert.Equal(0, router.Deletes);
        await lease.DeleteAsync(default);
        Assert.Equal((1, 1), (router.Adds, router.Deletes));
    }

    [Fact]
    public async Task IgdRejectsOffGatewayControlAndCleansUpUnexpectedPermanentLease()
    {
        var router = new FakeRouter { Control = "http://192.168.1.2/other" };
        using var http = new HttpClient(router);
        Assert.Null(await Map(http));
        router.Control = "/wan";
        router.Duration = 0;
        Assert.Null(await Map(http));
        Assert.Equal((1, 1), (router.Adds, router.Deletes));
    }

    private sealed class FakeRouter : HttpMessageHandler
    {
        public string Control = "/wan", Owner = "";
        public int Adds, Deletes, BlockedAlternatives, Duration = 120;
        public bool ConflictOnAdd;
        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            Assert.Equal(Gateway.ToString(), request.RequestUri!.Host);
            if (request.Method == HttpMethod.Get)
                return new(HttpStatusCode.OK) { Content = new StringContent($"<root><service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:2</serviceType><controlURL>{Control}</controlURL></service></root>") };
            string action = request.Headers.GetValues("SOAPAction").Single().Trim('"').Split('#')[1];
            var args = XElement.Parse(await request.Content!.ReadAsStringAsync(ct)).Descendants().First(e => e.Name.LocalName == action);
            string result = "";
            if (action == "GetExternalIPAddress") result = "<NewExternalIPAddress>203.0.113.1</NewExternalIPAddress>";
            else if ((int?)args.Element("NewExternalPort") == 45832 && !ConflictOnAdd)
                Assert.Equal("GetSpecificPortMappingEntry", action);
            else if (action == "AddPortMapping" && ((int?)args.Element("NewExternalPort") == 45832 || BlockedAlternatives-- > 0))
                return new(HttpStatusCode.InternalServerError) { Content = new StringContent("<Fault><errorCode>718</errorCode></Fault>") };
            else if (action == "GetSpecificPortMappingEntry")
            {
                if (Owner == "") return new(HttpStatusCode.InternalServerError) { Content = new StringContent("<Fault><errorCode>714</errorCode></Fault>") };
                result = $"<NewInternalClient>{Local}</NewInternalClient><NewInternalPort>45832</NewInternalPort><NewEnabled>1</NewEnabled><NewPortMappingDescription>{Owner}</NewPortMappingDescription><NewLeaseDuration>{Duration}</NewLeaseDuration>";
            }
            else if (action == "AddPortMapping")
            {
                Assert.Equal("TCP", (string?)args.Element("NewProtocol"));
                Assert.Equal(120, (int?)args.Element("NewLeaseDuration"));
                Owner = args.Element("NewPortMappingDescription")!.Value;
                Adds++;
            }
            else { Assert.Equal("DeletePortMapping", action); Owner = ""; Deletes++; }
            return new(HttpStatusCode.OK) { Content = new StringContent($"<Body><{action}Response>{result}</{action}Response></Body>") };
        }
    }
}
