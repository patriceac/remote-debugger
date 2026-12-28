using System.Security.AccessControl;
using Xunit;

namespace RemoteDebugger.Updater.Tests;

public sealed class ReleaseInstallerTests : IDisposable
{
    private readonly string root = Directory.CreateTempSubdirectory("rd-journal-").FullName;

    [Theory]
    [InlineData(0, 10)]
    [InlineData(4, 6)]
    [InlineData(10, 0)]
    [InlineData(120, 0)]
    public void DueChecksWaitOnlyUntilTenMinutesAfterStartup(int minutesUp, int minutesLeft) =>
        Assert.Equal(TimeSpan.FromMinutes(minutesLeft), WindowsFeed.StartupDelay(TimeSpan.FromMinutes(minutesUp)));

    [Fact]
    public async Task ManualChecksWakeBothWaitsAndCoalesceWhileBusy()
    {
        using var wake = new SemaphoreSlim(0, 1);
        foreach (var delay in new[] { WindowsFeed.StartupDelay(TimeSpan.Zero), WindowsFeed.CheckInterval })
        {
            var waiting = UpdateService.WaitUntilAsync(DateTimeOffset.UtcNow + delay, wake.WaitAsync, () => DateTimeOffset.UtcNow);
            UpdateService.SignalCheck(WindowsFeed.CheckNowCommand + 1, wake);
            Assert.False(waiting.IsCompleted);
            UpdateService.SignalCheck(WindowsFeed.CheckNowCommand, wake);
            Assert.True(await waiting.WaitAsync(TimeSpan.FromSeconds(2)));
        }
        UpdateService.SignalCheck(WindowsFeed.CheckNowCommand, wake);
        UpdateService.SignalCheck(WindowsFeed.CheckNowCommand, wake);
        Assert.True(await wake.WaitAsync(0));
        Assert.False(await wake.WaitAsync(0));
    }

    [Fact]
    public async Task HibernationPastDeadlineWakesWithinOneMinute()
    {
        var now = DateTimeOffset.UtcNow;
        var due = now.AddHours(9);
        var waits = new List<TimeSpan>();
        Assert.False(await UpdateService.WaitUntilAsync(due, timeout =>
        {
            waits.Add(timeout);
            now = now.AddHours(35);
            return Task.FromResult(false);
        }, () => now));
        Assert.Equal(new[] { TimeSpan.FromMinutes(1), TimeSpan.Zero }, waits);
    }

    [Fact]
    public async Task FailedPollStaysDueUntilSuccessfulRetryAndManualPollKeepsDeadline()
    {
        string path = Path.Combine(root, "next-check.json");
        var now = DateTimeOffset.UtcNow;
        Durable.Write(path, now.AddMinutes(-1));
        await Assert.ThrowsAsync<HttpRequestException>(() =>
            UpdateService.PollAndScheduleAsync(path, true, () => Task.FromException(new HttpRequestException())));
        Assert.Equal(TimeSpan.Zero, UpdateService.RemainingDelay(path, now.AddSeconds(20)));
        await UpdateService.PollAndScheduleAsync(path, true, () => Task.CompletedTask);
        string deadline = File.ReadAllText(path);
        Assert.InRange(UpdateService.RemainingDelay(path, DateTimeOffset.UtcNow), TimeSpan.FromHours(11.9), WindowsFeed.CheckInterval);
        await UpdateService.PollAndScheduleAsync(path, false, () => Task.CompletedTask);
        Assert.Equal(deadline, File.ReadAllText(path));
    }

    [Fact]
    public void RestartKeepsTheOriginalTwelveHourDeadline()
    {
        string path = Path.Combine(root, "next-check.json");
        var now = DateTimeOffset.UtcNow;
        Assert.Equal(TimeSpan.Zero, UpdateService.RemainingDelay(path, now));
        Durable.Write(path, now + WindowsFeed.CheckInterval);
        Assert.Equal(TimeSpan.FromHours(12), UpdateService.RemainingDelay(path, now));
        Assert.Equal(TimeSpan.FromHours(3), UpdateService.RemainingDelay(path, now.AddHours(9)));
        Assert.Equal(TimeSpan.Zero, UpdateService.RemainingDelay(path, now.AddHours(12)));
        File.WriteAllText(path, "{");
        Assert.Equal(TimeSpan.Zero, UpdateService.RemainingDelay(path, now));
    }

