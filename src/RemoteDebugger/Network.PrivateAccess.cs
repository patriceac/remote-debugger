using System.Net;
using System.Net.Http;
using System.Security.Cryptography;
using RemoteDebugger.Core;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private readonly InternetSettings? privateProfile;
    private int privateRemoved;
    private string? controllerFingerprint;
    private long accessUntil;

    internal static bool ValidPrivateIdentity(string? value) => value is { Length: 64 } && value.All(char.IsAsciiHexDigitUpper);
    internal static bool CanRestoreController(bool isProtected, string? fingerprint) =>
        isProtected ? ValidPrivateIdentity(fingerprint) : fingerprint == null;

    private async Task<string> AcceptControllerAsync(string ticket, string? mobileKey, CancellationToken ct)
    {
        if (!ValidPrivateIdentity(ticket) || PrivateAccess.IsRemoved(securityRoot, privateProfile!))
            throw new UnauthorizedAccessException("A fresh pairing ticket is required.");
        var fingerprint = await PrivateAccess.AcceptAsync(securityRoot, privateProfile!, ticket, mobileKey, ct);
        if (!ValidPrivateIdentity(fingerprint)) throw new UnauthorizedAccessException("Controller approval is required.");
        return fingerprint;
    }

    // Called under authLock only after a successful exchange, or to drop its lease.
    private void BindController(string? fingerprint)
    {
        controllerFingerprint = fingerprint;
        accessUntil = fingerprint == null ? 0 : Environment.TickCount64 + 25_000;
    }

    private bool AccessCurrent(bool mobile)
    {
        lock (authLock) return controllerFingerprint != null && mobile == (controllerMobileKey != null) &&
            Environment.TickCount64 < accessUntil;
    }

    private async Task<bool> PermitPrivateRequestAsync(string operation, bool mobile, CancellationToken ct)
    {
        if (Volatile.Read(ref privateRemoved) != 0) return false;
        // These entry points redeem their own single-use ticket before granting access.
        if (operation == "pair.v2" || UpdateAdminProof.IsAdminRequest(operation)) return true;
        if (operation is not ("power.resume" or "update.resume") && AccessCurrent(mobile)) return true;
        return await CheckPrivateAccessAsync(mobile, ct);
    }

    private async Task<bool> CheckPrivateAccessAsync(bool mobile, CancellationToken ct)
    {
        string? controller, mobileKey;
        CancellationToken grant;
        lock (authLock)
        {
            controller = controllerFingerprint;
            mobileKey = controllerMobileKey;
            if (controller == null || mobile != (mobileKey != null)) return false;
            grant = grantLifetime.Token;
        }
        try
        {
            if (Volatile.Read(ref privateRemoved) != 0) return false;
            var status = PrivateAccess.IsRemoved(securityRoot, privateProfile!) ? HttpStatusCode.Gone :
                await PrivateAccess.CheckAsync(securityRoot, privateProfile!, Fingerprint, mobileKey, ct, controller);
            if (status == HttpStatusCode.Gone) { OnPrivateRemoval(); return false; }
            if (status == HttpStatusCode.NoContent)
            {
                lock (authLock)
                {
                    if (privateRemoved != 0 || grant.IsCancellationRequested || controllerFingerprint != controller) return false;
                    accessUntil = Environment.TickCount64 + 25_000;
                    return true;
                }
            }
            if (status == HttpStatusCode.Forbidden) await EndPrivateGrantAsync(mobile, grant);
            return false;
        }
        catch (Exception ex) when (ex is HttpRequestException or OperationCanceledException or IOException or
            UnauthorizedAccessException or CryptographicException or InvalidOperationException)
        {
            ct.ThrowIfCancellationRequested();
            return false;
        }
    }

    private async Task WatchPrivateAccessAsync()
    {
        long next = 0;
        try
        {
            while (!stop.IsCancellationRequested)
            {
                if (PrivateAccess.IsRemoved(securityRoot, privateProfile!)) { OnPrivateRemoval(); return; }
                if (Paired)
                {
                    bool mobile; CancellationToken grant;
                    lock (authLock) { mobile = controllerMobileKey != null; grant = grantLifetime.Token; }
                    if (Environment.TickCount64 >= next)
                    {
                        next = Environment.TickCount64 + 10_000;
                        await CheckPrivateAccessAsync(mobile, stop.Token);
                    }
                    if (!AccessCurrent(mobile)) await EndPrivateGrantAsync(mobile, grant);
                }
                await Task.Delay(500, stop.Token);
            }
        }
        catch (OperationCanceledException) when (stop.IsCancellationRequested) { }
    }

    private async Task EndPrivateGrantAsync(bool mobile, CancellationToken grant)
    {
        lock (authLock)
        {
            if (privateRemoved != 0 || tokenHash.Length == 0 || grant.IsCancellationRequested || mobile != (controllerMobileKey != null)) return;
            BindController(null);
            grantLifetime.Cancel();
            if (mobile && !UnattendedSupport.IsPresence)
            {
                Revoke();
                session.ResetForPairing();
                if (SupportEnabled) Pairing.OpenPrivate();
                return;
            }
        }
        await TerminateAsync();
    }

    private void OnPrivateRemoval()
    {
        if (Interlocked.Exchange(ref privateRemoved, 1) != 0) return;
        lock (authLock)
        {
            supportEnabled = false;
            supportLifetime.Cancel();
            grantLifetime.Cancel();
            Internet?.SetEnabled(false);
        }
        stop.Cancel();
        _ = FinishRemovalAsync();
    }

    private async Task FinishRemovalAsync()
    {
        try
        {
            PrivateAccess.MarkRemoved(securityRoot, privateProfile!, Fingerprint);
            if (!UnattendedSupport.IsWorker && string.Equals(securityRoot, Vault.DefaultRoot, StringComparison.OrdinalIgnoreCase)
                && File.Exists(SupportPlatformPaths.ConfigurationPath))
            {
                using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(4));
                try { await UnattendedSupport.ConfigureAsync(securityRoot, false, deadline.Token); }
                catch (Exception) { /* The broker also checks removal before accepting access. */ }
            }
            await TerminateAsync();
        }
        catch (Exception ex) { Status?.Invoke("Could not finish removing access. " + ex.GetType().Name); }
        finally { Dispose(); }
    }
}
