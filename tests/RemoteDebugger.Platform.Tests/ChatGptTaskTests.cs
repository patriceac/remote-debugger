using System.Drawing;
using System.Net;
using System.Text.Json.Nodes;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class ChatGptTaskTests
{
    [Fact]
    public async Task AutoIsDefaultForOrdinaryNavigationAndSavedChoicesTakePrecedence()
    {
        var root = Directory.CreateTempSubdirectory("rd-chat-");
        try
        {
            var mode = ChatGptSettings.Load(root.FullName);
            Assert.Equal(ChatGptMode.Auto, mode);
            foreach (var choice in Enum.GetValues<ChatGptMode>())
            {
                ChatGptSettings.Save(root.FullName, choice);
                Assert.Equal(choice, ChatGptSettings.Load(root.FullName));
            }
            using var http = new HttpClient(new FakeApi(sensitive: false));
            int sends = 0;
            var task = new ChatGptTask(new ChatGptResponses(Token, http), false, mode, () => Snapshot(false),
                (_, _) => { sends++; return Task.FromResult(true); }, _ => Task.CompletedTask,
                step => Assert.Null(step.Approve));
            Assert.Equal("Done", await task.RunAsync("Open settings", new(), default));
            Assert.Equal(2, sends);
        }
        finally { root.Delete(recursive: true); }
    }

    [Fact]
    public async Task SensitiveAutoActionRequiresNewApprovalWhenOnlyTheTargetChanges()
    {
        var api = new FakeApi();
        using var http = new HttpClient(api);
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(10));
        Action? stale = null;
        List<int> clicks = [];
        int observations = 0;
        var previous = new JsonArray(new JsonObject { ["role"] = "user", ["content"] = "Previous question" });
        var task = new ChatGptTask(new ChatGptResponses(Token, http), false, ChatGptMode.Auto,
            () => Snapshot(stale != null),
            (action, _) => { clicks.Add(action.X); return Task.FromResult(true); },
            _ => { observations++; return Task.CompletedTask; },
            step =>
            {
                if (step.Approve == null) return;
                if (stale == null) { stale = step.Approve; return; }
                stale();
                step.Approve();
                step.Approve();
            });

        Assert.Equal("Done", await task.RunAsync("Open settings", previous, timeout.Token));
        Assert.Equal(90, Assert.Single(clicks));
        Assert.Equal(1, observations);
        Assert.Single(previous);
        Assert.Equal(3, api.Turns.Count);
        Assert.Contains("Not sent", api.Turns[1].ToJsonString());
        var final = api.Turns[2];
        Assert.Contains("Open settings", final.ToJsonString());
        Assert.Single(final, item => item?["content"] is JsonArray parts && parts.Count == 2);
    }

    [Fact]
    public async Task UnconfirmedInputNeverGetsReplayed()
    {
        var api = new FakeApi();
        using var http = new HttpClient(api);
        int sends = 0;
        var task = new ChatGptTask(new ChatGptResponses(Token, http), false, ChatGptMode.Ask, () => Snapshot(false),
            (_, _) => { sends++; return Task.FromResult(false); }, _ => Task.CompletedTask, step => step.Approve?.Invoke());
        var error = await Assert.ThrowsAsync<ChatGptException>(() => task.RunAsync("Open settings", new(), default));
        Assert.Equal(ChatGptError.Unconfirmed, error.Reason);
        Assert.Equal(1, sends);
        Assert.Single(api.Turns);
    }

    private static ChatGptFrame Snapshot(bool changed)
    {
        var bitmap = new Bitmap(240, 150);
        using var g = Graphics.FromImage(bitmap);
        if (changed) g.FillRectangle(Brushes.White, 32, 32, 16, 16);
        return new(bitmap, new(0, 0, 240, 150, "screen"));
    }

    private static Task<string> Token(bool refresh, CancellationToken token) => Task.FromResult("offline");

    private sealed class FakeApi(bool sensitive = true) : HttpMessageHandler
    {
        internal readonly List<JsonArray> Turns = [];

        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken token)
        {
            if (request.Method == HttpMethod.Get)
                return new(HttpStatusCode.OK) { Content = new StringContent("""{"models":[{"slug":"vision","visibility":"list","input_modalities":["image"]}]}""") };
            var body = JsonNode.Parse(await request.Content!.ReadAsStringAsync(token))!;
            Turns.Add(body["input"]!.AsArray());
            object item = Turns.Count <= 2 ? new
            {
                type = "function_call", @namespace = "remote", name = "remote_action", call_id = "step" + Turns.Count,
                arguments = Json.Text(new { kind = "click", x = Turns.Count == 1 ? 40 : 90, y = 40, sensitive })
            } : new { type = "message", content = new[] { new { type = "output_text", text = "Done" } } };
            var data = Json.Text(new { type = "response.completed", response = new { status = "completed", output = new[] { item } } });
            return new(HttpStatusCode.OK) { Content = new StringContent("data: " + data + "\n\n") };
        }
    }
}
