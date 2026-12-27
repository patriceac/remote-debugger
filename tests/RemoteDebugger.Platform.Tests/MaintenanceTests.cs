using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class MaintenanceTests
{
    private static readonly string Device = new('D', 64), Actor = new('A', 64), Digest = new('B', 64);
    private static readonly DateTimeOffset Now = DateTimeOffset.FromUnixTimeSeconds(1800000000);
    private static readonly string Account = MaintenanceOrder.UserId(Device, "S-1-5-21-1-1-1-1001");
    private static readonly MaintenanceOrder Order = new(new string('f', 32), Actor, Device, "install",
        MaintenanceOrder.Solitaire, "1.4.0", Digest, Account, Now.ToUnixTimeSeconds(), Now.AddHours(1).ToUnixTimeSeconds(), "");

    [Fact]
    public void AuthorityBindsEveryFieldAndUsesTheRelayWireFormat()
    {
        using var key = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        string authority = Convert.ToBase64String(key.ExportSubjectPublicKeyInfo());
        var signed = Order.Sign(key);
        string wire = $"RemoteDebugger.Maintenance.v1|{Order.Id}|{Actor}|{Device}|install|solitaire-collection|1.4.0|{Digest}|{Account}|1800000000|1800003600";
        Assert.True(key.VerifyData(Encoding.UTF8.GetBytes(wire), Convert.FromBase64String(signed.Signature), HashAlgorithmName.SHA256));
        var parsed = JsonSerializer.Deserialize<MaintenanceOrder>(Json.Text(signed), Json.Options)!;
        Assert.Equal(11, JsonSerializer.SerializeToElement(parsed, Json.Options).EnumerateObject().Count());
        parsed.Verify(Device, Now, authority);
        Assert.Throws<UnauthorizedAccessException>(() => signed.Verify(Device, Now));
        Assert.Throws<UnauthorizedAccessException>(() => signed.Verify(Actor, Now, authority));
        Assert.Throws<UnauthorizedAccessException>(() => signed.Verify(Device, Now.AddHours(1), authority));
        foreach (var other in new[] { signed with { Id = new string('b', 32) }, signed with { Actor = Digest },
            signed with { Account = Actor }, signed with { Sha256 = Actor }, signed with { Version = "1.4.1" },
            signed with { Expires = signed.Expires + 1 }, signed with { Issued = signed.Issued - 1 },
            signed with { Operation = "repair", PackageId = MaintenanceOrder.Debugger, Account = "-" } })
            Assert.Throws<UnauthorizedAccessException>(() => other.Verify(Device, Now, authority));
    }

    [Fact]
    public void RecoveryCannotBecomeAPrivilegedSoftwareInstall()
    {
        using var key = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        var repair = Order with { Operation = "repair", PackageId = MaintenanceOrder.Debugger, Account = "-" };
        var rollback = repair with { Operation = "rollback" };
        foreach (var allowed in new[] { repair, rollback })
            allowed.Sign(key).Verify(Device, Now, Convert.ToBase64String(key.ExportSubjectPublicKeyInfo()));
        foreach (var invalid in new[] { Order with { Account = "-" }, Order with { PackageId = MaintenanceOrder.Debugger },
            Order with { Version = "1.4.0 /run" }, Order with { Operation = "launch" }, Order with { PackageId = "other" },
            repair with { PackageId = MaintenanceOrder.Solitaire }, repair with { Account = Account },
            rollback with { Expires = Order.Issued + MaintenanceOrder.MaxAge + 1 } })
            Assert.Throws<InvalidDataException>(() => invalid.Sign(key));
        Assert.NotEqual(Account, MaintenanceOrder.UserId(Actor, "S-1-5-21-1-1-1-1001"));
        Assert.NotEqual(Account, MaintenanceOrder.UserId(Device, "S-1-5-21-1-1-1-1002"));
    }

    [Fact]
    public void SetupCannotPromptElevateOrCloseTheGameByPolicy()
    {
        var setup = UserSoftware.Setup(Path.Combine(Path.GetTempPath(), "fixture.exe"));
        Assert.False(setup.UseShellExecute);
        Assert.Empty(setup.Verb);
        Assert.Equal(new[] { "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/NOCLOSEAPPLICATIONS",
            "/NORESTARTAPPLICATIONS", "/SP-" }, setup.ArgumentList.Take(6));
        Assert.Contains(setup.ArgumentList.Last(), new[] { "/LANG=english", "/LANG=french", "/LANG=spanish" });
        Assert.Equal(7, setup.ArgumentList.Count);
        Assert.Throws<InvalidDataException>(() => UserPackage.Parse(Encoding.UTF8.GetBytes("{}")));
    }

    [Fact]
    public void FreshLegacyAndDowngradeAreDistinctFromActivation()
    {
        string empty = Path.Combine(Path.GetTempPath(), Guid.NewGuid().ToString("N"));
        var p = new UserPackage(MaintenanceOrder.Solitaire, "1.4.0", Digest, 1024, Digest, Digest, "", "");
        Assert.Null(p.CheckSelection(empty, null, false));
        Assert.Null(p.CheckSelection(empty, "1.3.0", false));
        Assert.Equal(SoftwareExit.Failed, p.CheckSelection(empty, "1.4.0", true));
        Assert.Equal(SoftwareExit.Superseded, p.CheckSelection(empty, "1.5.0", false));
    }
}
