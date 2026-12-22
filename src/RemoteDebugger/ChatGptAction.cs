using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// Keep approval coordinates in screenshot pixels. Only the input payload uses remote coordinates.
internal sealed record ChatGptAction(string Kind, object? Input, string Text, int X, int Y, int EndX, int EndY, bool Sensitive)
{
    private static readonly string[] Windows = ["click", "double_click", "right_click", "scroll_up", "scroll_down", "key", "type", "wait"];
    private static readonly string[] Android = ["tap", "long_press", "swipe", "back", "home", "overview", "type", "wait"];
    private static readonly Dictionary<string, int> Keys = new()
    {
        ["Enter"] = 13, ["Tab"] = 9, ["Escape"] = 27, ["Backspace"] = 8,
        ["ArrowLeft"] = 37, ["ArrowUp"] = 38, ["ArrowRight"] = 39, ["ArrowDown"] = 40
    };

    internal static JsonObject Tool(bool phone)
    {
        var pixel = new { type = new[] { "integer", "null" }, minimum = 0 };
        var fields = new Dictionary<string, object>
        {
            ["kind"] = new { type = "string", @enum = phone ? Android : Windows },
            ["sensitive"] = new
            {
                type = "boolean",
                description = "True if this step sends, posts, shares private data, makes a purchase or payment, deletes data, " +
                    "installs software, or changes accounts, permissions or security. False for ordinary taps, swipes, " +
                    "navigation, searches, draft text and keys that do not commit such an action."
            },
            ["x"] = pixel, ["y"] = pixel
        };
        if (phone) fields["end_x"] = fields["end_y"] = pixel;
        fields["text"] = new
        {
            type = new[] { "string", "null" },
            description = "For type, literal single-line text up to 512 characters." +
                (phone ? "" : $" For key, one of {string.Join(", ", Keys.Keys)}.")
        };
        return JsonSerializer.SerializeToNode(new
        {
            type = "function", name = "remote_action", strict = true,
            description = "Request one action. Use x,y in pixels of the latest screenshot, origin top left, starting at 0." +
                (phone ? " For swipe supply end_x,end_y and start away from system edges." : "") +
                " Use wait to briefly wait for a fresh screenshot. Set unused fields to null.",
            parameters = new { type = "object", properties = fields, required = fields.Keys, additionalProperties = false }
        }, Json.Options)!.AsObject();
    }

