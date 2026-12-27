using System.Diagnostics;
using Xunit;

namespace RemoteDebugger.Updater.Tests;

public sealed class ReleaseRepairTests : IDisposable
{
    private readonly string root = Directory.CreateTempSubdirectory("rd-repair-").FullName;

    [Fact]
    public void RepairMayRepeatIdenticalBytesOrAdvanceButCannotSubstituteOrDowngrade()
    {
        string hash = new('A', 64), other = new('B', 64);
        ReleaseInstaller.RequireForwardOrSame("0.11.0", hash, "0.11.0.0", hash);
        ReleaseInstaller.RequireForwardOrSame("0.11.1", other, "0.11.0", hash);
        Assert.Throws<InvalidDataException>(() => ReleaseInstaller.RequireForwardOrSame("0.11.0", other, "0.11.0", hash));
        Assert.Throws<InvalidDataException>(() => ReleaseInstaller.RequireForwardOrSame("0.10.1", other, "0.11.0", hash));
    }

    [Fact]
    public void InPlaceRepairPreservesOnlyThePriorPairAndRollbackHoldsBackTheReplacedRelease()
    {
        string app = Path.Combine(root, "desktop"), service = Path.Combine(root, "service");
        ReleaseJournal Open() => new(root, root, app, service);
        string Pair(string text)
        {
            File.WriteAllText(app, text);
            File.WriteAllText(service, text);
            return Package.Hash(app);
        }

        string previous = Pair("old"), current = Package.Hash(new MemoryStream("current"u8.ToArray()));
        Open().Begin("0.11.0", current, true, false);
        Pair("current");
        Open().Commit();
        File.Delete(service);
        Open().Begin("0.11.0", current, false, false, repair: true);
        Pair("current");
        Open().Commit();
        Assert.Throws<InvalidDataException>(() => Open().RollbackPair("0.11.0", previous));
        Assert.Throws<InvalidDataException>(() => Open().RollbackPair("0.11.1", current));
        var pair = Open().RollbackPair("0.11.0", current);
        Assert.Equal(previous, pair.Hash);
        Open().Begin("0.10.1", previous, true, false, current);
        Pair("old");
        Open().Commit();
        Assert.Equal(previous, Open().Previous?.Sha256);
        Assert.Equal(current, Open().Previous?.HeldBackSha256);
        Assert.Null(Open().FailedSha256);
        Open().Begin("0.11.0", current, true, false, repair: true);
        Pair("current");
        Open().Commit();
        Assert.Null(Open().Previous?.HeldBackSha256);
        File.WriteAllText(Open().RollbackPair("0.11.0", current).Service, "altered");
        Assert.Throws<InvalidDataException>(() => Open().RollbackPair("0.11.0", current));
        Assert.Equal(current, Package.Hash(app));
    }

    [Fact]
    public void InstallerBackupIsBoundToOneCurrentReleaseAndFixedPairedImages()
    {
        string marker = Path.Combine(root, "previous-update.json"), id = Guid.NewGuid().ToString("N");
        string pin = new('A', 64), current = new('B', 64);
        var transactions = Directory.CreateDirectory(Path.Combine(root, "transactions"));
        string app = Path.Combine(transactions.FullName, id + ".old-app"), service = Path.Combine(transactions.FullName, id + ".old-service");
        File.WriteAllText(app, "previous");
        File.Copy(app, service);
        string previous = Package.Hash(app);
        void Record(string key) => Durable.Write(marker, new { id = key, publisher = pin, candidate = current, application = previous, service = previous });
        Record(id);
        Assert.Equal((app, service, previous), ReleaseInstaller.InstallerPair(marker, root, current, pin));
        // A supervised upgrade can leave the journal pointing at the version being restored.
        var journal = new ReleaseJournal(root, root, app, service);
        journal.Begin("0.10.1", previous, true, false);
        journal.Commit();
        journal.Begin("0.10.1", previous, true, false, current);
        journal.Commit();
        Assert.Equal(current, journal.Previous?.HeldBackSha256);
        Assert.Throws<InvalidDataException>(() => ReleaseInstaller.InstallerPair(marker, root, previous, pin));
        Assert.Throws<InvalidDataException>(() => ReleaseInstaller.InstallerPair(marker, root, current, current));
        Record("../" + id);
        Assert.Throws<InvalidDataException>(() => ReleaseInstaller.InstallerPair(marker, root, current, pin));
        Record(id);
        File.WriteAllText(service, "unrelated");
        Assert.Throws<InvalidDataException>(() => ReleaseInstaller.InstallerPair(marker, root, current, pin));
    }

    [Fact]
    public void OnlyExplicitRepairMayReplaceADamagedInterruptedJournal()
    {
        string app = Path.Combine(root, "desktop");
        File.WriteAllText(Path.Combine(root, "applying.json"), "invalid");
        var journal = new ReleaseJournal(root, root, app);
        File.WriteAllText(Path.Combine(root, "installed.json"), "invalid");
        File.WriteAllText(Path.Combine(root, "failed.json"), "{}");
        journal.QuarantineDamagedDecisions();
        Assert.Null(journal.Previous);
        Assert.Null(journal.FailedSha256);
        Assert.Equal("invalid", File.ReadAllText(Path.Combine(root, "installed.json.damaged")));
        Assert.Throws<InvalidOperationException>(() => journal.Begin("0.11.0", "new", false, false));
        journal.Begin("0.11.0", "new", false, false, repair: true);
        Assert.Equal("invalid", File.ReadAllText(Path.Combine(root, "interrupted.json")));
        File.WriteAllText(app, "new");
        journal.Commit();
        Assert.Null(journal.Current);
        Assert.Equal("new", journal.Previous?.Sha256);
    }

    [Fact]
    public void RepairOnlyRetiresExpiredLegacyGuardWithMatchingPinAndDeadOwner()
    {
        var now = DateTimeOffset.UtcNow;
        using var owner = Process.GetCurrentProcess();
        string guard = Path.Combine(root, "pending-update.json"), pin = new('A', 64);
        long alive = owner.StartTime.ToUniversalTime().Ticks;
        bool Eligible(long ownerStart, DateTimeOffset deadline, string publisher)
        {
            Durable.Write(guard, new { owner = owner.Id, ownerStart, deadline, publisher });
            File.SetLastWriteTimeUtc(guard, now.AddHours(-2).UtcDateTime);
            return ReleaseInstaller.CanRetire(guard, pin, now);
        }
        Assert.False(Eligible(alive, now.AddHours(-1), pin));
        Assert.False(Eligible(alive - 1, now.AddMinutes(2), pin));
        Assert.False(Eligible(alive - 1, now.AddHours(-1), new string('B', 64)));
        Assert.True(Eligible(alive - 1, now.AddHours(-1), pin));
    }

    public void Dispose() => Directory.Delete(root, true);
}
