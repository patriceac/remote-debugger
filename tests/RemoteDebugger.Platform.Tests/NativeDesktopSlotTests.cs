using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger;
using RemoteDebugger.Core;
using Xunit;
using static RemoteDebugger.SupportInstaller.UpdateGuard;

namespace RemoteDebugger.Platform.Tests;

public sealed class NativeDesktopSlotTests
{
    [Fact]
    public void RecoveryRetainsSavedStatePinsAndCanReadThePriorTrial()
    {
        var old = JsonSerializer.Deserialize<NativeDesktopSlot>(
            """{"image":"desktop","metadata":"build","previousMetadata":null}""", Json.Options)!;
        Assert.Equal("desktop", old.Image);
        Assert.Null(old.PreviousConfiguration);
        var current = old with { PreviousConfiguration = new string('A', 64), PreviousReceipt = new string('B', 64) };
        Assert.Equal(current, JsonSerializer.Deserialize<NativeDesktopSlot>(Json.Text(current), Json.Options));
    }

    [Fact]
    public void RefreshRequiresExactlyThePinnedCodecFilesBeforeRecovery()
    {
        string folder = Directory.CreateTempSubdirectory("RD-codecs-").FullName;
        string[] names = ["avcodec-63.dll", "avutil-61.dll", "swscale-10.dll", "swresample-7.dll", "LICENSE.txt"];
        var pins = new Dictionary<string, string> { ["RemoteDebugger.Desktop.exe"] = new('1', 64) };
        string extra = Path.Combine(folder, "unrelated");
        try
        {
            foreach (string name in names)
            {
                byte[] bytes = System.Text.Encoding.UTF8.GetBytes(name);
                File.WriteAllBytes(Path.Combine(folder, name), bytes);
                pins[@"codecs\" + name] = Convert.ToHexString(SHA256.HashData(bytes));
            }
            VerifyCodecInventory(folder, pins);
            Directory.CreateDirectory(extra);
            Assert.Throws<InvalidDataException>(() => VerifyCodecInventory(folder, pins));
            Directory.Delete(extra);
            File.WriteAllText(Path.Combine(folder, names[0]), "changed");
            Assert.Throws<InvalidDataException>(() => VerifyCodecInventory(folder, pins));
            File.Delete(Path.Combine(folder, names[0]));
            Assert.Throws<InvalidDataException>(() => VerifyCodecInventory(folder, pins));
        }
        finally
        {
            foreach (string name in names) File.Delete(Path.Combine(folder, name));
            if (Directory.Exists(extra)) Directory.Delete(extra);
            Directory.Delete(folder);
        }
    }

    [Fact]
    public void RollbackWaitsOnlyForTheActualInstalledDesktop()
    {
        string path = Path.Combine(SupportPlatformPaths.ProductDirectory, "RemoteDebugger.Desktop.exe");
        Assert.True(UsesTrialDesktop(path, exited: false));
        Assert.False(UsesTrialDesktop(path, exited: true));
        Assert.False(UsesTrialDesktop(SupportPlatformPaths.ApplicationExecutable, exited: false));
        Assert.False(UsesTrialDesktop(Path.Combine(AppContext.BaseDirectory, "RemoteDebugger.Desktop.exe"), exited: false));
    }

    [Fact]
    public void ASecondaryLoginNeedsAnAbsentMarkerInAnExistingDirectory()
    {
        string missing = Path.Combine(AppContext.BaseDirectory, Guid.NewGuid().ToString("N"));
        Assert.True(MachineMarkerAbsent(missing));
        Assert.False(MachineMarkerAbsent(AppContext.BaseDirectory));
        Assert.Throws<DirectoryNotFoundException>(() => MachineMarkerAbsent(Path.Combine(missing, "pending-update.json")));
    }

    [Fact]
    public void PlainTrialActivationNeedsAnUnlockedLocalDesktopAndNoPendingSetup()
    {
        const string pc = "PC-PATRICE";
        Assert.True(ActiveTrialDesktop(pc, 4, 4, false, true, false, false));
        Assert.False(ActiveTrialDesktop("other", 4, 4, false, true, false, false));
        Assert.False(ActiveTrialDesktop(pc, 4, 5, false, true, false, false));
        Assert.False(ActiveTrialDesktop(pc, 4, 4, null, true, false, false));
        Assert.False(ActiveTrialDesktop(pc, 4, 4, true, true, false, false));
        Assert.False(ActiveTrialDesktop(pc, 4, 4, false, false, false, false));
        Assert.False(ActiveTrialDesktop(pc, 4, 4, false, true, true, false));
        Assert.False(ActiveTrialDesktop(pc, 4, 4, false, true, false, true));
    }

    [Fact]
    public void ServiceCheckRequiresTheRegisteredImageAccountTypeAndStartMode()
    {
        const string image = "expected", account = "LocalSystem";
        Assert.True(TrialServiceMatches(image, image, account, 16, 2, 2));
        Assert.True(TrialServiceMatches(image, image, account, 16, 3, 3));
        Assert.False(TrialServiceMatches(image + " other", image, account, 16, 2, 2));
        Assert.False(TrialServiceMatches(image, image, "user", 16, 2, 2));
        Assert.False(TrialServiceMatches(image, image, account, 32, 2, 2));
        Assert.False(TrialServiceMatches(image, image, account, 16, 3, 2));
    }
}