    [Fact]
    public void PollReusesOnlyUnchangedImagesAndRecoveryReadsAgain()
    {
        string path = Path.Combine(root, "image");
        File.WriteAllText(path, "old");
        var image = new PollHash(path);
        string initial = image.Read();
        Assert.Same(initial, image.Read());
        var saved = image.Previous;
        Assert.NotNull(saved);
        Assert.Same(initial, new PollHash(path).Read(saved: saved, verifiedHash: initial));
        Assert.NotSame(initial, image.Read(force: true));

        var written = File.GetLastWriteTimeUtc(path);
        File.WriteAllText(path + ".new", "new");
        File.SetLastWriteTimeUtc(path + ".new", written);
        File.Move(path + ".new", path, true);
        Assert.Equal(Package.Hash(path), new PollHash(path).Read(saved: saved, verifiedHash: initial));
        Assert.Equal(Package.Hash(path), image.Read());
        File.WriteAllText(path, "bad");
        File.SetLastWriteTimeUtc(path, written.AddMinutes(1));
        Assert.Equal(Package.Hash(path), image.Read());
        File.Delete(path);
        Assert.Throws<FileNotFoundException>(() => image.Read());
    }

    [Fact]
    public void FirstPollReusesIdentityCapturedFromVerifiedHandleAfterSwap()
    {
        string target = Path.Combine(root, "image"), tmp = target + ".upgrade";
        File.WriteAllText(target, "old");
        File.WriteAllText(tmp, "new");
        string stamp;
        string hash;
        using (var verified = File.Open(tmp, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete))
        {
            hash = Package.Hash(verified);
            ReleaseJournal.ReplaceTarget(tmp, target);
            stamp = Assert.IsType<string>(PollHash.Capture(verified));
        }
        Assert.Same(hash, new PollHash(target).Read(saved: stamp, verifiedHash: hash));
    }

    [Fact]
    public void ConnectionsReuseOnlyTheRecordedInstalledImage()
    {
        string app = Path.Combine(root, "app"), service = Path.Combine(root, "service"), record = Path.Combine(root, "record");
        File.WriteAllText(app, "one");
        File.Copy(app, service);
        var a = new PollHash(app);
        var s = new PollHash(service);
        string hash = a.Read();
        Assert.Equal(hash, s.Read());
        var pair = new InstalledImages("1.2.3", hash, new string('A', 64), a.Previous, s.Previous);
        pair.Save(record);
        foreach (string path in new[] { app, service })
        {
            using var image = File.OpenRead(path);
            Assert.Equal(pair, InstalledImages.Match(image, record, app, service));
            Assert.Null(InstalledImages.Match(image, record, "another-app", "another-service"));
        }
        File.WriteAllText(app, "two");
        Assert.Equal(Package.Hash(app), InstalledImages.ConnectionHash(app, record, app, service));
        File.WriteAllText(record, "truncated");
        Assert.Null(InstalledImages.Load(record));
        Assert.Equal(hash, InstalledImages.ConnectionHash(service, record, app, service));
    }

    [Theory]
    [InlineData(0)]
    [InlineData(1)]
    [InlineData(2)]
    [InlineData(3)]
    [InlineData(4)]
    public void RestartBeforeCommitRestoresAllFilesAndKeepsPreviousDecision(int interruptedAfter)
    {
        string[] paths = ["desktop", "service", "platform", "build"];
        paths = paths.Select(name => Path.Combine(root, name)).ToArray();
        ReleaseJournal Open() => new(root, root, paths);
        Open().Begin("0.9.14", "good", true, true);
        foreach (var path in paths) File.WriteAllText(path, "old");
        Open().Commit();
        File.Delete(paths[1]); // Forward repair must tolerate a missing service image.
        Open().Begin("0.9.15", "bad", false, true);
        foreach (var path in paths.Take(interruptedAfter)) File.WriteAllText(path, "candidate");
        var afterCrash = Open();
        afterCrash.Restore(Assert.IsType<ReleaseJournal.Entry>(afterCrash.Current));
        Assert.Null(Open().Current);
        Assert.Equal("good", Open().Previous?.Sha256);
        Assert.Equal("bad", Open().FailedSha256);
        Assert.False(File.Exists(paths[1]));
        foreach (var path in paths.Where(p => p != paths[1])) Assert.Equal("old", File.ReadAllText(path));
    }

