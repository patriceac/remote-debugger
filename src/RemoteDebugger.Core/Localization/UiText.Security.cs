namespace RemoteDebugger.Core;
public static partial class UiText
{
    public static string SecurityTitle => Get(nameof(SecurityTitle));
    public static string SecurityPassphrase => Get(nameof(SecurityPassphrase));
    public static string SecurityUnlock => Get(nameof(SecurityUnlock));
    public static string SecurityUnlockHelp => Get(nameof(SecurityUnlockHelp));
    public static string SecurityWorking => Get(nameof(SecurityWorking));
    public static string SecurityWrongPassphrase => Get(nameof(SecurityWrongPassphrase));
    public static string SecuritySetupFailed => Get(nameof(SecuritySetupFailed));
    public static string SecuritySessionActive => Get(nameof(SecuritySessionActive));
    public static string SecurityProtected => Get(nameof(SecurityProtected));
    public static string SecurityStopping => Get(nameof(SecurityStopping));
}
