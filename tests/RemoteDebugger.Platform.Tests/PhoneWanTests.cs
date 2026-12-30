using System.Net;
using System.Net.Sockets;
using System.Text;
using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;

public sealed class PhoneWanTests
{
    [Fact]
    public void FirewallOnlyAcceptsFixedReceiverAndTrialCallbackPurposes()
    {
        var ordinary = Json.Element(new { });
        var callback = Json.Element(new { phoneCallback = true });
        Assert.Equal(45832, WanFirewall.LeasePort(ordinary, false));
        Assert.Equal(45832, WanFirewall.LeasePort(ordinary, true));
        Assert.Equal(45834, WanFirewall.LeasePort(callback, true));
        Assert.Throws<ArgumentException>(() => WanFirewall.LeasePort(callback, false));
        Assert.Throws<ArgumentException>(() => WanFirewall.LeasePort(Json.Element(new { phoneCallback = 45832 }), true));
        Assert.Throws<ArgumentException>(() => WanFirewall.LeasePort(Json.Element(new { phoneCallback = true, port = 443 }), true));
    }

    [Fact]
    public async Task TrialCallbackOnlyAuthenticatesTheFreshTicketOnItsOwnListener()
    {
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        async Task SendAsync(string ticket, char marker, CancellationToken ct)
        {
            using var phone = new TcpClient();
            await phone.ConnectAsync((IPEndPoint)listener.LocalEndpoint, ct);
            await phone.GetStream().WriteAsync(Encoding.ASCII.GetBytes("R" + ticket + marker), ct);
        }

        string? previous = null;
        int authenticated = 0;
        for (int i = 0; i < 2; i++)
        {
            using var direct = await PhoneWan.CallbackAsync(IPAddress.Loopback, async (ticket, ct) =>
            {
                await SendAsync(ticket, 'X', ct);
                using var ordinary = await listener.AcceptTcpClientAsync(ct);
                Assert.False(await PhoneWan.TryAcceptAsync(ordinary, IPAddress.Loopback, ct));
                if (previous != null) await SendAsync(previous, 'X', ct);
                await SendAsync(ticket, '*', ct);
                previous = ticket;
            }, (raw, _) => { authenticated++; return Task.FromResult(raw); }, deadline.Token, listener);
            Assert.Equal((int)'*', direct.ReadByte());
        }
        Assert.Equal(2, authenticated);
    }

    [Fact]
    public void CellularKeepAliveTapersOnlyOnDirectWan()
    {
        Assert.Equal(40, MainForm.PhoneKeepAliveMs(true, -1));
        Assert.Equal(250, MainForm.PhoneKeepAliveMs(true, 0));
        Assert.Equal(15_000, MainForm.PhoneKeepAliveMs(true, 30_000));
        Assert.Equal(15_000, MainForm.PhoneKeepAliveMs(false, -1));
    }

    [Fact]
    public void OnlySlowExtraPhonePulsesBackOffFromReceipt()
    {
        Assert.Equal(0, MainForm.PhoneKeepAliveBackoffUntil(40, 1000, 1199));
        Assert.Equal(4200, MainForm.PhoneKeepAliveBackoffUntil(40, 1000, 1200));
        Assert.Equal(4600, MainForm.PhoneKeepAliveBackoffUntil(250, 1000, 1600));
        Assert.Equal(0, MainForm.PhoneKeepAliveBackoffUntil(15_000, 1000, 1600));
    }

