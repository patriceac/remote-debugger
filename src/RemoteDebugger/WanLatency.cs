using System.Runtime.InteropServices;
using System.Text.Json;
using System.Threading.Channels;

namespace RemoteDebugger;

// Opt in before opening the viewer. Trace only timing and sequence, never pixels or input data.
internal static class WanLatency
{
    private readonly record struct Sample(string Phase, long Sequence, long Ticks, long SourceMs);
    private static readonly string Marker = Path.Combine(Vault.DefaultRoot, "wan-latency.enable");
    private static readonly Channel<Sample>? Samples = Start();
    private static volatile bool stopped;
    public static bool Enabled => Samples != null && !stopped;

    // Measure a real relay path between nearby PCs without changing saved routes.
    public static bool MeasureRelay(string fingerprint)
    {
        if (!Enabled || fingerprint.Length != 64) return false;
        try
        {
            return File.GetLastWriteTimeUtc(Marker) > DateTime.UtcNow.AddMinutes(-20) &&
                File.ReadAllText(Marker).Trim() == $"Relay {fingerprint}";
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return false; }
    }

    [DllImport("kernel32.dll")]
    private static extern void GetSystemTimePreciseAsFileTime(out long time);

    public static long Timestamp()
    {
        if (!Enabled) return 0;
        GetSystemTimePreciseAsFileTime(out long time);
        return time - DateTime.UnixEpoch.ToFileTimeUtc();
    }

    public static void Frame(string phase, long sequence, DateTimeOffset source, long ticks = 0)
    {
        if (Enabled) Samples!.Writer.TryWrite(new(phase, sequence, ticks == 0 ? Timestamp() : ticks, source.ToUnixTimeMilliseconds()));
    }

    public static void VideoSize(long sequence, bool region, int bytes)
    {
        if (Enabled) Samples!.Writer.TryWrite(new(region ? "regionBytes" : "fullBytes", sequence, Timestamp(), bytes));
    }

    public static void Input(string phase, JsonElement args)
    {
        if (!Enabled) return;
        long ticks = Timestamp();
        void Record(JsonElement item)
        {
            if (item.ValueKind != JsonValueKind.Object || !item.TryGetProperty("kind", out var kind) || kind.ValueKind != JsonValueKind.String) return;
            if (kind.ValueEquals("down")) Samples!.Writer.TryWrite(new(phase + "Down", -1, ticks, 0));
            if (kind.ValueEquals("up")) Samples!.Writer.TryWrite(new(phase + "Up", -1, ticks, 0));
        }
        if (args.ValueKind == JsonValueKind.Object && args.TryGetProperty("events", out var events) && events.ValueKind == JsonValueKind.Array)
            foreach (var item in events.EnumerateArray()) Record(item);
        else Record(args);
    }

    private static Channel<Sample>? Start()
    {
        if (!OperatingSystem.IsWindowsVersionAtLeast(6, 2) || !File.Exists(Marker)) return null;
        var channel = Channel.CreateBounded<Sample>(1024);
        _ = Task.Run(async () =>
        {
            try
            {
                var path = Path.Combine(Vault.DefaultRoot, "wan-latency.csv");
                using var output = new StreamWriter(new FileStream(path, FileMode.Append, FileAccess.Write, FileShare.ReadWrite | FileShare.Delete)) { AutoFlush = true };
                int count = 0;
                await foreach (var row in channel.Reader.ReadAllAsync())
                {
                    if (++count > 100_000 || !File.Exists(Marker)) break;
                    output.WriteLine(FormattableString.Invariant($"{row.Phase},{row.Sequence},{row.Ticks / 10000m:F4},{row.SourceMs}"));
                }
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
            finally { stopped = true; channel.Writer.TryComplete(); }
        });
        return channel;
    }
}
