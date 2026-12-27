using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class InnoScopeTests
{
    [Theory]
    [InlineData(3, 0, true)]  // lowest
    [InlineData(2, 0, false)] // admin only, even when the loader is asInvoker
    [InlineData(2, 1, true)]  // admin by default with a supported /CURRENTUSER override
    [InlineData(2, 3, true)]
    [InlineData(2, 2, false)]
    [InlineData(3, 8, false)]
    [InlineData(255, 1, false)]
    public void ReadsPackedPrivilegeFlags(int privilege, int overrides, bool expected)
    {
        var header = new byte[43 * 4 + 166];
        header[43 * 4 + 143] = (byte)privilege;
        header[43 * 4 + 144] = (byte)overrides;
        Assert.Equal(expected, InnoScope.UserMode(header));
        Assert.False(InnoScope.UserMode(header.AsSpan(0, header.Length - 1)));
        header[3] = 0x7f; // invalid length in the first string
        Assert.False(InnoScope.UserMode(header));
    }

    [Fact]
    public void RejectsNonInstallersAndChecksLocalSignedBuildsWhenPresent()
    {
        Assert.False(InnoScope.SupportsCurrentUser(typeof(InnoScopeTests).Assembly.Location));
        var project = new DirectoryInfo(AppContext.BaseDirectory);
        while (project != null && !File.Exists(Path.Combine(project.FullName, "installer", "RemoteDebugger.iss")))
            project = project.Parent;
        if (project?.Parent == null) return;
        var machine = Path.Combine(project.FullName, "artifacts", "installer", "RemoteDebugger-0.10.1-Private-Setup.exe");
        var user = Path.Combine(project.Parent.FullName, "Games", "SolitaireCollection", "Release", "SolitaireCollection-1.4.0-x64-Setup.exe");
        if (File.Exists(machine)) Assert.False(InnoScope.InspectCurrentUser(machine));
        if (File.Exists(user)) Assert.True(InnoScope.InspectCurrentUser(user));
    }
}
