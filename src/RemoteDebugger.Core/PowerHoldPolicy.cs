namespace RemoteDebugger.Core;

/// <summary>Decides when an agent's authenticated session needs the system awake.</summary>
public static class PowerHoldPolicy
{
    /// <summary>Keep the machine awake for support, updates and reconnect grace.</summary>
    public static bool ShouldHoldForAgent(SupportSessionSnapshot session) =>
        session.HasPaired && (session.State is "connected" or "updating" or "reconnecting");
}
