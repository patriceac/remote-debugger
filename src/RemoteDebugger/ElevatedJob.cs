namespace RemoteDebugger;

public static class ElevatedJob
{
    public static Task<int> ExecuteAsync(string path)
    {
        _ = path;
        // Old per-operation elevation jobs are intentionally unsupported. The
        // only UAC entry point is the explicit one-time service provisioner.
        return Task.FromResult(3);
    }
}
