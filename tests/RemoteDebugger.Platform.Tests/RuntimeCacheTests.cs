using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class RuntimeCacheTests
{
    [Fact]
    public void SingleFileHostListsTheSameExtractionTwice()
    {
        string cache = Path.GetFullPath("cache"), active = Path.Combine(cache, "bundle");
        string paths = string.Join(Path.PathSeparator, active + Path.DirectorySeparatorChar, AppContext.BaseDirectory, active, "");
        Assert.Equal(active, RuntimeCache.FindActive(paths, cache)?.FullName);
        Assert.Null(RuntimeCache.FindActive(paths, Path.GetFullPath("SystemTemp/.net/RemoteDebugger.Support")));
    }

    private static DirectoryInfo Copy(DirectoryInfo cache, char id)
    {
        var dir = cache.CreateSubdirectory(new string(id, 31) + "=");
        foreach (string dll in RuntimeCache.Libraries) File.WriteAllText(Path.Combine(dir.FullName, dll), "native");
        dir.CreationTimeUtc = DateTime.UtcNow.AddDays(id - 'z');
        return dir;
    }

    [Fact]
    public void CommittedReleaseKeepsCurrentRollbackAndUnrecognizedOrBusyCopies()
    {
        var root = Directory.CreateTempSubdirectory("rd-bundles-");
        try
        {
            var stale = Copy(root, 'a'); var locked = Copy(root, 'b'); var unknown = Copy(root, 'c');
            var prior = Copy(root, 'd'); var newest = Copy(root, 'e'); var active = Copy(root, 'f');
            long bytes = stale.GetFiles().Sum(file => file.Length);
            File.WriteAllText(Path.Combine(unknown.FullName, "other.txt"), "");
            using (File.OpenRead(Path.Combine(locked.FullName, RuntimeCache.Libraries[^1])))
            {
                var result = RuntimeCache.Prune(active, root, prior.Name);
                Assert.Equal((2, 2 * bytes, 4), (result.Removed, result.Bytes, result.Remaining));
                Assert.False(Directory.Exists(stale.FullName));
                Assert.False(Directory.Exists(newest.FullName));
                Assert.Equal(RuntimeCache.Libraries.Length, locked.GetFiles("*.dll").Length);
            }
            var retry = RuntimeCache.Prune(active, root, prior.Name);
            Assert.Equal((1, bytes, 3), (retry.Removed, retry.Bytes, retry.Remaining));
            Assert.False(Directory.Exists(locked.FullName));
            foreach (var kept in new[] { unknown, prior, active })
                Assert.Equal(RuntimeCache.Libraries.Length, kept.GetFiles("*.dll").Length);
        }
        finally { root.Delete(true); }
    }

    [Fact]
    public void MachineSweepIncludesSignedOutProfilesAndIgnoresOtherProducts()
    {
        var root = Directory.CreateTempSubdirectory("rd-profiles-");
        try
        {
            var active = Copy(root.CreateSubdirectory(@"SystemTemp\.net\RemoteDebugger.Support"), 'd');
            var temps = new[] { "SystemTemp", "Alice", "Bob" }.Select(name => root.CreateSubdirectory(name)).ToArray();
            foreach (var temp in temps)
            {
                var app = temp.CreateSubdirectory(@".net\RemoteDebugger");
                Copy(app, 'a');
                Copy(app, 'b');
                Copy(temp.CreateSubdirectory(@".net\RemoteDebugger.Other"), 'a');
            }
            var sweep = RuntimeCache.SweepTemps(active, temps.Select(t => t.FullName), null);
            Assert.Equal(3, sweep.Removed);
            Assert.Equal(4, sweep.Remaining);
            foreach (var temp in temps)
            {
                Assert.Single(temp.GetDirectories(@".net\RemoteDebugger\*"));
                Assert.Single(temp.GetDirectories(@".net\RemoteDebugger.Other\*"));
            }
        }
        finally { root.Delete(true); }
    }

    [Fact]
    public void ServiceBeforeFirstVideoCanPruneOlderFullBundles()
    {
        var root = Directory.CreateTempSubdirectory("rd-bundles-");
        try
        {
            var active = Copy(root.CreateSubdirectory("RemoteDebugger.Support"), 'c');
            var cache = root.CreateSubdirectory("RemoteDebugger");
            var stale = Copy(cache, 'a'); var rollback = Copy(cache, 'b');
            foreach (var (dll, bytes) in RuntimeCache.CodecSizes)
            {
                File.Delete(Path.Combine(active.FullName, dll));
                foreach (var old in new[] { stale, rollback })
                    using (var file = File.OpenWrite(Path.Combine(old.FullName, dll))) file.SetLength(bytes);
            }
            Assert.Equal(1, RuntimeCache.Prune(active, cache, rollback.Name).Removed);
            Assert.Equal(rollback.Name, Assert.Single(cache.GetDirectories()).Name);
            Assert.Equal(RuntimeCache.Libraries.Length - RuntimeCache.CodecSizes.Count, active.GetFiles().Length);
        }
        finally { root.Delete(true); }
    }

    [Fact]
    public void SiblingCacheWithoutCurrentOrRollbackKeepsNewestOlderBundle()
    {
        var root = Directory.CreateTempSubdirectory("rd-bundles-");
        try
        {
            var active = Copy(root.CreateSubdirectory("RemoteDebugger.Support"), 'd');
            var cache = root.CreateSubdirectory("RemoteDebugger");
            var stale = Copy(cache, 'a'); var newest = Copy(cache, 'b');
            string link = Path.Combine(cache.FullName, new string('x', 31) + "=");
            try { Directory.CreateSymbolicLink(link, active.FullName); }
            catch (IOException ex) when ((ex.HResult & 0xffff) == 1314) { } // Windows may require symlink privilege.
            bool linked = Directory.Exists(link);
            var result = RuntimeCache.Prune(active, cache, new string('c', 31) + "=");
            Assert.Equal(1, result.Removed);
            Assert.Equal(1, result.Remaining);
            Assert.False(Directory.Exists(stale.FullName));
            Assert.Equal(linked, Directory.Exists(link));
            Assert.Equal(RuntimeCache.Libraries.Length, newest.GetFiles().Length);
            Assert.Equal(RuntimeCache.Libraries.Length, active.GetFiles().Length);
        }
        finally { root.Delete(true); }
    }
}
