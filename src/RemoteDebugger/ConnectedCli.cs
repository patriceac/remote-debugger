using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal interface IConnectedRemote
{
    string ConnectionId { get; }
    bool IsAndroid { get; }
    Task<Reply> CallAsync(string operation, object args, CancellationToken ct, string id, int seconds);
    Task<JsonElement> UploadAsync(string local, string remote, CancellationToken ct);
    Task<JsonElement> DownloadAsync(string remote, string local, CancellationToken ct);
}

// Reuse the CLI's authenticated client and verified transfer implementation.
internal sealed class ConnectedRemote : IConnectedRemote
{
    private readonly RemoteClient client;
    public string ConnectionId { get; }
    public bool IsAndroid => client.Connection.IsAndroid;

    public ConnectedRemote(RemoteClient client)
    {
        this.client = client;
        ConnectionId = Safety.Hash(client.Connection.Fingerprint + "|" + client.Connection.Token);
        // The GUI owns the phone's reverse WAN listener. Use saved routes and relay here.
        if (IsAndroid) client.SavedRoutesOnly = true;
    }

    public async Task<Reply> CallAsync(string operation, object args, CancellationToken ct, string id, int seconds)
    {
        if (operation != "ui.input")
        {
            var reply = await client.CallAsync(operation, args, ct, id, seconds);
            if (operation == "session.heartbeat" && !IsAndroid && reply.Ok && RemoteClient.WindowsSessionReady(reply.Data))
                client.ObserveDesktopHeartbeat(reply.Data);
            return reply;
        }
        // Android requires ui.input.open on the same socket. It closes idle channels after 35s.
        try { return await client.SendInputAsync(args, ct, seconds); }
        finally { await client.CloseInputChannelAsync(); }
    }
    public Task<JsonElement> UploadAsync(string local, string remote, CancellationToken ct) => client.UploadAsync(local, remote, ct);
    public async Task<JsonElement> DownloadAsync(string remote, string local, CancellationToken ct)
    {
        return Json.Element(await client.DownloadAsync(remote, local, ct));
    }
}

internal sealed record ConnectedReply(string Id, bool Ok, string? TargetId, string? Machine,
    JsonElement Data, string? Error = null, string? Message = null, bool? RpcOk = null, int? ExitCode = null);

