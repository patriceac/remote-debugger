using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using Xunit;

namespace RemoteDebugger.Updater.Tests;

public sealed class ManifestTests
{
    [Fact]
    public void RefusedSleepHoldDoesNotBlockAnUpdate() =>
        Assert.Null(UpdateService.TryHoldPower(() => throw new System.ComponentModel.Win32Exception(5)));

    [Fact]
    public void OnlyThePinnedReleaseCanAdvanceAndAnInterruptedBuildCanBeSkipped()
    {
        using var key = RSA.Create(2048);
        var request = new CertificateRequest("CN=Fixture", key, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
        using var certificate = request.CreateSelfSigned(DateTimeOffset.UtcNow.AddMinutes(-1), DateTimeOffset.UtcNow.AddHours(1));
        string hash = new('A', 64);
        var signature = key.SignData(Encoding.UTF8.GetBytes($"RemoteDebugger.Windows.v1|0.9.14|{hash}|100"),
            HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
        var release = new Manifest("RemoteDebugger.Windows.v1", "0.9.14", hash, 100, Convert.ToBase64String(signature));
        Manifest Parse(Manifest item) => Manifest.Parse(JsonSerializer.SerializeToUtf8Bytes(item, Durable.Json), certificate);
        Assert.True(Parse(release).IsNewer("0.9.13.0", new string('B', 64)));
        Assert.False(release.IsNewer("0.9.14", null));
        Assert.False(release.IsNewer("0.9.15", null));
        Assert.False(release.IsNewer("0.9.13", hash));
        Assert.Throws<CryptographicException>(() => Parse(release with { Version = "0.9.15" }));
        Assert.Throws<CryptographicException>(() => Parse(release with { Sha256 = new('B', 64) }));
        Assert.Throws<InvalidDataException>(() => Parse(release with { Product = "Other" }));
        Assert.Throws<InvalidDataException>(() => Parse(release with { Size = int.MaxValue }));
    }
}