    internal static ChatGptAction Parse(string arguments, bool phone, DesktopGeometry geometry, int imageWidth, int imageHeight)
    {
        if (arguments is null or { Length: > 4096 } || imageWidth <= 0 || imageHeight <= 0 ||
            geometry == null || string.IsNullOrWhiteSpace(geometry.LayoutId) || geometry.Width <= 0 || geometry.Height <= 0 ||
            (long)geometry.X + geometry.Width - 1 > int.MaxValue || (long)geometry.Y + geometry.Height - 1 > int.MaxValue ||
            phone && (geometry.X != 0 || geometry.Y != 0)) throw Invalid();
        try
        {
            using var document = JsonDocument.Parse(arguments, new JsonDocumentOptions { MaxDepth = 1 });
            var args = new Dictionary<string, JsonElement>();
            foreach (var field in document.RootElement.EnumerateObject())
            {
                bool allowed = field.Name is "kind" or "sensitive" or "text" or "x" or "y" || phone && field.Name is ("end_x" or "end_y");
                if (!allowed || !args.TryAdd(field.Name, field.Value)) throw Invalid();
            }
            JsonElement Take(string name) => args.Remove(name, out var value) ? value : throw Invalid();
            int Coordinate(string name, int size) =>
                Take(name).TryGetInt32(out int value) && value >= 0 && value < size ? value : throw Invalid();
            int RemoteX(int pixel) => geometry.X + (int)((long)pixel * geometry.Width / imageWidth);
            int RemoteY(int pixel) => geometry.Y + (int)((long)pixel * geometry.Height / imageHeight);

            var kind = Take("kind").GetString() ?? throw Invalid();
            if (!(phone ? Android : Windows).Contains(kind)) throw Invalid();
            bool sensitive = Take("sensitive").GetBoolean();
            int x = -1, y = -1, endX = -1, endY = -1;
            string text = "";
            object? input;
            switch (kind)
            {
                case "wait": input = null; break;
                case "back" or "home" or "overview": input = new { kind = "system", action = kind }; break;
                case "key":
                    text = Take("text").GetString() ?? throw Invalid();
                    if (!Keys.TryGetValue(text, out int virtualKey)) throw Invalid();
                    input = Batch(new { kind = "keyDown", virtualKey }, new { kind = "keyUp", virtualKey });
                    break;
                case "type":
                    text = Take("text").GetString() ?? throw Invalid();
                    if (text.Length is < 1 or > 512 || text.EnumerateRunes().Any(r => Rune.GetUnicodeCategory(r) is
                        UnicodeCategory.Control or UnicodeCategory.Format or UnicodeCategory.LineSeparator or UnicodeCategory.ParagraphSeparator))
                        throw Invalid();
                    var literal = new { kind = "text", text };
                    input = phone ? literal : Batch(literal);
                    break;
                default:
                    x = Coordinate("x", imageWidth);
                    y = Coordinate("y", imageHeight);
                    int px = RemoteX(x), py = RemoteY(y);
                    if (!phone) { input = Mouse(kind, geometry.LayoutId, px, py); break; }
                    int[][] points = [[px, py]];
                    int duration = kind == "long_press" ? 600 : 60;
                    if (kind == "swipe")
                    {
                        endX = Coordinate("end_x", imageWidth);
                        endY = Coordinate("end_y", imageHeight);
                        int ex = RemoteX(endX), ey = RemoteY(endY);
                        if (px == ex && py == ey || SystemSwipe(px, py, ex - px, ey - py, geometry.Width, geometry.Height)) throw Invalid();
                        points = [[px, py], [ex, ey]];
                        duration = 320;
                    }
                    input = new { kind = "touch", layoutId = geometry.LayoutId, strokes = new[] { new { start = 0, duration, points } } };
                    break;
            }
            if (args.Values.Any(value => value.ValueKind != JsonValueKind.Null)) throw Invalid();
            return new(kind, input, text, x, y, endX, endY, sensitive);
        }
        catch (Exception e) when (e is JsonException or InvalidOperationException or ArgumentException or FormatException)
        {
            throw Invalid();
        }
    }

    // Mirror PhoneGestures.edgeAction. A swipe must never turn into an implicit system command.
    private static bool SystemSwipe(int x, int y, int dx, int dy, int width, int height)
    {
        int edgeX = Math.Max(12, width / 28), edgeY = Math.Max(12, height / 35);
        return y <= edgeY && dy > height / 11 && dy > Math.Abs(dx) ||
            y >= height - edgeY && -dy > height / 12 && -dy > Math.Abs(dx) ||
            Math.Abs(dx) > Math.Abs(dy) && (x <= edgeX && dx > width / 12 || x >= width - edgeX && -dx > width / 12);
    }

    private static object Mouse(string action, string layoutId, int x, int y)
    {
        if (action is "scroll_up" or "scroll_down")
            return Batch(new { kind = "wheel", x, y, layoutId, delta = action == "scroll_up" ? 360 : -360 });
        string button = action == "right_click" ? "right" : "left";
        var down = new { kind = "down", x, y, layoutId, button };
        var up = new { kind = "up", x, y, layoutId, button };
        return action == "double_click" ? Batch(down, up, down, up) : Batch(down, up);
    }

    // Windows batches always return an explicit "applied" acknowledgement, including text and wheel events.
    private static object Batch(params object[] events) => new { kind = "batch", events };
    private static ChatGptException Invalid() => new(ChatGptError.InvalidReply);
}
