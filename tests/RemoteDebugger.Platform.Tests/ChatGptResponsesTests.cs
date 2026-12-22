using System.Net;
using System.Text.Json.Nodes;
using RemoteDebugger;
using Xunit;

public sealed class ChatGptResponsesTests
{
    private const string Models = """
        {"models":[{"slug":"hidden","visibility":"hide","input_modalities":["image"]},
                   {"slug":"text","visibility":"list","input_modalities":["text"]},
                   {"slug":"vision","visibility":"list","input_modalities":["image","text"]}]}
        """;
    private const string Call = """
        {"type":"function_call","namespace":"remote","name":"remote_action","call_id":"c1","arguments":"{}"}
        """;
    private const string Message = """
        {"type":"message","phase":"commentary","content":[{"type":"output_text","text":"Done"}]}
        """;
    private static JsonObject Tool => new() { ["type"] = "function", ["name"] = "remote_action" };
    private static string Completed(string items) => "event: response.completed\r\ndata: {\"type\":\"response.completed\",\r\n" +
        "data: \"response\":{\"status\":\"completed\",\"output\":[" + items + "]}}\r\n\r\n";

    [Fact]
    public async Task PlanSelectsVisionAndReplaysCompleteStatelessHistory()
    {
        var handler = new FakeApi((200, Models), (200, Completed(
            "{\"type\":\"reasoning\",\"encrypted_content\":\"opaque\"}," + Message + "," + Call)), (200, Completed(Message)));
        using var http = new HttpClient(handler);
        var api = new ChatGptResponses(Token, http);
        var history = new JsonArray(new JsonObject { ["role"] = "user", ["content"] = "Help" });
        var tool = Tool;
        var call = await api.RespondAsync("guide", history, tool, default);
        Assert.Equal(new ChatGptReply("Done", "c1", "{}"), call);
        history.Add(new JsonObject { ["type"] = "function_call_output", ["call_id"] = call.CallId, ["output"] = "OK" });
        Assert.Equal(new ChatGptReply("Done", null, null), await api.RespondAsync("guide", history, tool, default));
        Assert.Equal(new[] { "GET /v1/models", "POST /v1/responses", "POST /v1/responses" }, handler.Requests);
        var body = handler.Bodies[1];
        Assert.Equal("vision", (string?)body["model"]);
        Assert.True((bool)body["stream"]!);
        Assert.False((bool)body["store"]!);
        Assert.False((bool)body["parallel_tool_calls"]!);
        Assert.Equal("reasoning.encrypted_content", (string?)body["include"]![0]);
        Assert.Equal("remote", (string?)body["tools"]![0]!["name"]);
        Assert.Equal("remote_action", (string?)body["tools"]![0]!["tools"]![0]!["name"]);
        Assert.Equal("opaque", (string?)body["input"]![1]!["encrypted_content"]);
        Assert.Equal("commentary", (string?)body["input"]![2]!["phase"]);
        Assert.Equal("c1", (string?)body["input"]![3]!["call_id"]);
    }

    [Fact]
    public async Task OnlyOneFreshMatchingCompletedCallMayReachTheController()
    {
        string partial = "data: {\"type\":\"response.output_item.done\",\"item\":" + Call + "}\n\n";
        foreach (var stream in new[] { partial, Completed(Call).TrimEnd(), Completed(Call + "," + Call),
            Completed(Call.Replace("remote_action", "other")), Completed(Call.Replace("\"remote\"", "\"wrong\"")),
            Completed(Call.Replace("c1", "used")), Completed(Call).Replace("\"status\":\"completed\"", "\"status\":\"incomplete\""),
            Completed(Message.Replace("output_text", "refusal").Replace("\"text\"", "\"refusal\"") + "," + Call),
            "data: " + new string('x', 4 * 1024 * 1024) + "\n\n" })
        {
            using var http = new HttpClient(new FakeApi((200, Models), (200, stream)));
            var history = new JsonArray(new JsonObject { ["call_id"] = "used" });
            var e = await Assert.ThrowsAsync<ChatGptException>(() =>
                new ChatGptResponses(Token, http).RespondAsync("guide", history, Tool, default));
            Assert.Equal(ChatGptError.InvalidReply, e.Reason);
            Assert.Single(history);
        }
    }

    [Fact]
    public async Task LateLimitDiscardsPartialActionAndPrivateErrorText()
    {
        string stream = "data: {\"type\":\"response.output_item.done\",\"item\":" + Call + "}\n\n" +
            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"private\"," +
            "\"code\":\"subscription_sharing_usage_limit_exceeded\"}}}\n\n";
        using var http = new HttpClient(new FakeApi((200, Models), (200, stream)));
        var history = new JsonArray();
        var e = await Assert.ThrowsAsync<ChatGptException>(() =>
            new ChatGptResponses(Token, http).RespondAsync("guide", history, Tool, default));
        Assert.Equal(ChatGptError.Limit, e.Reason);
        Assert.DoesNotContain("private", e.ToString());
        Assert.Empty(history);
    }

    [Fact]
    public async Task AuthenticationRetriesOnceAndCancellationStopsBeforeNetwork()
    {
        var handler = new FakeApi((200, Models), (401, ""), (401, "{\"detail\":\"private\"}"));
        using var http = new HttpClient(handler);
        var api = new ChatGptResponses(Token, http);
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() =>
            api.RespondAsync("guide", new(), null, new CancellationToken(true)));
        var e = await Assert.ThrowsAsync<ChatGptException>(() => api.RespondAsync("guide", new(), null, default));
        Assert.Equal(ChatGptError.SignIn, e.Reason);
        Assert.Equal(new[] { "Bearer old", "Bearer old", "Bearer fresh" }, handler.Authorization);
        Assert.False(handler.Bodies[0].ContainsKey("tools"));
        Assert.True(JsonNode.DeepEquals(handler.Bodies[0], handler.Bodies[1]));
    }

    private static Task<string> Token(bool refresh, CancellationToken _) => Task.FromResult(refresh ? "fresh" : "old");

    private sealed class FakeApi(params (int Status, string Body)[] results) : HttpMessageHandler
    {
        internal readonly List<string> Requests = [], Authorization = [];
        internal readonly List<JsonObject> Bodies = [];

        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            var (status, body) = results[Requests.Count];
            Assert.Equal("https://api.openai.com", request.RequestUri!.GetLeftPart(UriPartial.Authority));
            Requests.Add(request.Method + " " + request.RequestUri.AbsolutePath);
            Authorization.Add(request.Headers.Authorization!.ToString());
            if (request.Content != null) Bodies.Add(JsonNode.Parse(await request.Content.ReadAsStringAsync(ct))!.AsObject());
            return new((HttpStatusCode)status) { Content = new StringContent(body) };
        }
    }
}
