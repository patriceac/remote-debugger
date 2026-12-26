using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class ConsoleUserOperationsTests
{
    [Fact]
    public async Task OrdinaryShareCannotRunAdministratorOrMachineOperations()
    {
        using var tools = new ConsoleUserOperations("", () => true);
        foreach (var op in new[] { "maintenance.session", "maintenance.elevated", "maintenance.repairRD",
            "screen.lock", "ui.input", "power.issue", "update.begin", "clipboard.read" })
        {
            Assert.False(ConsoleShare.IsUserOperation(op));
            Assert.Equal("access_denied", (await Call(tools, new(Guid.NewGuid().ToString(), "", op, Json.Element(new { })))).Error);
        }
    }

    [Fact]
    public async Task CommandUsesDesktopIdentityOnceAndChecksApprovalEvenOnReplay()
    {
        var root = Directory.CreateTempSubdirectory("rd-console-");
        try
        {
            bool allowed = true;
            using var tools = new ConsoleUserOperations(root.FullName, () => allowed);
            using var user = System.Security.Principal.WindowsIdentity.GetCurrent();
            var request = new Request(Guid.NewGuid().ToString(), "", "command", Json.Element(new
                { file = Path.Combine(Environment.SystemDirectory, "whoami.exe"), arguments = new[] { "/user", "/fo", "csv", "/nh" } }));
            var reply = await Call(tools, request);
            Assert.True(reply.Ok, reply.Message);
            Assert.Equal(0, reply.Data.Int("exitCode", -1));
            Assert.Contains(user.User!.Value, reply.Data.Str("stdout"));
            Assert.Equal(reply.Data.Int("pid"), (await Call(tools, request)).Data.Int("pid"));
            Assert.Single(File.ReadLines(Path.Combine(root.FullName, "history.jsonl")));
            Assert.Equal("id_conflict", (await Call(tools, request with { Operation = "upload.abort" })).Error);
            allowed = false;
            Assert.Equal("access_denied", (await Call(tools, request)).Error);
        }
        finally { root.Delete(true); }
    }

    private static async Task<Reply> Call(ConsoleUserOperations tools, Request request)
    {
        using var pipe = new MemoryStream();
        await tools.ServeAsync(pipe, request, CancellationToken.None);
        pipe.Position = 0;
        return await Wire.ReadAsync<Reply>(pipe, CancellationToken.None);
    }
}
