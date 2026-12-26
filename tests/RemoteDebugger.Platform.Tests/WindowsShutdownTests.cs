using System.Text.Json;
using System.Windows.Forms;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class WindowsShutdownTests
{
    [Theory]
    [InlineData(0x11, 1, 0, false)]          // WM_QUERYENDSESSION
    [InlineData(0x16, 0, 0, false)]          // Shutdown cancelled
    [InlineData(0x16, 1, 0x80000000, false)] // Sign-out
    [InlineData(0x16, 1, 0xc0000000, false)] // Forced sign-out
    [InlineData(0x16, 1, 1, false)]          // Restart Manager
    [InlineData(0x16, 1, 0, true)]
    [InlineData(0x16, 1, 0x40000000, true)]
    public void OnlyConfirmedShutdownNotifies(int id, int confirmed, long reason, bool expected) =>
        Assert.Equal(expected, WindowsShutdown.Confirmed(Message.Create(0, id, confirmed, (nint)reason)));

    [Fact]
    public async Task ShutdownSendsTerminalPacketWithoutWaitingForViewerAck()
    {
        var sender = new DesktopStreamSender();
        using var wire = new MemoryStream();
        var shutdown = Task.Run(sender.NotifyShutdown);
        Assert.True(sender.Shutdown.WaitHandle.WaitOne(3000));
        await sender.SendShutdownAsync(wire, default);
        await shutdown;
        wire.Position = 0;
        var packet = await Wire.ReadStreamPacketAsync(wire, default);
        Assert.Equal(StreamPacketKind.Control, packet.Kind);
        var control = JsonSerializer.Deserialize<JsonElement>(packet.Payload);
        Assert.Equal("session_ended", control.Str("type"));
        Assert.Equal("device_shutting_down", control.Str("error"));
        Assert.True(control.GetProperty("shuttingDown").GetBoolean());
    }
}
