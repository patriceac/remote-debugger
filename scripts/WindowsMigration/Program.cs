using System.Diagnostics;
using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record Approval(string Name, string Fingerprint, bool AccessGate);
internal sealed record Plan(string Issuer, string GroupId, ExecutableSnapshot Payload, Approval[] Targets);

internal static class WindowsMigration
{
    private const string TaskName = "RemoteDebugger-WindowsMigration";
    private static readonly string Root = Vault.DefaultRoot;
    private static readonly string Folder = Path.Combine(Root, "WindowsMigration");
    private static readonly string PlanPath = Path.Combine(Folder, "plan.dpapi");

    private static void Report(string state, object? targets = null)
    {
        string path = Path.Combine(Folder, "status.json");
        File.WriteAllBytes(path + ".tmp", JsonSerializer.SerializeToUtf8Bytes(
            new { time = DateTimeOffset.UtcNow, state, targets }, Json.Options));
        File.Move(path + ".tmp", path, true);
    }

    private static string Failure(Exception e) => e switch
    {
        HttpRequestException http => "relay-" + http.StatusCode,
        RemoteOperationException rpc => rpc.Code,
        _ => e.GetType().Name
    };

    internal static ExecutableSnapshot VerifyPayload(string path, string expectedHash, Version? expectedVersion = null)
    {
        using var file = File.OpenRead(path);
        var digest = Convert.ToHexString(SHA256.HashData(file));
        if (!UpdatePolicy.FixedHexEquals(digest, expectedHash)) throw new InvalidDataException("Release changed.");
        var publisher = AuthenticodeVerifier.InspectForEnrollment(Environment.ProcessPath!).SignerThumbprint;
        var signature = AuthenticodeVerifier.VerifyPinnedTrusted(path, publisher);
        var version = FileVersionInfo.GetVersionInfo(path).FileVersion;
        if (UpdatePolicy.ReleaseVersion(version) != (expectedVersion ?? typeof(WindowsMigration).Assembly.GetName().Version))
            throw new InvalidDataException("Release version mismatch.");
        return new(path, file.Length, digest, version, signature.SignerThumbprint);
    }

    private static async Task PrepareAsync(string[] args, InternetSettings settings, string self, MigrationRelay relay, CancellationToken ct)
    {
        if (args.Length != 6 || args.Skip(2).Distinct().Count() != 4) throw new ArgumentException();
        var payload = VerifyPayload(SupportPlatformPaths.ApplicationExecutable, args[1]);
        var members = await ControllerRoster.ExchangeAsync(Root, ct) ?? throw new IOException("Missing roster.");
        var devices = new FleetComputerStore(Root).Load();
        var targets = args.Skip(2).Select(name =>
        {
            var pc = devices.Single(d => d.Peer.Name == name && !d.Peer.IsAndroid);
            if (!members.TryGetValue(pc.Peer.Fingerprint, out var row) || row.Platform != "windows" || row.Fingerprint == self)
                throw new UnauthorizedAccessException("Unexpected roster entry.");
            var version = UpdatePolicy.ReleaseVersion(pc.Version);
            if (version >= new Version(0, 9, 5, 0)) throw new InvalidOperationException("Not a legacy PC.");
            return new Approval(name, row.Fingerprint, version == new Version(0, 9, 4, 0));
        }).ToArray();
        if (targets.Count(t => t.AccessGate) != 1 || targets.Select(t => t.Fingerprint).Distinct().Count() != 4)
            throw new InvalidDataException();
        if (args[0] == "--arm")
        {
            if (File.Exists(PlanPath)) throw new InvalidOperationException("Already prepared.");
            string copy = Path.Combine(Folder, "RemoteDebugger.exe");
            File.Copy(payload.Path, copy);
            payload = VerifyPayload(copy, args[1]);
            Vault.Save(PlanPath, JsonSerializer.SerializeToUtf8Bytes(new Plan(self, settings.GroupId, payload, targets), Json.Options));
            await relay.ArmAsync(targets, ct);
            ValidateTargets(await relay.ListAsync(ct), targets, true);
        }
        Report(args[0] == "--arm" ? "armed" : "checked", targets.Select(t => new { t.Name, t.AccessGate }));
    }

    private static void ValidateTargets(Target[] live, Approval[] approved, bool initial = false)
    {
        if (initial && live.Length != 4 || live.Select(t => t.Fingerprint).Distinct().Count() != live.Length ||
            live.Any(t => !approved.Any(a => a.Fingerprint == t.Fingerprint && a.AccessGate == t.AccessGate)
                          || t.Signed && t.SessionId != null))
            throw new UnauthorizedAccessException("Migration scope changed.");
    }

    private static async Task RunAsync(InternetSettings settings, string self, MigrationRelay relay, bool inspect, CancellationToken ct)
    {
        var plan = JsonSerializer.Deserialize<Plan>(Vault.Read(PlanPath), Json.Options)!;
        if (plan.Issuer != self || plan.GroupId != settings.GroupId) throw new UnauthorizedAccessException();
        var pending = await relay.ListAsync(ct);
        ValidateTargets(pending, plan.Targets);
        if (pending.Length == 0 && !inspect)
        {
            var start = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "schtasks.exe"))
            {
                UseShellExecute = false, CreateNoWindow = true,
                ArgumentList = { "/Delete", "/TN", TaskName, "/F" }
            };
            using var retire = Process.Start(start)!;
            await retire.WaitForExitAsync(ct);
            if (retire.ExitCode != 0) throw new InvalidOperationException("Task cleanup failed.");
            Report("retired");
            return;
        }
        using var release = !inspect && pending.Any(t => t.Signed || t.SessionId != null) ? File.OpenRead(plan.Payload.Path) : null;
        var payload = release == null ? plan.Payload : VerifyPayload(release.Name, plan.Payload.Sha256,
            UpdatePolicy.ReleaseVersion(plan.Payload.FileVersion));
        var results = await Task.WhenAll(pending.Select(async t =>
        {
            string name = plan.Targets.Single(a => a.Fingerprint == t.Fingerprint).Name;
            string state = t.Signed ? "signed" : t.SessionId == null ? "offline" : "registered";
            if (!inspect && (t.Signed || t.SessionId != null))
            {
                try
                {
                    if (await new MigrationUpdate(settings, relay, payload, t, Folder).RunAsync(ct)) state = "verified";
                }
                catch (Exception e) { state = "retry-" + Failure(e); }
            }
            return new { name, state };
        }));
        Report(inspect ? "inventory" : "poll", results);
    }

    public static async Task<int> Main(string[] args)
    {
        Directory.CreateDirectory(Folder);
        try
        {
            using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(SupportOperationTimeouts.ControllerSynchronizationSeconds));
            var settings = InternetSettings.Load(Root) ?? throw new UnauthorizedAccessException();
            new UpdateAdminStore(Root).RequireController();
            var self = AgentServer.StoredFingerprint(Root) ?? throw new UnauthorizedAccessException();
            var relay = new MigrationRelay(settings);
            if (args is ["--run" or "--status"])
                await RunAsync(settings, self, relay, args[0] == "--status", deadline.Token);
            else if (args.FirstOrDefault() is "--arm" or "--check")
                await PrepareAsync(args, settings, self, relay, deadline.Token);
            else return 2;
            return 0;
        }
        catch (Exception e) { Report("retry-" + Failure(e)); return 1; }
    }
}
