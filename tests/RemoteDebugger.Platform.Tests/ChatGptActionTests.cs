using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class ChatGptActionTests
{
    private static readonly DesktopGeometry Desktop = new(-1920, 40, 1920, 1080, "left");
    private static readonly DesktopGeometry Phone = new(0, 0, 1080, 1920, "portrait");

    [Fact]
    public void WindowsClickKeepsApprovalPixelsAndMapsEveryEventToTheSelectedMonitor()
    {
        Assert.DoesNotContain("end_x", Json.Element(ChatGptAction.Tool(false)).GetProperty("parameters").Strings("required"));
        var action = ChatGptAction.Parse("""{"kind":"double_click","x":400,"y":20,"text":null,"sensitive":true}""", false, Desktop, 960, 540);
        Assert.True(action.Sensitive);
        Assert.Equal((400, 20, -1, -1), (action.X, action.Y, action.EndX, action.EndY));
        var batch = Json.Element(action.Input);
        Assert.Equal("batch", batch.Str("kind"));
        var events = batch.GetProperty("events").EnumerateArray().ToArray();
        Assert.Equal(["down", "up", "down", "up"], events.Select(e => e.Str("kind")));
        Assert.All(events, e => Assert.Equal((-1120, 80, "left"), (e.Int("x"), e.Int("y"), e.Str("layoutId"))));
    }

    [Fact]
    public void PhoneSwipeIsOneStrokeBoundToTheSharedDisplay()
    {
        Assert.Contains("end_x", Json.Element(ChatGptAction.Tool(true)).GetProperty("parameters").Strings("required"));
        var action = ChatGptAction.Parse("""{"kind":"swipe","x":260,"y":730,"end_x":260,"end_y":170,"sensitive":false}""",
            true, Phone, 540, 960);
        var touch = Json.Element(action.Input);
        Assert.Equal("touch", touch.Str("kind"));
        Assert.Equal("portrait", touch.Str("layoutId"));
        var stroke = Assert.Single(touch.GetProperty("strokes").EnumerateArray());
        Assert.Equal("[[520,1460],[520,340]]", stroke.GetProperty("points").GetRawText());
        Assert.Null(ChatGptAction.Parse("""{"kind":"wait","sensitive":false}""", true, Phone, 540, 960).Input);
    }

    [Fact]
    public void RejectsMalformedOrUnapprovedInputInsteadOfPassingItThrough()
    {
        foreach (var args in new[]
        {
            """{"kind":"home","sensitive":false}""",
            """{"kind":"key","text":"Ctrl+V","sensitive":false}""",
            """{"kind":"type","text":"first\nsecond","sensitive":false}""",
            """{"kind":"click","x":960,"y":1,"sensitive":false}""",
            """{"kind":"click","x":"1","y":1,"sensitive":false}""",
            """{"kind":"click","x":1,"y":1,"sensitive":false,"layoutId":"other"}""",
            """{"kind":"wait","sensitive":false,"sensitive":true}""",
            """{"kind":"wait"}"""
        }) Assert.Throws<ChatGptException>(() => ChatGptAction.Parse(args, false, Desktop, 960, 540));
        Assert.Throws<ChatGptException>(() => ChatGptAction.Parse(
            """{"kind":"swipe","x":1,"y":1,"end_x":1,"end_y":500,"sensitive":false}""", true, Phone, 540, 960));
    }
}
