using RemoteDebugger.Core;
using Xunit;

public sealed class TransferTreeTests
{
    [Fact]
    public void FolderCopyIncludesItsRootNestedFilesAndEmptyDirectories()
    {
        string root = Path.Combine(Path.GetTempPath(), "rd-tree-" + Guid.NewGuid().ToString("N"));
        try
        {
            string folder = Path.Combine(root, "folder"); Directory.CreateDirectory(Path.Combine(folder, "empty"));
            Directory.CreateDirectory(Path.Combine(folder, "nested")); File.WriteAllText(Path.Combine(folder, "nested", "café.txt"), "abc");
            var entries = TransferTree.Read([folder]);
            Assert.Equal(4, entries.Length);
            Assert.Contains(entries, entry => entry.RelativePath == "folder" && entry.Directory);
            Assert.Contains(entries, entry => entry.RelativePath == Path.Combine("folder", "empty") && entry.Directory);
            Assert.Contains(entries, entry => entry.RelativePath == Path.Combine("folder", "nested", "café.txt") && !entry.Directory && entry.Size > 0);
        }
        finally { if (Directory.Exists(root)) Directory.Delete(root, true); }
    }
    [Fact]
    public void MixedSelectionChecksNestedConflictsBeforeWritingAnything()
    {
        var root = Directory.CreateTempSubdirectory("rd-batch-");
        try
        {
            string source = root.CreateSubdirectory("source").FullName, target = root.CreateSubdirectory("target").FullName;
            string file = Path.Combine(source, "a.txt"), folder = Path.Combine(source, "folder");
            File.WriteAllText(file, "new"); Directory.CreateDirectory(folder);
            File.WriteAllText(Path.Combine(folder, "b.txt"), "new");
            var entries = TransferTree.Read([file, folder]);
            Directory.CreateDirectory(Path.Combine(target, "folder"));
            string nested = Path.Combine("folder", "b.txt");
            File.WriteAllText(Path.Combine(target, nested), "old");
            Assert.Equal(new[] { nested }, TransferTree.Conflicts(target, entries));
            Assert.Equal("old", File.ReadAllText(Path.Combine(target, nested)));
            Directory.CreateDirectory(Path.Combine(target, "a.txt"));
            Assert.Throws<IOException>(() => TransferTree.Conflicts(target, entries));
        }
        finally { root.Delete(true); }
    }

    [Theory]
    [InlineData("../escape")]
    [InlineData("folder/../../escape")]
    [InlineData("file:stream")]
    [InlineData("folder/NUL.txt")]
    [InlineData("folder/trailing.")]
    public void ExportedNamesCannotEscapeOrAddressWindowsDevices(string path) =>
        Assert.Throws<ArgumentException>(() => TransferTree.ValidateRelativePath(path));
}