internal static class ConnectedCli
{
    internal static async Task<ConnectedReply> ExecuteAsync(JsonElement request, Func<IConnectedRemote> load, CancellationToken ct, Func<IncidentLog>? reports = null, string? localScope = null)
    {
        string id = Guid.NewGuid().ToString(), operation = "", expected = "";
        string? target = null, machine = null;
        IConnectedRemote? remote = null;
        bool dispatched = false;
        try
        {
            id = request.Str("id", id);
            if (!Guid.TryParse(id, out _)) throw new ArgumentException("id must be a UUID.");
            operation = request.Str("operation");
            expected = request.Str("targetId");
            int seconds = request.Int("timeoutSeconds", 60);
            if (seconds is < 1 or > 300) throw new ArgumentException("timeoutSeconds must be between 1 and 300.");
            var args = request.TryGetProperty("args", out var a) ? a : Json.Element(new { });
            var input = ValidateAndMapInput(operation, args);
            if (operation.StartsWith("local.", StringComparison.Ordinal))
            {
                if (localScope != null) ArgumentException.ThrowIfNullOrWhiteSpace(localScope);
                var command = new LocalCommand(id, operation, expected, args.Str("view"), args.Str("role"), args.Str("sessionId"), seconds, args.Str("deviceId"),
                    args.Str("frameId"), args.Int("x", -1), args.Int("y", -1), args.Str("key"));
                command.Validate();
                using var desktop = SingleInstance.ForCurrentSession(localScope != null, localScope);
                return await desktop.SendLocalAsync(command, ct);
            }
            if (operation == "reports")
            {
                ct.ThrowIfCancellationRequested();
                string reportId = args.Str("reportId");
                var log = reports?.Invoke() ?? new IncidentLog(Vault.DefaultRoot);
                var saved = log.Read(reportId.Length == 0 ? null : reportId);
                object result = reportId.Length > 0 ? saved : saved.Select(report => new
                    { report.Id, report.FirstSeen, report.LastSeen, report.Occurrences, report.Failure.Name, report.Failure.Context.Machine, report.Failure.Context.Version }).ToArray();
                return new(id, true, "local-reports", Environment.MachineName, Json.Element(new { reports = result, directory = log.DirectoryPath }), RpcOk: true);
            }
            if (operation != "status" && expected.Length == 0)
                throw new ArgumentException("Call remote_status first and supply its targetId.");

            // Load exactly once: a GUI session switch cannot retarget an in-flight request.
            remote = load();
            if (expected.Length > 0 && !expected.StartsWith(remote.ConnectionId + ".", StringComparison.Ordinal))
                throw new RemoteOperationException("target_changed", "The selected device changed. Call remote_status again.");
            using var budget = CancellationTokenSource.CreateLinkedTokenSource(ct);
            budget.CancelAfter(TimeSpan.FromSeconds(seconds));
            var heartbeat = await remote.CallAsync("session.heartbeat", new { }, budget.Token, Guid.NewGuid().ToString(), Math.Min(seconds, 15));
            var state = RemoteClient.Require(heartbeat);
            if (!state.TryGetProperty("session", out var session) || !session.TryGetProperty("connected", out var connected) || connected.ValueKind != JsonValueKind.True)
                throw new RemoteOperationException("not_connected", "No authenticated support session is connected.");
            bool android = remote.IsAndroid;
            if (android != (state.Str("platform") == "android"))
                throw new RemoteOperationException("invalid_reply", "The device platform does not match the saved connection.");
            if (android && (!session.TryGetProperty("ready", out var ready) || ready.ValueKind != JsonValueKind.True))
                throw new RemoteOperationException("not_connected", "The Android support session is not ready.");
            if (!android && (state.Int("processId") <= 0 || !DateTimeOffset.TryParse(session.Str("startedUtc"), out _)))
                throw new RemoteOperationException("invalid_reply", "The agent did not identify its support session.");
            // Android grants a fresh token after each screen-sharing approval, already bound in ConnectionId.
            // The Windows service can keep the same process and grant across a change of user.
            long generation = android ? 0 : state.Long("desktopGeneration");
            target = remote.ConnectionId + "." + Safety.Hash(android ? "android|" + state.Str("machine")
                : state.Int("processId") + "|" + session.Str("startedUtc") + (generation > 0 ? "|" + generation : ""));
            if (expected.Length > 0 && !Safety.Equal(target, expected))
                throw new RemoteOperationException("target_changed", "The support session changed. Call remote_status again.");

            var status = !android && (operation == "status" || state.Str("machine").Length == 0)
                ? RemoteClient.Require(await remote.CallAsync("status", new { }, budget.Token, Guid.NewGuid().ToString(), Math.Min(seconds, 15))) : state;
            machine = status.Str("machine");
            if (string.IsNullOrWhiteSpace(machine)) throw new IOException("The agent did not identify its device.");
            bool inputAllowed = android && state.TryGetProperty("inputAllowed", out var allowed) && allowed.ValueKind == JsonValueKind.True;
            bool windowsReady = !android && RemoteClient.WindowsSessionReady(state);
            if (operation == "status")
            {
                var details = android
                    ? Json.Element(new { platform = "android", status = new { machine, platform = "android" }, session, inputAllowed })
                    : Json.Element(new { platform = "windows", status, session, ready = windowsReady, binaryMatched = RemoteClient.BinaryMatched(state) });
                return new(id, true, target, machine, details, RpcOk: true);
            }
            if (input != null)
            {
                if (!android) throw new RemoteOperationException("unsupported", "Android input requires a connected phone.");
                if (!inputAllowed)
                    throw new RemoteOperationException("input_disabled", "View only. Enable Remote Debugger touch control in Android Accessibility settings.");
                var result = await remote.CallAsync("ui.input", input, budget.Token, id, seconds);
                if (result.Ok && (result.Data.ValueKind != JsonValueKind.Object || !result.Data.TryGetProperty("applied", out var applied) || applied.ValueKind != JsonValueKind.True))
                    return new(id, false, target, machine, result.Data, "input_rejected", "Check the latest screenshot, layout and focus before acting again.", RpcOk: true);
                return new(id, result.Ok, target, machine, result.Data, result.Error, result.Message, result.Ok);
            }
            if (android && operation != "screenshot")
                throw new RemoteOperationException("unsupported", "This operation is available only on Windows.");
            if (!android && !windowsReady)
                throw new RemoteOperationException("not_connected", "The Windows support session is not ready.");

            dispatched = true;
            if (operation is "upload" or "download")
            {
                var data = operation == "upload"
                    ? await remote.UploadAsync(args.Str("localPath"), args.Str("remotePath"), budget.Token)
                    : await remote.DownloadAsync(args.Str("remotePath"), args.Str("localPath"), budget.Token);
                return new(id, true, target, machine, data, RpcOk: true);
            }
            string rpc = !android && operation == "maintenance.session" &&
                state.TryGetProperty("userCommands", out var userCommands) && userCommands.ValueKind == JsonValueKind.True
                ? "command" : operation;
            var reply = await remote.CallAsync(rpc, args, budget.Token, id, seconds);
            int? exit = reply.Data.ValueKind == JsonValueKind.Object && reply.Data.TryGetProperty("exitCode", out var code) ? code.GetInt32() : null;
            bool succeeded = reply.Ok && (operation != "maintenance.session" || exit == 0);
            return new(id, succeeded, target, machine, reply.Data,
                reply.Error ?? (succeeded ? null : "command_failed"),
                reply.Message ?? (succeeded ? null : "The remote command did not exit successfully."), reply.Ok, exit);
        }
        catch (Exception ex)
        {
            if (ex is OperationCanceledException && dispatched && remote != null && operation == "maintenance.session")
            {
                try { using var cancel = new CancellationTokenSource(TimeSpan.FromSeconds(5)); await remote.CallAsync("cancel", new { id }, cancel.Token, Guid.NewGuid().ToString(), 5); }
                catch (Exception) { /* Keep the original failure and request ID for inspection. */ }
            }
            string error = ex switch
            {
                RemoteOperationException rpc => rpc.Code,
                UnauthorizedAccessException => "access_denied",
                FileNotFoundException when remote == null => "not_connected",
                OperationCanceledException => "cancelled_or_timeout",
                ArgumentException or InvalidOperationException or JsonException or FormatException => "invalid_request",
                _ => "transport_or_input"
            };
            return new(id, false, target ?? (expected.Length > 0 ? expected : null), machine, Json.Element(null), error,
                error == "not_connected" ? "No saved authenticated connection. Connect to a device in Remote Debugger first." : ex.Message);
        }
    }

