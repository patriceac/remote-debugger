using System.Security.Cryptography;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class CatalogTests
{
    private static readonly string Digest = new('B', 64);
    private static readonly CatalogEntry App = new("app-" + Digest.ToLowerInvariant(), "Example App", "2.3.4-beta",
        "inno", "winget", "Example.App", "Example Publisher", new string('C', 64), Digest, 1048577, "");

    [Fact]
    public void CatalogCanAddNewSignedProductsButNeverChangesTheRepairScope()
    {
        using var key = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        string authority = Convert.ToBase64String(key.ExportSubjectPublicKeyInfo());
        var signed = App.Sign(key);
        var order = new MaintenanceOrder(Guid.NewGuid().ToString("N"), new('A', 64), new('D', 64), "install",
            App.Id, App.Version, Digest, new('E', 64), 1000, 100000, "");
        order.Sign(key).Verify(order.Target, DateTimeOffset.FromUnixTimeSeconds(2000), authority);
        signed.Verify(order, authority);
        Assert.Throws<UnauthorizedAccessException>(() => signed.Verify(order));
        Assert.Throws<UnauthorizedAccessException>(() => (signed with { Publisher = "Someone else" }).Verify(order, authority));
        Assert.Throws<InvalidDataException>(() => (App with { Kind = "command" }).Sign(key));
        Assert.Throws<InvalidDataException>(() => (App with { WingetId = "--override" }).Sign(key));
        Assert.Throws<InvalidDataException>(() => (App with { Id = MaintenanceOrder.Debugger }).Sign(key));
        Assert.Throws<InvalidDataException>(() => (order with { Operation = "repair", Account = "-" }).Sign(key));
        Assert.Throws<InvalidDataException>(() => signed.Verify(order with { Sha256 = new('F', 64) }, authority));
        Assert.Throws<InvalidDataException>(() => (order with { PackageId = "app-" + new string('a',64) }).Sign(key));
    }

    [Fact]
    public void SearchesUseExactIdsAndInstallerArgumentsAreNotSuppliedByCatalog()
    {
        var result = Assert.Single(CatalogSources.ParseSearch(
            "Name           Id             Version\r\n-------------------------------------\r\n" +
            "Example App    Example.App    2.3.4-beta\r\nOther          Broken…        2.3.0\r\n"));
        Assert.Equal(new WingetResult("Example App", App.WingetId, App.Version), result);
        string file = Path.Combine(Path.GetTempPath(), "setup.exe");
        var inno = InstallerProfile.StartInfo("inno", file);
        Assert.False(inno.UseShellExecute);
        Assert.Contains("/CURRENTUSER", inno.ArgumentList);
        Assert.Contains("/NOCLOSEAPPLICATIONS", inno.ArgumentList);
        Assert.Contains("/NORESTART", inno.ArgumentList);
        Assert.Throws<InvalidDataException>(() => InstallerProfile.StartInfo("custom", file));
    }

    [Fact]
    public void CompletingAnInflightInstallConsumesOnlyOverlappingRenewals()
    {
        var order = new MaintenanceOrder(new('b', 32), new('A', 64), new('B', 64), "install",
            App.Id, App.Version, Digest, new('C', 64), 1, 200000, "");
        var now = DateTimeOffset.UtcNow;
        var original = new SoftwareTicket(order, "install", now.AddMinutes(-1));
        var result = new SoftwareResult(order.Id, "install", SoftwareExit.InUse, now, original.Until);
        Assert.True(result.Answers(original));
        Assert.True(result.Answers(original with { Until = now.AddSeconds(35) }));
        Assert.False(result.Answers(original with { Until = now.AddMinutes(2) }));
        Assert.False(result.Answers(original with { Phase = "prepare" }));
        Assert.False(result.Answers(original with { Order = order with { Id = new string('a', 32) } }));
    }
}
