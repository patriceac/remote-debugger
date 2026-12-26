using System.Collections.Concurrent;
using System.Diagnostics;
using System.IO.Pipes;
using RemoteDebugger.Core;

namespace RemoteDebugger;

// One instance per approved desktop. The helper is always the non-elevated interactive user.
internal sealed class ConsoleUserOperations(string root, Func<bool> authorized, NamedPipeClientStream? adminPipe = null) : IDisposable
{
    private readonly bool hasAdminPipe = adminPipe != null;
    private readonly Lazy<Operations> operations = new(() =>
    {
        var tools = new Operations(root);
        if (adminPipe != null) tools.Maintenance.AttachSharedBroker(adminPipe);
        return tools;
    });
    private readonly ConcurrentDictionary<string, CancellationTokenSource> running = new();
    private readonly ConcurrentDictionary<string, (string Signature, Lazy<Task<Reply>> Job)> requests = new();

    internal async Task ServeAsync(Stream pipe, Request request, CancellationToken ct)
    {
        string id = request.Id, op = request.Operation;
        Reply reply;
        if (!Guid.TryParse(id, out _)) reply = Reply.Failure(id, "invalid_id", "Request id must be a UUID.");
        else if (!AgentServer.IsDesktopTool(op, hasAdminPipe) || !authorized())
            reply = Reply.Failure(id, "access_denied", "This operation is unavailable on the active desktop.");
        else if (op == "cancel")
        {
            if (running.TryGetValue(request.Args.Str("id"), out var job))
                try { job.Cancel(); } catch (ObjectDisposedException) { }
            reply = Reply.Success(id, new { cancellationRequested = true });
        }
        else if (op is "command" or "maintenance.session" or "maintenance.elevated" or "start" or "stop" or "restart" or
            "upload.commit" or "upload.abort" or "shell.positionDesktop" or "files.createDirectories")
        {
            if (requests.Count >= 2048 && !requests.ContainsKey(id))
                reply = Reply.Failure(id, "session_limit", "Start a new support session to clear the retry cache.");
            else
            {
                string signature = Safety.Hash(op + request.Args.GetRawText());
                var entry = requests.GetOrAdd(id, _ => (signature, new Lazy<Task<Reply>>(() => ExecuteAsync(request, null, ct))));
                reply = entry.Signature == signature ? await entry.Job.Value :
                    Reply.Failure(id, "id_conflict", "Request id already used with different arguments.");
            }
        }
        else
        {
            bool transfer = op is "file.upload" or "file.download";
            reply = await ExecuteAsync(request, transfer ? pipe : null, ct);
            if (transfer && reply.Ok) return; // TransferAsync owns the replies and the byte stream.
        }
        await Wire.WriteAsync(pipe, reply, ct);
    }

    private async Task<Reply> ExecuteAsync(Request request, Stream? transfer, CancellationToken ct)
    {
        string id = request.Id, op = request.Operation;
        using var job = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var timeout = TimeSpan.FromSeconds(Math.Clamp(request.TimeoutSeconds, 1, 300));
        job.CancelAfter(timeout);
        if (!running.TryAdd(id, job)) return Reply.Failure(id, "id_conflict", "Request already running.");
        DateTimeOffset start = DateTimeOffset.UtcNow;
        Reply reply;
        try
        {
            job.Token.ThrowIfCancellationRequested();
            var tools = operations.Value;
            if (!authorized()) throw new UnauthorizedAccessException();
            if (transfer != null)
            {
                await tools.TransferAsync(transfer, request, () => job.CancelAfter(timeout), job.Token);
                return Reply.Success(id, null);
            }
            reply = Reply.Success(id, await tools.ExecuteAsync(op, request.Args, job.Token));
        }
        catch (OperationCanceledException) { reply = Reply.Failure(id, "cancelled_or_timeout", "Operation cancelled or its deadline expired."); }
        catch (UnauthorizedAccessException) { reply = Reply.Failure(id, "permission_denied", "Windows denied access."); }
        catch (Exception ex) { reply = Reply.Failure(id, "operation_failed", ex.Message); }
        finally { running.TryRemove(id, out _); }
        if (operations.IsValueCreated && op is not ("upload.chunk" or "file.read"))
        {
            try { operations.Value.Record(id, op, start, reply.Ok, reply.Error, reply.Data); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
            { Trace.WriteLine("Could not save user support history: " + ex.GetType().Name); }
        }
        return reply;
    }

    public void Dispose()
    {
        if (!operations.IsValueCreated) return;
        operations.Value.Maintenance.Dispose();
        operations.Value.Resources.Dispose();
    }
}
