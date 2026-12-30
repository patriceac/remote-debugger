using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    // Classification is immutable for a single request. A channel can carry
    // different requests, so never reuse this across reads or grant changes.
    private enum Handler
    {
        Invalid, Lock, Maintenance, Status, Refresh, Heartbeat, Disconnect, Resume, End,
        UpdateOpen, UpdateTransfer, Candidates, EnsureCurrent, Power, InputOpen, Input,
        Transfer, Stream, Cancel, Command, Unsupported, Direct, Cached
    }

    [Flags] private enum Scope
    {
        Desktop = 1, User = 2, Owner = 4, Update = 8, SignIn = 16, Restart = 32, Presence = 64, LockScreen = 128
    }

    private readonly record struct ReceiverOperation(Handler Action, Scope Scopes)
    {
        internal bool Has(Scope flag) => (Scopes & flag) != 0;
        internal bool Allows(ReceiverMode mode, string name) => mode switch
        {
            ReceiverMode.Registered => Action != Handler.Invalid && !Has(Scope.Owner) &&
                name != "pair.v2" && !UpdateAdminProof.IsAdminRequest(name),
            ReceiverMode.LockScreen or ReceiverMode.SignedOut => Has(Scope.LockScreen),
            ReceiverMode.Presence => Has(Scope.Presence),
            _ => false
        };
    }

#if RD_NATIVE_DESKTOP
    internal static bool IsDesktopOperation(string name) => Classify(name).Has(Scope.Desktop);
    internal static bool IsUserOperation(string name) => Classify(name).Has(Scope.User);
    internal static bool IsUpdateSessionOperation(string name) => Classify(name).Has(Scope.Update);
    internal static bool IsSignInOperation(string name, bool restarting) => Classify(name).Has(restarting ? Scope.Restart : Scope.SignIn);
    internal static bool AllowsPresenceRequest(string name) => Classify(name).Has(Scope.Presence);
    internal static bool OwnerOperation(string name) => Classify(name).Has(Scope.Owner);
    internal static bool DesktopRequestAllowed(ReceiverMode mode, string name) => Classify(name).Allows(mode, name);

    private static unsafe ReceiverOperation Classify(string name)
    {
        fixed (char* p = name)
        {
            var action = ReceiverApi.Classify(p, name.Length, out var scopes);
            if (action is <= Handler.Invalid or > Handler.Cached) throw new InvalidDataException("Invalid receiver operation.");
            return new(action, scopes);
        }
    }
#else
    private static ReceiverOperation Classify(string name)
    {
        var action = name switch
        {
            "screen.lock" => Handler.Lock,
            "maintenance.status" => Handler.Maintenance,
            "status" => Handler.Status,
            "screen.refresh" => Handler.Refresh,
            "session.heartbeat" => Handler.Heartbeat,
            "session.disconnect" => Handler.Disconnect,
            "update.resume" => Handler.Resume,
            "session.end" or "revoke" => Handler.End,
            "update.open" => Handler.UpdateOpen,
            "update.transfer" => Handler.UpdateTransfer,
            "connection.candidates" => Handler.Candidates,
            "platform.ensureCurrent" => Handler.EnsureCurrent,
            "ui.input.open" => Handler.InputOpen,
            "ui.input" => Handler.Input,
            "file.upload" or "file.download" => Handler.Transfer,
            "screen.stream" => Handler.Stream,
            "cancel" => Handler.Cancel,
            "command" => Handler.Command,
            "maintenance.session" or "maintenance.elevated" => Handler.Unsupported,
            _ when name.StartsWith("power.", StringComparison.Ordinal) => Handler.Power,
            "clipboard.begin" or "clipboard.read" or "clipboard.write" or "shell.dropTarget" or "shell.selection" or
                "shell.positionDesktop" or "files.manifest" or "files.conflicts" or "files.createDirectories" or "upload.begin" or
                "wake.info" or "screenshot" or "monitors" or "file.info" or "file.read" or "files" or "processes" or "process.info" or
                "system" or "network" or "services" or "events" or "history" or "windows" or "ui.inspect" or "upload.chunk" or
                "upload.status" => Handler.Direct,
            _ => Handler.Cached
        };
        Scope scopes = 0;
        if (ConsoleShare.IsDesktopOperation(name)) scopes |= Scope.Desktop;
        if (ConsoleShare.IsUserOperation(name)) scopes |= Scope.User;
        if (OwnerOperation(name)) scopes |= Scope.Owner;
        if (IsUpdateSessionOperation(name)) scopes |= Scope.Update;
        if (IsSignInOperation(name, false)) scopes |= Scope.SignIn;
        if (IsSignInOperation(name, true)) scopes |= Scope.Restart;
        if (AllowsPresenceRequest(name)) scopes |= Scope.Presence;
        if (DesktopRequestAllowed(ReceiverMode.LockScreen, name)) scopes |= Scope.LockScreen;
        return new(action, scopes);
    }
#endif
}