    private static object? ValidateAndMapInput(string operation, JsonElement args)
    {
        if (args.ValueKind != JsonValueKind.Object) throw new ArgumentException("args must be an object.");
        string[] allowed = operation switch
        {
            "status" or "system" or "processes" or "local.status" or "local.devices" => [],
            "local.connect" => ["deviceId"],
            "local.view" => ["view"],
            "local.end_support" => ["role", "sessionId"],
            "local.viewer_frame" => ["sessionId"],
            "local.viewer_click" => ["sessionId", "frameId", "x", "y"],
            "local.viewer_key" => ["sessionId", "frameId", "key"],
            "reports" => ["reportId"],
            "process.info" => ["pid"],
            "file.info" => ["path"],
            "screenshot" => ["monitor", "maxWidth", "quality"],
            "android.touch" => ["layoutId", "strokes"],
            "android.text" => ["text"],
            "android.key" => ["key"],
            "maintenance.session" => ["file", "arguments"],
            "upload" or "download" => ["localPath", "remotePath"],
            _ => throw new ArgumentException("This operation is not exposed by the connected-session interface.")
        };
        if (args.EnumerateObject().Any(p => !allowed.Contains(p.Name)) || args.EnumerateObject().Count() > allowed.Length)
            throw new ArgumentException("Unexpected operation argument.");
        void Text(string key) { if (string.IsNullOrWhiteSpace(args.Str(key)) || args.Str(key).Contains('\0')) throw new ArgumentException(key + " must be nonempty text without NUL."); }
        if (operation == "process.info" && args.Int("pid") <= 0) throw new ArgumentException("pid must be positive.");
        if (operation == "file.info") Text("path");
        if (operation == "maintenance.session")
        {
            Text("file");
            if (!args.TryGetProperty("arguments", out var list) || list.ValueKind != JsonValueKind.Array || list.GetArrayLength() > 128 ||
                list.EnumerateArray().Any(v => v.ValueKind != JsonValueKind.String || v.GetString()!.Contains('\0')))
                throw new ArgumentException("arguments must be an array of at most 128 strings without NUL.");
        }
        if (operation is "upload" or "download")
        {
            Text("localPath"); Text("remotePath");
            if (!Path.IsPathFullyQualified(args.Str("localPath"))) throw new ArgumentException("localPath must be an absolute path on the controlling device.");
        }
        if (operation == "screenshot" && (args.Int("monitor") < -1 || args.Int("maxWidth", 1920) is < 320 or > 3840 || args.Int("quality", 80) is < 1 or > 100))
            throw new ArgumentException("Invalid screenshot monitor, width or quality.");
        if (operation == "android.text")
        {
            string text = args.Str("text");
            if (text.Length is < 1 or > 8192 || text.Contains('\0')) throw new ArgumentException("Invalid Android text.");
            return new { kind = "text", text };
        }
        if (operation == "android.key")
        {
            string key = args.Str("key");
            if (key is "back" or "home" or "overview" or "notifications" or "quick_settings")
                return new { kind = "system", action = key };
            int virtualKey = key switch
            {
                "backspace" => 8, "tab" => 9, "enter" => 13, "delete" => 46,
                "left" => 37, "up" => 38, "right" => 39, "down" => 40,
                _ => throw new ArgumentException("Unsupported Android key.")
            };
            return new { kind = "batch", events = new[] { new { kind = "keyDown", virtualKey }, new { kind = "keyUp", virtualKey } } };
        }
        if (operation == "android.touch")
        {
            string layoutId = args.Str("layoutId");
            if (!Guid.TryParseExact(layoutId, "D", out _) || !args.TryGetProperty("strokes", out var strokes) ||
                strokes.GetArrayLength() is < 1 or > 10) throw new ArgumentException("Invalid Android layout or stroke count.");
            foreach (var stroke in strokes.EnumerateArray())
            {
                if (stroke.EnumerateObject().Any(p => p.Name is not ("start" or "duration" or "points")) ||
                    stroke.Int("start", -1) is < 0 or > 1000 || stroke.Int("duration") is < 1 or > 1000 ||
                    !stroke.TryGetProperty("points", out var points) || points.GetArrayLength() is < 1 or > 128 ||
                    points.EnumerateArray().Any(p => p.GetArrayLength() != 2 || !p[0].TryGetInt32(out int x) || x < 0 || !p[1].TryGetInt32(out int y) || y < 0))
                    throw new ArgumentException("Invalid Android gesture.");
            }
            return new { kind = "touch", layoutId, strokes };
        }
        return null;
    }
}
