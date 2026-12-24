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

    [Fact]
    public void CommittedReleaseKeepsCurrentRollbackAndUnrecognizedOrBusyCopies()
    {
        var root = Directory.CreateTempSubdirectory("rd-bundles-");
        try
        {
            DirectoryInfo Copy(char id)
            {
                var dir = root.CreateSubdirectory(new string(id, 31) + "=");
                foreach (string dll in RuntimeCache.Libraries) File.WriteAllText(Path.Combine(dir.FullName, dll), "native");
                dir.CreationTimeUtc = DateTime.UtcNow.AddDays(id - 'z');
                return dir;
            }
            string index = Path.Combine(root.FullName, "index.json");
            var stale = Copy('a'); var locked = Copy('b'); var unknown = Copy('c'); var prior = Copy('d');
            using var held = File.OpenRead(Path.Combine(locked.FullName, RuntimeCache.Libraries[^1]));
            File.WriteAllText(Path.Combine(unknown.FullName, "other.txt"), "");
            RuntimeCache.Prune(prior, index, "D", "C");
            var newest = Copy('e'); var active = Copy('f');
            RuntimeCache.Prune(active, index, "F", "D");
            Assert.False(Directory.Exists(stale.FullName));
            foreach (var kept in new[] { locked, unknown, prior, newest, active })
                Assert.Equal(RuntimeCache.Libraries.Length, kept.GetFiles("*.dll").Length);
        }
        finally { root.Delete(true); }
    }
}
