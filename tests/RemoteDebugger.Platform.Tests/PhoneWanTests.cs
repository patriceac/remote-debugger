using System.Net;
using System.Net.Sockets;
using System.Text;
using RemoteDebugger;
using Xunit;

public sealed class PhoneWanTests
{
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
