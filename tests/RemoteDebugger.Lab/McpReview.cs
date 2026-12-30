using System.Diagnostics;
using System.IO;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger.Lab;

internal sealed partial class LabForm
{
    private async Task McpReviewAsync(string package)
    {
        string connection = Path.Combine(output, "mcp.connection");
        async Task Probe(string mode)
        {
            var start = new ProcessStartInfo(Path.Combine(package, "RemoteDebugger.Mcp.exe"))
            {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardInput = true,
                StandardInputEncoding = new UTF8Encoding(false), StandardOutputEncoding = Encoding.UTF8
            };
            start.Environment["REMOTE_DEBUGGER_EXE"] = Path.GetFullPath(application);
            start.Environment["REMOTE_DEBUGGER_CONNECTION"] = Path.GetFullPath(connection);
            using var process = Process.Start(start) ?? throw new IOException("MCP server did not start.");
            var checks = new List<string>();
            string report = Path.Combine(output, "mcp-" + mode + ".json");
            try
            {
                await ProbeToolsAsync(process, mode == "disconnected", checks);
                process.StandardInput.Close();
                await process.WaitForExitAsync(stop.Token).WaitAsync(TimeSpan.FromSeconds(10), stop.Token);
                if (process.ExitCode != 0) throw new IOException("MCP server exited with code " + process.ExitCode);
            }
            catch (Exception ex)
            {
                await File.WriteAllTextAsync(report, Json.Text(new { passed = false, checks, error = ex.ToString() }));
                throw;
            }
            finally { if (!process.HasExited) process.Kill(entireProcessTree: true); }
            var result = new { passed = true, checks };
            await File.WriteAllTextAsync(report, Json.Text(result), stop.Token);
            Pass("mcp." + mode, "The packaged MCP stdio adapter passes " + mode + " checks against the signed Release CLI", result);
        }
        try
        {
            await Probe("disconnected");
            string root = Path.Combine(output, "mcp-agent");
            Directory.CreateDirectory(root);
            product = loopbackAgent = LaunchLoopbackProduct(true, root);
            await WaitUiAsync();
            await CliAsync(["pair", "--host", "127.0.0.1", "--data-root", root, "--connection", connection], await WaitPairingCodeAsync());
            string installed = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "RemoteDebugger", "RemoteDebugger.exe");
            bool provisioned = string.Equals(application, installed, StringComparison.OrdinalIgnoreCase);
            if (provisioned)
            {
                JsonElement maintenance = default;
                DateTimeOffset deadline = DateTimeOffset.UtcNow.AddSeconds(30);
                do
                {
                    var reply = await CliAsync(["call", "--request", "-", "--connection", connection],
                        Json.Text(new { operation = "maintenance.status", args = new { } }), requireSuccess: false);
                    if (!reply.GetProperty("ok").GetBoolean())
                        throw new IOException("Administrator maintenance status failed: " + reply.GetRawText());
                    maintenance = reply.GetProperty("data");
                    if (maintenance.GetProperty("active").GetBoolean()) break;
                    await Task.Delay(500, stop.Token);
                } while (DateTimeOffset.UtcNow < deadline);
                if (!maintenance.GetProperty("active").GetBoolean())
                    throw new IOException("Administrator maintenance did not become active: " + maintenance.GetRawText());
                Pass("mcp.admin_ready", "The installed agent opened its administrator maintenance lease", maintenance);
            }
            await Probe(provisioned ? "connected-admin" : "connected");
        }
        finally { await CleanupLoopbackProcessesAsync(); }
        await FinishAsync();
    }

    // Exercise the packaged stdio server inside the disposable lab guest.
    private async Task ProbeToolsAsync(Process process, bool disconnected, List<string> checks)
    {
        int nextId = 0;
        static void Require(bool ok, string detail) { if (!ok) throw new IOException("MCP probe failed: " + detail); }
        async Task<JsonElement> Request(string method, object parameters)
        {
            int id = ++nextId;
            await process.StandardInput.WriteLineAsync(Json.Text(new { jsonrpc = "2.0", id, method, @params = parameters }));
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(stop.Token);
            timeout.CancelAfter(TimeSpan.FromSeconds(45));
            string line = await process.StandardOutput.ReadLineAsync(timeout.Token) ?? throw new EndOfStreamException(method);
            var reply = JsonSerializer.Deserialize<JsonElement>(line);
            Require(reply.Str("jsonrpc") == "2.0" && reply.Int("id") == id && reply.TryGetProperty("result", out _), method);
            return reply.GetProperty("result");
        }
        async Task<JsonElement> Call(string name, object arguments, bool expectError = false)
        {
            var result = await Request("tools/call", new { name, arguments });
            Require(result.GetProperty("isError").GetBoolean() == expectError, name + " " + result.GetProperty("structuredContent").Str("error"));
            return result;
        }
        static JsonElement Body(JsonElement result) => result.GetProperty("structuredContent");
        const string protocolVersion = "2025-06-18";
        var hello = await Request("initialize", new { protocolVersion, capabilities = new { }, clientInfo = new { name = "remote-debugger-probe", version = "1" } });
        Require(hello.Str("protocolVersion") == protocolVersion, "initialize");
        await process.StandardInput.WriteLineAsync(Json.Text(new { jsonrpc = "2.0", method = "notifications/initialized" }));
        Require((await Request("tools/list", new { })).GetProperty("tools").GetArrayLength() == 23, "tool count");
        checks.Add("stdio_initialize_and_twenty_three_tools");
        var reports = Body(await Call("remote_reports", new { }));
        Require(reports.GetProperty("data").GetProperty("reports").ValueKind == JsonValueKind.Array, "reports");
        checks.Add("local_reports_without_remote_target");
        var status = Body(await Call("remote_status", new { }, disconnected));
        if (disconnected)
        {
            Require(status.Str("error") == "not_connected", "missing session");
            checks.Add("missing_session_fails_without_setup");
            return;
        }

        string targetId = status.Str("targetId");
        var data = status.GetProperty("data");
        var agent = data.GetProperty("status");
        Require(status.Str("machine").Length > 0 && data.GetProperty("ready").GetBoolean(), "machine readiness");
        const int timeoutSeconds = 30;
        var common = new { targetId, timeoutSeconds };
        await Call("remote_system", common);
        await Call("remote_processes", common);
        await Call("remote_process_info", new { targetId, timeoutSeconds, pid = agent.Int("processId") });
        checks.Add("confirmed_machine_diagnostics");
        var run = Body(await Call("remote_run", new { targetId, timeoutSeconds, file = "whoami.exe", arguments = new[] { "/user", "/fo", "csv", "/nh" } }));
        string identity = run.GetProperty("data").Str("stdout").Trim();
        Require(run.GetProperty("exitCode").GetInt32() == 0 && !identity.Contains("\"S-1-5-18\"", StringComparison.OrdinalIgnoreCase) &&
            identity.Split("\",\"")[0].Split('\\')[^1].Equals(agent.Str("user"), StringComparison.OrdinalIgnoreCase), "signed-in account");
        var failed = Body(await Call("remote_run", new { targetId, timeoutSeconds, file = "cmd.exe", arguments = new[] { "/d", "/c", "exit 7" } }, true));
        Require(failed.GetProperty("rpcOk").GetBoolean() && failed.Int("exitCode") == 7, "nonzero command result");
        checks.Add("signed_in_user_command_and_nonzero_exit");
        string zeros = new('0', 64);
        var changed = Body(await Call("remote_run", new { targetId = zeros + "." + zeros, timeoutSeconds, file = "whoami.exe", arguments = Array.Empty<string>() }, true));
        Require(changed.Str("error") == "target_changed", "target change");
        checks.Add("target_change_rejected");

        string source = Path.Combine(output, "source with spaces.txt"), destination = Path.Combine(output, "download with spaces.txt");
        await File.WriteAllTextAsync(source, "MCP verified transfer — é\n", stop.Token);
        const string remotePath = "deployments/mcp-probe/roundtrip.txt";
        byte[] original = await File.ReadAllBytesAsync(source, stop.Token);
        string hash = Convert.ToHexString(SHA256.HashData(original));
        var uploaded = await Call("remote_upload", new { targetId, timeoutSeconds, localPath = source, remotePath });
        var info = await Call("remote_file_info", new { targetId, timeoutSeconds, path = remotePath });
        var downloaded = await Call("remote_download", new { targetId, timeoutSeconds, localPath = destination, remotePath });
        foreach (var reply in new[] { uploaded, info, downloaded })
            Require(Body(reply).GetProperty("data").Str("sha256") == hash, "transfer SHA-256");
        Require(original.SequenceEqual(await File.ReadAllBytesAsync(destination, stop.Token)), "transfer bytes");
        checks.Add("sha256_upload_download_with_spaces_and_unicode");
        var screenshot = await Call("remote_screenshot", common);
        var image = screenshot.GetProperty("content").EnumerateArray().First(block => block.Str("type") == "image");
        byte[] bytes = image.GetProperty("data").GetBytesFromBase64();
        Require(image.Str("mimeType") == "image/jpeg" && bytes is [0xff, 0xd8, ..], "screenshot");
        await File.WriteAllBytesAsync(Path.Combine(output, "mcp-screenshot.jpg"), bytes, stop.Token);
        checks.Add("fresh_image_content");
    }
}