    [Fact]
    public void OnlyAnExpiredHealthWaitSupersededByTheInstalledReleaseCanBeRetired()
    {
        string app = Path.Combine(root, "RemoteDebugger.exe");
        File.WriteAllText(app, "new");
        var now = DateTimeOffset.UtcNow;
        string Record(int state, string hash, string version, DateTimeOffset updatedUtc, DateTimeOffset reconnectExpiresUtc)
        {
            string transactionId = hash[..32].ToLowerInvariant();
            string path = Path.Combine(root, transactionId + ".json");
            var candidate = new { path = app, size = 3, sha256 = hash, fileVersion = version, signerThumbprint = new string('A', 64) };
            Durable.Write(path, new { transactionId, state, candidate, updatedUtc, reconnectExpiresUtc });
            File.SetLastWriteTimeUtc(path, updatedUtc.UtcDateTime);
            return path;
        }

        string previous = new('B', 64);
        string Pending(int state, DateTimeOffset expiry) => Record(state, previous, "0.9.7.0", now.AddDays(-2), expiry);
        string completed = Record(6, Package.Hash(app), "0.9.8.0", now.AddDays(-1), now.AddDays(-1).AddMinutes(5));
        string proof = File.ReadAllText(completed);
        Assert.True(ReleaseInstaller.LegacyBusy(Pending(4, now.AddDays(-1)), app, retire: true));
        Assert.True(ReleaseInstaller.LegacyBusy(Pending(5, now.AddMinutes(5)), app, retire: true));
        string old = Pending(5, now.AddDays(-1)), backup = Path.ChangeExtension(old, ".backup.exe");
        File.WriteAllText(backup, "old");
        string original = File.ReadAllText(old);
        File.WriteAllText(app, "bad");
        Assert.True(ReleaseInstaller.LegacyBusy(old, app, retire: true));
        File.WriteAllText(app, "new");
        Assert.False(ReleaseInstaller.LegacyBusy(old, app));
        Assert.Equal(original, File.ReadAllText(old));
        Assert.False(ReleaseInstaller.LegacyBusy(old, app, retire: true));
        Assert.False(File.Exists(old));
        Assert.Equal(original, File.ReadAllText(old + ".superseded"));
        Assert.Equal(proof, File.ReadAllText(completed));
        Assert.Equal("old", File.ReadAllText(backup));
    }

    [Fact]
    public void StaleStagingAndDamagedHistoryDoNotBlockForwardRepair()
    {
        string path = Path.Combine(root, "legacy.json");
        using var owner = System.Diagnostics.Process.GetCurrentProcess();
        long start = owner.StartTime.ToUniversalTime().Ticks;
        void Stage(long ticks) => Durable.Write(path, new { state = 1, clientProcessId = owner.Id, clientStartTicks = ticks });
        Stage(start);
        Assert.True(ReleaseInstaller.LegacyBusy(path));
        Stage(start - 1);
        Assert.False(ReleaseInstaller.LegacyBusy(path));
        File.WriteAllText(path, "{");
        Assert.True(ReleaseInstaller.LegacyBusy(path));
        File.SetLastWriteTimeUtc(path, DateTime.UtcNow.AddHours(-1));
        Assert.False(ReleaseInstaller.LegacyBusy(path));
    }

    [Fact]
    public void ProtectedConfigurationKeepsItsAccessRulesAfterInstallAndRollback()
    {
        string path = Path.Combine(root, "platform.json");
        File.WriteAllText(path, "old");
        var acl = new FileInfo(path).GetAccessControl(AccessControlSections.Access);
        acl.SetAccessRuleProtection(true, true);
        new FileInfo(path).SetAccessControl(acl);
        string Rules() => new FileInfo(path).GetAccessControl(AccessControlSections.Access)
            .GetSecurityDescriptorSddlForm(AccessControlSections.Access);
        string before = Rules();
        var journal = new ReleaseJournal(root, root, path);
        journal.Begin("1.0.0", "new", true, true);
        File.WriteAllText(path + ".upgrade", "new");
        ReleaseJournal.ReplaceTarget(path + ".upgrade", path);
        Assert.Equal(before, Rules());
        journal.Restore(journal.Current!);
        Assert.Equal(before, Rules());
    }

    [Fact]
    public void ACorruptedBackupLeavesTheJournalPendingAndLiveFilesUntouched()
    {
        string app = Path.Combine(root, "desktop"), service = Path.Combine(root, "service");
        File.WriteAllText(app, "old");
        File.WriteAllText(service, "old");
        var journal = new ReleaseJournal(root, root, app, service);
        journal.Begin("1.0.0", "new", true, true);
        File.WriteAllText(app, "candidate");
        File.WriteAllText(Path.Combine(root, "rollback-0-1"), "corrupt");
        Assert.Throws<InvalidDataException>(() => journal.Restore(journal.Current!));
        Assert.Equal("candidate", File.ReadAllText(app));
        Assert.NotNull(journal.Current);
    }

    public void Dispose() => Directory.Delete(root, true);
}
