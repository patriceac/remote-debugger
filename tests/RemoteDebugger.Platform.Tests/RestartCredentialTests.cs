using System.Security.Cryptography;
using System.Text;
using RemoteDebugger.Core;
using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class RestartCredentialTests
{
    private static readonly PowerPreflight BeforeRestart = new("REMOTE-PC", "REMOTE-PC\\user", false, "",
        AccountSid: "S-1-5-21-1-2-3-1001", BootId: "123", SignInScreenAvailable: true);

    [Fact]
    public void SignInWaitsWhileWindowsIsStillOnThePreviousBootOrItsStatusIsIncomplete()
    {
        var returned = BeforeRestart with { BootId = "456" };
        Assert.Equal(MainForm.RestartSignInCheck.Waiting, MainForm.CheckRestartSignIn(BeforeRestart, BeforeRestart, true));
        Assert.Equal(MainForm.RestartSignInCheck.Waiting, MainForm.CheckRestartSignIn(BeforeRestart, null, true));
        Assert.Equal(MainForm.RestartSignInCheck.Waiting, MainForm.CheckRestartSignIn(BeforeRestart, returned with { BootId = "" }, true));
        Assert.Equal(MainForm.RestartSignInCheck.Waiting, MainForm.CheckRestartSignIn(BeforeRestart, returned with { SignInScreenAvailable = false }, true));
        Assert.Equal(MainForm.RestartSignInCheck.Ready, MainForm.CheckRestartSignIn(BeforeRestart, returned, true));
    }

    [Fact]
    public void AChangedIdentityRequiresManualSignIn()
    {
        var returned = BeforeRestart with { BootId = "456" };
        Assert.Equal(MainForm.RestartSignInCheck.ManualSignIn, MainForm.CheckRestartSignIn(BeforeRestart, returned, false));
        Assert.Equal(MainForm.RestartSignInCheck.ManualSignIn, MainForm.CheckRestartSignIn(BeforeRestart, returned with { Machine = "OTHER-PC" }, true));
        Assert.Equal(MainForm.RestartSignInCheck.ManualSignIn, MainForm.CheckRestartSignIn(BeforeRestart, returned with { AccountSid = "S-1-5-21-1-2-3-1002" }, true));
    }

    [Fact]
    public async Task ApprovalWaitsForTheSameFieldWhenFocusIsTemporarilyUnavailable()
    {
        string approved = new('A', 64);
        var checks = new Queue<string>(["", approved]);

        Assert.Equal(MainForm.SignInFieldCheck.FocusReturned,
            await MainForm.RecheckSignInFieldAsync(approved, () => Task.FromResult(checks.Dequeue()), default));
        Assert.Empty(checks);
    }

    [Fact]
    public async Task AChangedFieldInvalidatesApprovalEvenIfTheApprovedFieldMightReturn()
    {
        string approved = new('A', 64);
        var checks = new Queue<string>([new string('B', 64), approved]);

        Assert.Equal(MainForm.SignInFieldCheck.Changed,
            await MainForm.RecheckSignInFieldAsync(approved, () => Task.FromResult(checks.Dequeue()), default));
        Assert.Single(checks);
    }

    [Fact]
    public async Task AFieldThatRemainsUnavailableCannotBeApproved()
    {
        Assert.Equal(MainForm.SignInFieldCheck.Missing,
            await MainForm.RecheckSignInFieldAsync(new string('A', 64), () => Task.FromResult(""), default));
    }

    [Theory]
    [InlineData("00aZ!é7", true)]
    [InlineData(" P aSs! ", false)]
    public async Task OriginalTextIsSealedForOneComputerAndAccount(string sample, bool pin)
    {
        string root = Directory.CreateTempSubdirectory().FullName;
        string cert = new('A', 64), sid = "S-1-5-21-1-2-3-1001";
        try
        {
            var entry = new RestartCredential(root, cert, sid);
            entry.Save(sample, pin);
            byte[] cipher = File.ReadAllBytes(Directory.GetFiles(root, "*.dpapi", SearchOption.AllDirectories).Single());
            byte[] entropy = Convert.FromHexString(Safety.Hash("RemoteDebugger/Restart/v1/" + cert + "/" + sid));
            Assert.DoesNotContain(sample, Encoding.UTF8.GetString(cipher));
            byte[] opened = ProtectedData.Unprotect(cipher[1..], entropy, DataProtectionScope.CurrentUser);
            Assert.Equal(pin ? 1 : 0, opened[0]);
            Assert.Equal(sample, Encoding.UTF8.GetString(opened, 1, opened.Length - 1));
            bool used = false;
            await entry.UseAsync((value, isPin) =>
            {
                Assert.Equal(pin, isPin);
                Assert.Equal(sample, Encoding.UTF8.GetString(value.Span));
                used = true;
                return Task.CompletedTask;
            }, default);
            Assert.True(used);
            await Assert.ThrowsAnyAsync<OperationCanceledException>(() =>
                entry.UseAsync((_, _) => throw new InvalidOperationException("Cancelled sign-in cannot use the saved credential."), new CancellationToken(true)));
            Assert.False(new RestartCredential(root, new string('B', 64), sid).Exists);
            Assert.False(new RestartCredential(root, cert, "S-1-5-21-1-2-3-1002").Exists);
            entry.Forget();
            Assert.False(entry.Exists);
        }
        finally { Directory.Delete(root, true); }
    }
}
