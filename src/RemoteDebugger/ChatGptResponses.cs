using System.IO;
using System.Net;
using System.Net.Http;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace RemoteDebugger;

internal sealed record ChatGptReply(string Text, string? CallId, string? Arguments)
{
    public override string ToString() => nameof(ChatGptReply);
}

internal sealed class ChatGptResponses(Func<bool, CancellationToken, Task<string>> accessToken, HttpClient? http = null)
{
    private const int MaxEvent = 4 * 1024 * 1024;
    private static readonly HttpClient Client = new(new SocketsHttpHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = Timeout.InfiniteTimeSpan };
    private string? model;

    internal async Task<ChatGptReply> RespondAsync(string instructions, JsonArray history, JsonObject? tool, CancellationToken token)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(token);
        deadline.CancelAfter(TimeSpan.FromMinutes(2));
        var ct = deadline.Token;
        try
        {
            if (model == null)
            {
                using var catalog = await SendAsync("models", null, ct).ConfigureAwait(false);
                model = SelectModel(await ReadJsonAsync(catalog.Content, MaxEvent, ct));
            }
            ct.ThrowIfCancellationRequested();
            var body = new Dictionary<string, object>
            {
                ["model"] = model, ["instructions"] = instructions, ["input"] = history,
                ["stream"] = true, ["store"] = false, ["include"] = new[] { "reasoning.encrypted_content" }
            };
            string? name = null;
            if (tool != null)
            {
                if (Required(tool["type"]) != "function") throw Invalid();
                name = Required(tool["name"]);
                body["tools"] = new[] { new { type = "namespace", name = "remote",
                    description = "Interact with the currently shared device.", tools = new[] { tool } } };
                body["parallel_tool_calls"] = false;
            }
            using var response = await SendAsync("responses", JsonSerializer.SerializeToUtf8Bytes(body), ct).ConfigureAwait(false);
            var output = await CompletedAsync(response.Content, ct);
            ct.ThrowIfCancellationRequested();
            return Reply(output, history, name);
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested) { throw new OperationCanceledException(token); }
        catch (ChatGptException) { throw; }
        catch (Exception e) when (e is JsonException or InvalidOperationException or ArgumentException or FormatException)
        {
            throw Invalid();
        }
        catch (Exception) { throw new ChatGptException(ChatGptError.Unavailable); }
    }

    private static string SelectModel(JsonObject catalog)
    {
        string? fallback = null;
        foreach (var item in catalog["models"] as JsonArray ?? throw Invalid())
        {
            if (item?["visibility"]?.GetValue<string>() != "list" || item["slug"]?.GetValue<string>() is not { } slug ||
                string.IsNullOrWhiteSpace(slug)) continue;
            if (item["input_modalities"] == null) fallback ??= slug;
            else if (item["input_modalities"]!.AsArray().Any(mode => mode?.GetValue<string>() == "image")) return slug;
        }
        // Older catalogs omit modalities. Never select an explicitly text-only model.
        return fallback ?? throw new ChatGptException(ChatGptError.Unsupported);
    }

    private async Task<HttpResponseMessage> SendAsync(string endpoint, byte[]? body, CancellationToken ct)
    {
        for (int attempt = 0; ; attempt++)
        {
            ct.ThrowIfCancellationRequested();
            var bearer = await accessToken(attempt != 0, ct).ConfigureAwait(false);
            ct.ThrowIfCancellationRequested();
            if (string.IsNullOrWhiteSpace(bearer)) throw new ChatGptException(ChatGptError.SignIn);
            using var request = new HttpRequestMessage(body == null ? HttpMethod.Get : HttpMethod.Post,
                "https://api.openai.com/v1/" + endpoint);
            request.Headers.Authorization = new("Bearer", bearer);
            if (body != null)
            {
                request.Headers.Accept.ParseAdd("text/event-stream");
                request.Content = new ByteArrayContent(body);
                request.Content.Headers.ContentType = new("application/json");
            }
            var response = await (http ?? Client).SendAsync(request, HttpCompletionOption.ResponseHeadersRead, ct).ConfigureAwait(false);
            if (response.IsSuccessStatusCode) return response;
            using (response)
            {
                if (response.StatusCode == HttpStatusCode.Unauthorized && attempt == 0) continue;
                string? code = null;
                try { code = Code(await ReadJsonAsync(response.Content, 65536, ct)); }
                catch (Exception e) when (e is JsonException or ArgumentException or InvalidOperationException or ChatGptException) { }
                throw Failure(code, (int)response.StatusCode);
            }
        }
    }

    private static string? Code(JsonNode? message) =>
        (message?["error"] as JsonObject ?? message)?["code"]?.GetValue<string>();

    private static ChatGptException Failure(string? code, int status = 0) => new(code switch
    {
        "subscription_sharing_usage_limit_exceeded" or "rate_limit_exceeded" => ChatGptError.Limit,
        "subscription_sharing_user_not_eligible" or "chatpass_v2_scope_not_authorized" or
            "chatpass_v2_invalid_authorization_context" => ChatGptError.Restricted,
        "subscription_sharing_invalid_user" or "invalid_token" => ChatGptError.SignIn,
        "subscription_sharing_unsupported_capability" or "subscription_sharing_route_not_supported" or
            "model_not_found" => ChatGptError.Unsupported,
        "subscription_sharing_usage_unavailable" or "subscription_sharing_user_unavailable" => ChatGptError.Unavailable,
        _ => status switch
        {
            400 or 404 => ChatGptError.Unsupported, 401 => ChatGptError.SignIn, 403 => ChatGptError.Restricted,
            429 => ChatGptError.Limit, _ => ChatGptError.Unavailable
        }
    });

    private static ChatGptException Invalid() => new(ChatGptError.InvalidReply);
    private static string Required(JsonNode? node) =>
        node?.GetValue<string>() is { } value && !string.IsNullOrWhiteSpace(value) ? value : throw Invalid();

    private static async Task<JsonObject> ReadJsonAsync(HttpContent content, int limit, CancellationToken ct)
    {
        using var source = new LimitedStream(await content.ReadAsStreamAsync(ct), limit);
        return await JsonNode.ParseAsync(source, cancellationToken: ct) as JsonObject ?? throw Invalid();
    }

    // Bound the bytes before ReadLineAsync allocates a line, even on a chunked stream with no newline.
    private sealed class LimitedStream(Stream source, int remaining) : Stream
    {
        public override async ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken cancellationToken = default)
        {
            int count = await source.ReadAsync(buffer[..Math.Min(buffer.Length, remaining + 1)], cancellationToken);
            if ((remaining -= count) < 0) throw Invalid();
            return count;
        }
        public override bool CanRead => true;
        public override bool CanSeek => false;
        public override bool CanWrite => false;
        public override long Length => throw new NotSupportedException();
        public override long Position { get => throw new NotSupportedException(); set => throw new NotSupportedException(); }
        public override void Flush() { }
        public override int Read(byte[] buffer, int offset, int count) => throw new NotSupportedException();
        public override long Seek(long offset, SeekOrigin origin) => throw new NotSupportedException();
        public override void SetLength(long value) => throw new NotSupportedException();
        public override void Write(byte[] buffer, int offset, int count) => throw new NotSupportedException();
    }

    // A usage error can arrive after output_item.done. Only a completed response authorizes a proposal.
    private static async Task<JsonArray> CompletedAsync(HttpContent content, CancellationToken ct)
    {
        using var source = new LimitedStream(await content.ReadAsStreamAsync(ct), 4 * MaxEvent);
        using var reader = new StreamReader(source, new UTF8Encoding(true, true), false);
        var data = new StringBuilder();
        string? label = null;
        while (await reader.ReadLineAsync(ct) is { } line)
        {
            if (line.Length + data.Length > MaxEvent) throw Invalid();
            if (line.StartsWith("event:", StringComparison.Ordinal)) label = line[6..].Trim();
            if (line.StartsWith("data:", StringComparison.Ordinal)) data.Append(line.AsSpan(5)).Append('\n');
            if (line.Length != 0) continue;
            if (data.Length == 0) { label = null; continue; }
            var evt = JsonNode.Parse(data.ToString()) as JsonObject ?? throw Invalid();
            data.Clear();
            string type = Required(evt["type"]);
            if (label != null && label != type) throw Invalid();
            label = null;
            switch (type)
            {
                case "response.completed":
                    var result = evt["response"] as JsonObject ?? throw Invalid();
                    if (Required(result["status"]) != "completed" || result["error"] != null) throw Invalid();
                    return result["output"] as JsonArray ?? throw Invalid();
                case "response.incomplete":
                case "response.failed": throw Failure(Code(evt["response"]));
                case "error": throw Failure(Code(evt));
            }
        }
        throw Invalid();
    }

    private static ChatGptReply Reply(JsonArray output, JsonArray history, string? tool)
    {
        string? call = null, arguments = null;
        bool refused = false;
        var text = new StringBuilder();
        foreach (var node in output)
        {
            var item = node as JsonObject ?? throw Invalid();
            if (item["status"] != null && Required(item["status"]) != "completed") throw Invalid();
            switch (Required(item["type"]))
            {
                case "function_call":
                    if (call != null || tool == null || Required(item["name"]) != tool ||
                        Required(item["namespace"]) != "remote") throw Invalid();
                    call = Required(item["call_id"]);
                    arguments = Required(item["arguments"]);
                    if (history.Any(entry => entry?["call_id"]?.GetValue<string>() == call)) throw Invalid();
                    break;
                case "message":
                    foreach (var part in item["content"] as JsonArray ?? throw Invalid())
                    {
                        if (text.Length != 0) text.Append('\n');
                        var type = Required(part?["type"]);
                        if (type == "refusal") refused = true;
                        else if (type != "output_text") throw Invalid();
                        text.Append(part![type == "refusal" ? "refusal" : "text"]?.GetValue<string>() ?? throw Invalid());
                    }
                    break;
                case "reasoning" or "reasoning_deadline" or "current_time_reminder" or "clock_call" or "clock_call_output":
                    break;
                default: throw Invalid();
            }
        }
        string answer = text.ToString();
        if (call == null ? string.IsNullOrWhiteSpace(answer) : refused) throw Invalid();
        // With store=false the next turn needs all prior output, including encrypted reasoning and message phases.
        foreach (var item in output) history.Add(item!.DeepClone());
        return new(answer, call, arguments);
    }
}
