using System.ComponentModel;
using System.Globalization;
using System.Security.Cryptography;
using System.Text.Json;
using Microsoft.Win32;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed record RestartAuthorization(string TicketHash, string GrantHash, string ControllerHash,
    string BinaryHash, string BootId, DateTimeOffset ExpiresUtc, string? OperationId = null, bool RestoreUnlocked = false,
    string? ControllerFingerprint = null)
{
    // The shutdown broker can record the lock state after the desktop saved its
    // grant. This binding identifies the restart, never permission to unlock.
    internal string PendingBinding(string fingerprint) =>
        Safety.Hash($"{fingerprint}/{Json.Text(this with { RestoreUnlocked = false })}");

    internal bool Pending(DateTimeOffset now, CancelledRestart? cancelled) =>
#if RD_NATIVE_DESKTOP
        NativePower.Authorized("pending", this, now, operation: cancelled?.OperationId, revoked: cancelled?.SignInGrantHash);
#else
        ExpiresUtc > now && Guid.TryParseExact(OperationId, "N", out _) &&
        AgentServer.ValidPrivateIdentity(ControllerFingerprint) &&
        (cancelled == null || cancelled.OperationId != OperationId && !Safety.Equal(cancelled.SignInGrantHash, GrantHash));
#endif

    internal bool MatchesPending(string binding, string fingerprint, string? boot, DateTimeOffset now) =>
        !string.IsNullOrEmpty(boot) && boot != BootId && Pending(now, null) &&
        Safety.Equal(binding, PendingBinding(fingerprint));
}

/// <summary>A separate, one-boot authorization; update tickets retain their ten-minute limit.</summary>
internal sealed class RestartResumeStore(string root, Func<string>? bootIdentity = null, TimeProvider? clock = null)
{
    private readonly string path = Path.Combine(root, "restart-session.resume");
    private readonly Func<string> boot = bootIdentity ?? (() => WindowsBootIdentity.Current);
    private readonly TimeProvider time = clock ?? TimeProvider.System;
    internal const string RunOnceName = "RemoteDebuggerResumeSupport";
    private const string RunOnceKey = @"Software\Microsoft\Windows\CurrentVersion\RunOnce";

    public (string Ticket, RestartAuthorization Authorization) Create(string grant, string controller, string binary, string? operationId = null,
        string? controllerFingerprint = null)
    {
        if (!PairingExchange.ValidHash(grant) || !PairingExchange.ValidHash(controller) || !PairingExchange.ValidHash(binary))
            throw new ArgumentException("Invalid restart session identity.");
        string ticket = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
        var expires = time.GetUtcNow().AddHours(1);
        var authorization = new RestartAuthorization(Safety.Hash(ticket), grant, controller, binary, boot(), expires, operationId,
            ControllerFingerprint: controllerFingerprint);
        Vault.Save(path, JsonSerializer.SerializeToUtf8Bytes(authorization, Json.Options));
        return (ticket, authorization);
    }

    public RestartAuthorization? Restore(Func<string> binary, string? cancelledOperation = null)
    {
        if (!File.Exists(path)) return null;
        try
        {
            var saved = JsonSerializer.Deserialize<RestartAuthorization>(Vault.Read(path), Json.Options);
            if (saved != null && cancelledOperation != null && saved.OperationId == cancelledOperation)
            {
                Clear();
                return null;
            }
#if RD_NATIVE_DESKTOP
            if (saved == null || !NativePower.Authorized("restore", saved, time.GetUtcNow(), boot(), binary(), cancelledOperation)) return null;
#else
            if (saved == null || saved.ExpiresUtc <= time.GetUtcNow() || saved.ExpiresUtc > time.GetUtcNow().AddHours(1) ||
                !PairingExchange.ValidHash(saved.GrantHash) || !PairingExchange.ValidHash(saved.ControllerHash) ||
                saved.BootId == boot() || !Safety.Equal(saved.BinaryHash, binary())) return null;
#endif
            return saved;
        }
        catch (Exception ex) when (ex is IOException or CryptographicException or JsonException) { return null; }
    }

    public void RegisterStartup()
    {
        using var key = Registry.CurrentUser.CreateSubKey(RunOnceKey, true);
        key.SetValue(RunOnceName, StartupCommand, RegistryValueKind.String);
    }

    private string StartupCommand => $"\"{Environment.ProcessPath}\" --startup --resume-restart --data-root \"{Path.GetFullPath(root).TrimEnd('\\')}\"";

    public void Clear(bool removeStartup = true)
    {
        File.Delete(path);
        if (removeStartup)
        {
            using var key = Registry.CurrentUser.OpenSubKey(RunOnceKey, true);
            if (string.Equals(key?.GetValue(RunOnceName) as string, StartupCommand, StringComparison.OrdinalIgnoreCase))
                key!.DeleteValue(RunOnceName, false);
        }
    }
}

internal static class WindowsBootIdentity
{
#if RD_NATIVE_DESKTOP
    private delegate long Ticks();
    private static readonly Ticks Boot = NativeFrames.Export<Ticks>("rd_boot_ticks");
    internal static string Current => Read();
    internal static string Read() => Boot() is > 0 and var ticks
        ? ticks.ToString(CultureInfo.InvariantCulture)
        : throw new IOException("Windows boot time is unavailable; restart recovery cannot be armed.");
#else
    private static readonly object gate = new();
    private static string? current;
    internal static string Current { get { lock (gate) return current ??= Read(); } }

    internal static string Read()
    {
        // The boot-environment GUID can survive a restart; use the OS boot time.
        const string query = "(Get-CimInstance Win32_OperatingSystem -Property LastBootUpTime -ErrorAction Stop).LastBootUpTime.ToUniversalTime().Ticks";
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(20));
        try
        {
            // Restore can run on the UI thread; the command's awaits must not capture it.
            var result = Json.Element(Task.Run(() => Operations.RunAsync(Path.Combine(Environment.SystemDirectory, @"WindowsPowerShell\v1.0\powershell.exe"),
                ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", query], timeout.Token)).GetAwaiter().GetResult());
            if (result.Int("exitCode", -1) != 0 || !long.TryParse(result.Str("stdout").Trim(), NumberStyles.None, CultureInfo.InvariantCulture, out long ticks)
                || ticks <= 0 || ticks > DateTime.MaxValue.Ticks)
                throw new IOException("Windows boot time is unavailable; restart recovery cannot be armed.");
            return ticks.ToString(CultureInfo.InvariantCulture);
        }
        catch (Exception ex) when (ex is OperationCanceledException or Win32Exception)
        { throw new IOException("Windows boot time is unavailable; restart recovery cannot be armed.", ex); }
    }
#endif
}
