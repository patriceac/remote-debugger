using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class PhoneEnrollmentTests
{
    [Fact]
    public void VerificationDigitsMatchAndroid()
    {
        var match = new PhoneEnrollmentClient.Match("Pixel", new("phone-signing", "phone-exchange"), new string('A', 64), 0);
        Assert.Equal("7687", match.Digits);
    }

    [Fact]
    public async Task ExpiredRequestsAndInvalidCodesAreRejectedBeforeSigning()
    {
        var client = new PhoneEnrollmentClient("", new InternetSettings("https://example.invalid", ""));
        var match = new PhoneEnrollmentClient.Match("Pixel", new MobileEnrollmentRequest("a", "b"), new string('A', 64), 0);
        string secret = PhoneEnrollmentClient.NewSecret();
        await Assert.ThrowsAsync<InvalidOperationException>(() => client.ApproveAsync(secret, match, default));
        await Assert.ThrowsAsync<ArgumentException>(() => client.ClaimAsync(secret, "12345x", default));
    }
}
