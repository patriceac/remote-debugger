using System.Security.Cryptography;
using System.Text.Json;
using System.Text.Json.Nodes;
using RemoteDebugger;
using Xunit;
using static RemoteDebugger.SupportInstaller.UpdateGuard;

namespace RemoteDebugger.Platform.Tests;

public sealed class NativeDesktopSlotTests
{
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
    public void BuildInfoMustPinTheExactSignedHostAndAllFiveNativeImages()
    {
        string host = new('1', 64), desktop = new('2', 64);
        var pins = new Dictionary<string, string> {
            ["Tray"] = new('3', 64), ["Standby"] = new('4', 64), ["UpdateJob"] = new('5', 64), ["Updater"] = new('6', 64)
        };
        var correct = JsonSerializer.SerializeToNode(new {
            version = "0.12.7", sourceCommit = new string('a', 40), sourceDirty = true,
            updaterSha256 = pins["Updater"], executableSha256 = host, desktopSha256 = desktop,
            localTrial = true, payloadSha256 = pins
        })!;
        bool Valid(JsonNode value) => MatchesNativeBuild(JsonSerializer.SerializeToElement(value), host, desktop, pins);
        Assert.True(Valid(correct));
        foreach (var key in pins.Keys)
        {
            var changed = correct.DeepClone();
            changed["payloadSha256"]![key] = host;
            Assert.False(Valid(changed));
        }
        foreach (var key in new[] { "localTrial", "version", "desktopSha256", "executableSha256", "updaterSha256" })
        {
            var changed = correct.DeepClone();
            changed[key] = "unexpected";
            Assert.False(Valid(changed));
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
