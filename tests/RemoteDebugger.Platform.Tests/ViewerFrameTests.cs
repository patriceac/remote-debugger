using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class ViewerFrameTests
{
    private static readonly DesktopGeometry Desktop = new(-1920, 0, 1920, 1080, "primary");
    private static readonly LocalCommand Click = new(Guid.NewGuid().ToString(), "local.viewer_click",
        "local-" + Guid.NewGuid().ToString("N"), "", "", Safety.Hash("session"), 5,
        FrameId: Guid.NewGuid().ToString("N"), X: 480, Y: 270);
    private static ViewerFrame Frame() => new(Click.FrameId, Click.SessionId, 4, false, Desktop, 960, 540, 500);

    [Fact]
    public void OneClickMapsTheDisplayedImageAndCannotBeReplayed()
    {
        ViewerFrame? last = Frame();
        Click.Validate();
        var input = Json.Element(ViewerFrame.Consume(ref last, Click, 4, false, Desktop, 600)).GetProperty("events");
        Assert.True(Operations.IsStationaryClick(input[0], input[1]));
        Assert.Equal(-960, input[0].Int("x"));
        Assert.Equal(540, input[0].Int("y"));
        Assert.Throws<RemoteOperationException>(() => ViewerFrame.Consume(ref last, Click, 4, false, Desktop, 601));
    }

    [Fact]
    public void NumericViewerKeySendsOneLiteralDigitWithSignInFocusGuard()
    {
        ViewerFrame? last = Frame() with { SignedOut = true };
        var key = Click with { Operation = "local.viewer_key", Key = "1", X = -1, Y = -1 };
        key.Validate();
        var input = Json.Element(ViewerFrame.Consume(ref last, key, 4, true, Desktop, 600));
        Assert.Equal("text", input.Str("kind"));
        Assert.Equal("1", input.Str("text"));
        Assert.True(input.GetProperty("viewerLogon").GetBoolean());
        Assert.Null(last);
    }

    [Fact]
    public void ViewerRefusesStaleOrRetargetedActionsAndUnlistedKeys()
    {
        foreach (var old in new[] { Frame() with { Session = "old" }, Frame() with { Generation = 3 },
            Frame() with { SignedOut = true }, Frame() with { Geometry = Desktop with { LayoutId = "other" } },
            Frame() with { Taken = 499 }, Frame() with { Id = "other" } })
        {
            ViewerFrame? last = old;
            Assert.Throws<RemoteOperationException>(() => ViewerFrame.Consume(ref last, Click, 4, false, Desktop, 20500));
            Assert.Null(last);
        }
        var key = Click with { Operation = "local.viewer_key", Key = "space", X = -1, Y = -1 };
        key.Validate();
        Assert.Throws<ArgumentException>(() => (key with { Key = "Ctrl+Alt+Del" }).Validate());
        Assert.Throws<ArgumentException>(() => (key with { Key = "12" }).Validate());
        ViewerFrame? remaining = Frame() with { SignedOut = true };
        var first = Json.Element(ViewerFrame.Consume(ref remaining, key, 4, true, Desktop, 600)).GetProperty("events")[0];
        Assert.True(first.GetProperty("viewerLogon").GetBoolean());
    }
}