    [Fact]
    public void DesktopFramesAndCellularPhoneVideoReleaseTheirSendSlotBeforeDecode()
    {
        var frame = new StreamPacket(StreamPacketKind.H264, 0, DateTimeOffset.UtcNow, 0, [0, 0, 0, 1, 0x65]);
        var jpeg = frame with { Kind = StreamPacketKind.Jpeg };
        foreach (var route in new[] { "Direct LAN", "Direct WAN", "Relay" })
        {
            Assert.True(RemoteClient.AcknowledgeOnReceipt(false, route, frame));
            Assert.True(RemoteClient.AcknowledgeOnReceipt(false, route, jpeg));
        }
        Assert.False(RemoteClient.AcknowledgeOnReceipt(false, "Relay", jpeg with { Kind = StreamPacketKind.JpegRegion }));
        Assert.False(RemoteClient.AcknowledgeOnReceipt(false, "", frame));
        Assert.False(RemoteClient.AcknowledgeOnReceipt(false, "Direct LAN", frame with { Kind = StreamPacketKind.Control }));
        Assert.False(RemoteClient.AcknowledgeOnReceipt(false, "Direct LAN", frame with { Sequence = -1 }));
        Assert.False(RemoteClient.AcknowledgeOnReceipt(false, "Direct LAN", jpeg with { Payload = [] }));
        Assert.True(RemoteClient.AcknowledgeOnReceipt(true, "Direct WAN", frame));
        Assert.False(RemoteClient.AcknowledgeOnReceipt(true, "Direct LAN", frame));
        Assert.False(RemoteClient.AcknowledgeOnReceipt(true, "Relay", frame));
        Assert.False(RemoteClient.AcknowledgeOnReceipt(true, "Direct WAN", jpeg));
        Assert.False(RemoteClient.AcknowledgeOnReceipt(true, "Direct WAN", frame with { Sequence = -1, Payload = [] }));
    }

    [Fact]
    public async Task CallbackMatchesSourceAndTicketOnlyOnceAndPreservesOrdinaryTls()
    {
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        async Task<TcpClient> SendAsync(string message)
        {
            using var phone = new TcpClient();
            await phone.ConnectAsync((IPEndPoint)listener.LocalEndpoint, deadline.Token);
            await phone.GetStream().WriteAsync(Encoding.ASCII.GetBytes(message), deadline.Token);
            return await listener.AcceptTcpClientAsync(deadline.Token);
        }

        using var stream = await PhoneWan.CallbackAsync(IPAddress.Loopback, async (ticket, ct) =>
        {
            Assert.Matches("^[0-9A-F]{64}$", ticket);
            using var tls = await SendAsync("\x16");
            Assert.False(await PhoneWan.TryAcceptAsync(tls, IPAddress.Loopback, ct));
            Assert.Equal(0x16, tls.GetStream().ReadByte());

            var callback = await SendAsync("R" + ticket + "*");
            Assert.False(await PhoneWan.TryAcceptAsync(callback, IPAddress.Any, ct));
            Assert.True(await PhoneWan.TryAcceptAsync(callback, IPAddress.Loopback, ct));
            using var replay = await SendAsync("R" + ticket);
            Assert.False(await PhoneWan.TryAcceptAsync(replay, IPAddress.Loopback, ct));
        }, (raw, _) => Task.FromResult(raw), deadline.Token);
        Assert.Equal((int)'*', stream.ReadByte());
    }

    [Fact]
    public async Task CallbackClosesEarlySocketWhenRequestFails()
    {
        using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        using var phone = new TcpClient();
        await Assert.ThrowsAsync<IOException>(() => PhoneWan.CallbackAsync(IPAddress.Loopback, async (ticket, ct) =>
        {
            await phone.ConnectAsync((IPEndPoint)listener.LocalEndpoint, ct);
            await phone.GetStream().WriteAsync(Encoding.ASCII.GetBytes("R" + ticket), ct);
            var callback = await listener.AcceptTcpClientAsync(ct);
            Assert.True(await PhoneWan.TryAcceptAsync(callback, IPAddress.Loopback, ct));
            throw new IOException("Lost request reply.");
        }, (_, _) => throw new InvalidOperationException(), deadline.Token));
        Assert.Equal(0, await phone.GetStream().ReadAsync(new byte[1], deadline.Token));
    }
}
