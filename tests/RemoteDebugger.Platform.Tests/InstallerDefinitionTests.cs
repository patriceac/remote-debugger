using Xunit;

namespace RemoteDebugger.Platform.Tests;

public sealed class InstallerDefinitionTests
{
    [Fact]
    public void InstallerIsPerMachineAndCreatesStartMenuShortcut()
    {
        string definition = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));

        Assert.Contains("PrivilegesRequired=admin", definition, StringComparison.Ordinal);
        Assert.Contains("DefaultDirName={autopf}\\RemoteDebugger", definition, StringComparison.Ordinal);
        Assert.DoesNotContain("DefaultDirName={localappdata}", definition, StringComparison.OrdinalIgnoreCase);
        Assert.Contains("Name: \"{commonprograms}\\Remote Debugger\"", definition, StringComparison.Ordinal);
        Assert.Contains("UninstallDisplayIcon={app}\\{#AppExeName}", definition, StringComparison.Ordinal);
        Assert.Contains("Flags: nowait postinstall skipifsilent runasoriginaluser", definition, StringComparison.Ordinal);
        Assert.DoesNotContain("runascurrentuser", definition, StringComparison.OrdinalIgnoreCase);
    }

    [Fact]
    public void GuardedDesktopOnlyReplacesItsOwnLaunchLinkAndRestoresTheSignedHost()
    {
        string host = SupportPlatformPaths.ApplicationExecutable, tray = NativeStandby.TrayPath;
        string folder = SupportPlatformPaths.ProductDirectory;
        Assert.True(SupportInstaller.UpdateGuard.CanRetargetStartLink(host, folder, "", restore: false));
        Assert.True(SupportInstaller.UpdateGuard.CanRetargetStartLink(tray, folder, "", restore: true));
        Assert.False(SupportInstaller.UpdateGuard.CanRetargetStartLink(host, folder, "", restore: true));
        Assert.False(SupportInstaller.UpdateGuard.CanRetargetStartLink(tray, folder, "--startup", restore: true));
        Assert.False(SupportInstaller.UpdateGuard.CanRetargetStartLink(host, Path.GetTempPath(), "", restore: false));
        Assert.False(SupportInstaller.UpdateGuard.CanRetargetStartLink(@"C:\Other\RemoteDebugger.exe", folder, "", restore: false));

        string setup = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));
        Assert.Contains("#ifdef NativeDesktopDir\n  #define LaunchExeName \"RemoteDebugger.Tray.exe\"", setup.ReplaceLineEndings("\n"));
        Assert.Contains("#ifndef NativeDesktopDir\n[Icons]", setup.ReplaceLineEndings("\n"));
        Assert.Contains("Filename: \"{app}\\{#LaunchExeName}\"; Description:", setup);
        Assert.Contains("Filename: \"{app}\\{#LaunchExeName}\"; Parameters: \"--startup\"", setup);
    }

    [Fact]
    public void InstallerStartsInTrayAtSignInForTheCurrentUser()
    {
        string definition = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));
        string lifecycle = File.ReadAllText(ProjectFile("src", "RemoteDebugger", "SupportInstaller.Lifecycle.cs"));
        Assert.Contains("ExecAsOriginalUser(ExpandConstant('{app}\\{#AppExeName}')", definition);
        Assert.Contains("--installer-user-startup", definition);
        Assert.Contains("shortcut.Arguments = \"--startup\"", lifecycle);
        Assert.Contains("Environment.SpecialFolder.Startup", lifecycle);
        Assert.DoesNotContain("Name: \"{userstartup}\\", definition);
        Assert.DoesNotContain("{commonstartup}", definition, StringComparison.OrdinalIgnoreCase);
    }

    [Fact]
    public void GuiExecutableAttachesToAConsoleOnlyForCliCommands()
    {
        string project = File.ReadAllText(ProjectFile("src", "RemoteDebugger", "RemoteDebugger.csproj"));
        string program = File.ReadAllText(ProjectFile("src", "RemoteDebugger", "Program.cs"));

        Assert.Contains("<OutputType>WinExe</OutputType>", project, StringComparison.Ordinal);
        Assert.Matches(@"case ""Cli"":\s*Native\.AttachConsole\(uint\.MaxValue\);\s*return CliAsync\(", program);
        Assert.Equal(1, program.Split("Native.AttachConsole(").Length - 1);
        Assert.DoesNotContain("Native.FreeConsole()", program, StringComparison.Ordinal);
    }

    [Fact]
    public void InstallerPackagesTheReleaseExecutableAndCanLaunchItNormally()
    {
        string definition = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));

        Assert.Contains("Source: \"..\\artifacts\\release\\RemoteDebugger.exe\"", definition, StringComparison.Ordinal);
        Assert.Contains("Excludes: \"VALIDATION*.md\"", definition, StringComparison.Ordinal);
        Assert.Contains("Filename: \"{app}\\{#AppExeName}\"", definition, StringComparison.Ordinal);
        Assert.Contains("Flags: nowait postinstall skipifsilent", definition, StringComparison.Ordinal);
    }

    [Fact]
    public void InstallerStopsLegacyCopiesAndSetsUpTheProtectedService()
    {
        string definition = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));

        Assert.Contains("RemoteDebugger-InstallerHelper.exe", definition, StringComparison.Ordinal);
        Assert.Contains("--installer-shutdown", definition, StringComparison.Ordinal);
        Assert.Contains("'--installer-user-cleanup', ExpandConstant('{app}')", definition, StringComparison.Ordinal);
        Assert.DoesNotContain("ExpandConstant('{tmp}'),\n    SW_HIDE", definition.Replace("\r\n", "\n"));
        Assert.DoesNotContain("RemoteDebugger-ProvisionRequest.txt", definition);
        Assert.Contains("Result := CheckInstalledVersion();", definition);
        Assert.Contains("InstalledMS > CandidateMS", definition);
        Assert.Contains("InstalledLS > CandidateLS", definition);
        Assert.DoesNotContain("    MsgBox(", definition);
        Assert.DoesNotContain("{localappdata}", definition, StringComparison.Ordinal);
        Assert.Contains("DisableDirPage=yes", definition, StringComparison.Ordinal);
        Assert.Contains("UsePreviousAppDir=no", definition, StringComparison.Ordinal);
        Assert.Contains("RemoveBackslashUnlessRoot(WizardDirValue)", definition, StringComparison.Ordinal);
        Assert.Contains("--support-uninstall", definition, StringComparison.Ordinal);
        Assert.Contains("--support-refresh", definition, StringComparison.Ordinal);
        Assert.Contains("--installer-provision-request", definition, StringComparison.Ordinal);
        Assert.Contains("--installer-ensure-support", definition, StringComparison.Ordinal);
        Assert.Contains("ewWaitUntilTerminated, ResultCode", definition, StringComparison.Ordinal);
        Assert.Contains("CustomMessage('SupportSetupFailed')", definition, StringComparison.Ordinal);
        Assert.Contains("PostInstallIncomplete := True", definition, StringComparison.Ordinal);
        Assert.Contains("if PostInstallIncomplete then Result := 9", definition, StringComparison.Ordinal);
    }

    [Fact]
    public void ControllerTaskUsesTheOriginalUserAndLeavesSilentUpgradesAlone()
    {
        string setup = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));
        string role = File.ReadAllText(ProjectFile("installer", "ControllerMode.iss"));
        Assert.Contains("UsePreviousTasks=no", setup);
        Assert.Contains("#include \"ControllerMode.iss\"", setup);
        Assert.Contains("english.ControllerMode=Enable controller mode", role);
        Assert.Contains("english.ControllerScope=Current Windows user only", role);
        Assert.Contains("Flags: unchecked; Check: not WizardSilent", role);
        Assert.Contains("ExecAsOriginalUser(ControllerApp()", role);
        Assert.Contains("ControllerCommand('cli admin-status')", role);
        Assert.Contains("if WizardSilent or not ControllerInitialized then Exit", role);
        Assert.Contains("ControllerCommand('cli admin-import", role);
        Assert.Contains("ControllerCommand('cli admin-disable')", role);
        Assert.DoesNotContain("Exec(", role);
    }

    internal sealed record FirewallRule(string ApplicationName, string Name = "remotedebugger.exe",
        int Direction = 1, int Action = 1, bool Enabled = true, int Profiles = 4, int Protocol = 6,
        string LocalPorts = "*", string RemotePorts = "*", string LocalAddresses = "*", string RemoteAddresses = "*",
        string InterfaceTypes = "All", object? Interfaces = null, string? ServiceName = null, int SecureFlags = 0,
        string? LocalUserAuthorizedList = null, string? RemoteUserAuthorizedList = null, string? RemoteMachineAuthorizedList = null);

    [Fact]
    public void StandbyMigrationOnlyInheritsMatchingWindowsFirewallGrants()
    {
        const string app = @"C:\Program Files\RemoteDebugger\RemoteDebugger.exe";
        var rule = new FirewallRule(app.ToLowerInvariant());
        Assert.Equal(45832, StandbyFirewall.MigrationPort(6));
        Assert.Equal(45833, StandbyFirewall.MigrationPort(17));
        Assert.False(StandbyFirewall.IsSource(rule with { Protocol = 256 }, app, 256));
        Assert.True(StandbyFirewall.IsSource(rule, app, 6));
        Assert.True(StandbyFirewall.IsSource(rule with { Protocol = 17 }, app, 17));
        foreach (var other in new[] {
            rule with { ApplicationName = @"C:\Other\RemoteDebugger.exe" }, rule with { Protocol = 17 },
            rule with { Enabled = false }, rule with { Direction = 2 }, rule with { Action = 0 }, rule with { Profiles = 2 },
            rule with { LocalPorts = "80" }, rule with { RemotePorts = "443" }, rule with { RemoteAddresses = "192.0.2.1" },
            rule with { LocalAddresses = "192.0.2.2" }, rule with { InterfaceTypes = "Lan" }, rule with { ServiceName = "Other" },
            rule with { SecureFlags = 1 }, rule with { RemoteUserAuthorizedList = "restricted" } })
            Assert.False(StandbyFirewall.IsSource(other, app, 6), other.ToString());
    }

    [Fact]
    public void ManagedUpgradeArmsRecoveryBeforeShutdownAndCommitsOnlyAfterOriginalUserCheck()
    {
        string definition = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));
        Assert.Contains("CloseApplications=no", definition);
        Assert.Contains("Flags: ignoreversion; Check: FreshInstall", definition);
        Assert.Contains("procedure DeinitializeSetup()", definition);
        Assert.Contains("RunInstallerHelper('--installer-abort-upgrade ' + IntToStr(GetCurrentProcessId()))", definition);
        int cursor = 0;
        foreach (var step in new[] { "Result := CheckInstalledVersion()", "--installer-begin-upgrade ", "--installer-shutdown",
            "if CurStep = ssPostInstall then", "if UpgradePending then", "--support-refresh", "--installer-check-upgrade",
            "ExecAsOriginalUser", "if ResultCode <> 0 then", "--installer-commit-upgrade ", "UpgradePending := False", "Exit;",
            "--installer-user-cleanup", "cli internet-import" })
        {
            cursor = definition.IndexOf(step, cursor, StringComparison.Ordinal);
            Assert.True(cursor >= 0, $"Missing or out-of-order installer step {step}");
        }
    }

    [Fact]
    public async Task ReceiverSetupChecksServiceAsAdminAndDoesNotEnrollTheDesktopAccount()
    {
        var definition = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));
        int machine = definition.IndexOf("Exec(Probe, '--verify-machine ", StringComparison.Ordinal);
        int desktop = definition.IndexOf("ExecAsOriginalUser(ExpandConstant('{app}\\RemoteDebugger-TrialDesktopCheck.exe'), '--verify-desktop'", StringComparison.Ordinal);
        int commit = definition.IndexOf("RunInstallerHelper('--installer-commit-upgrade ", StringComparison.Ordinal);
        Assert.True(machine > 0 && desktop > machine && commit > desktop);
        var root = Directory.CreateTempSubdirectory("rd-secondary-");
        try
        {
            Assert.Equal(0, await SupportInstaller.CheckDesktopUpgradeAsync(root.FullName, null, CancellationToken.None));
            Assert.Empty(root.GetFiles());
        }
        finally { root.Delete(true); }
    }

    [Fact]
    public async Task UpgradeCheckExercisesTheExistingTlsIdentityWithoutEnrollingOrPublishingIt()
    {
        var root = Directory.CreateTempSubdirectory("rd-upgrade-");
        try
        {
            AgentServer.CreateIdentity(root.FullName);
            using var identity = AgentServer.LoadIdentity(root.FullName, forTls: true);
            using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(15));
            await SupportInstaller.CheckUpgradeListenerAsync(identity, 0, 0, deadline.Token);
            Assert.Single(root.GetFiles());
            Assert.Equal(identity.GetCertHashString(System.Security.Cryptography.HashAlgorithmName.SHA256),
                AgentServer.StoredFingerprint(root.FullName));
        }
        finally { root.Delete(true); }
    }

    private static string ProjectFile(params string[] segments)
    {
        DirectoryInfo? directory = new(AppContext.BaseDirectory);
        while (directory is not null && !File.Exists(Path.Combine(directory.FullName, "Directory.Build.props")))
            directory = directory.Parent;
        Assert.NotNull(directory);
        return Path.Combine([directory!.FullName, .. segments]);
    }

    [Fact]
    public void PrivateInstallerImportsItsEmbeddedProfileBeforeTheNormalLaunchEvenWhenSilent()
    {
        string definition = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));
        Assert.Contains("Source: \"{#RelayProfilePath}\"; DestDir: \"{app}\"; DestName: \"RemoteDebugger-Internet.rdrelay\"; Flags: ignoreversion deleteafterinstall", definition);
        Assert.Contains("if CurStep = ssPostInstall then", definition);
        Assert.Contains("cli internet-import --file", definition);
        Assert.Contains("ExecAsOriginalUser", definition, StringComparison.Ordinal);
        Assert.Contains("SW_HIDE, ewWaitUntilTerminated, ResultCode", definition);
        Assert.Contains("if ResultCode <> 0 then", definition);
        Assert.Contains("finally\n      DeleteFile(ProfilePath);", definition.Replace("\r\n", "\n"));
        Assert.DoesNotContain("WizardSilent", definition);
    }

    [Fact]
    public void InstallerUsesWindowsUiLanguageWithEnglishFirstAsFallback()
    {
        string definition = File.ReadAllText(ProjectFile("installer", "RemoteDebugger.iss"));
        Assert.Contains("LanguageDetectionMethod=uilanguage", definition);
        Assert.Contains("ShowLanguageDialog=no", definition);
        Assert.Contains("UsePreviousLanguage=no", definition);
        Assert.Contains("compiler:Languages\\French.isl", definition);
        Assert.Contains("compiler:Languages\\Spanish.isl", definition);
        Assert.True(definition.IndexOf("Name: \"english\"", StringComparison.Ordinal) < definition.IndexOf("Name: \"french\"", StringComparison.Ordinal));
        Assert.Contains("{cm:LaunchProgram,Remote Debugger}", definition);
    }
}
