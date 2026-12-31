using System.Net;
using System.Net.Http;
using System.Security.Cryptography;
using RemoteDebugger.Core;
#if RD_NATIVE_DESKTOP
using LeaseDecision = RemoteDebugger.NativeAccessLease.Decision;
#endif

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private readonly InternetSettings? privateProfile;
    private int privateRemoved;
    private string? controllerFingerprint;
#if RD_NATIVE_DESKTOP
    private NativeAccessLease privateLease;
#else
    private long accessUntil;
#endif

#if RD_NATIVE_DESKTOP
    internal static bool ValidPrivateIdentity(string? value) => NativePrivateAccess.Identity(value);
    internal static bool CanRestoreController(bool isProtected, string? fingerprint) =>
        NativePrivateAccess.Identity(fingerprint, isProtected);
#else
    internal static bool ValidPrivateIdentity(string? value) => value is { Length: 64 } && value.All(char.IsAsciiHexDigitUpper);
    internal static bool CanRestoreController(bool isProtected, string? fingerprint) =>
        isProtected ? ValidPrivateIdentity(fingerprint) : fingerprint == null;
#endif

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
#if RD_NATIVE_DESKTOP
        privateLease.Bind(fingerprint != null);
#else
        accessUntil = fingerprint == null ? 0 : Environment.TickCount64 + 25_000;
#endif
    }

#if RD_NATIVE_DESKTOP
    private LeaseDecision PrivateAccessDecision(bool mobile, bool force)
    {
        lock (authLock)
            return privateLease.Request(Volatile.Read(ref privateRemoved) == 0 && !grantLifetime.IsCancellationRequested &&
                controllerFingerprint != null && mobile == (controllerMobileKey != null), force);
    }

    private bool AccessCurrent(bool mobile) => PrivateAccessDecision(mobile, false) == LeaseDecision.Current;
#else
    private bool AccessCurrent(bool mobile)
    {
        lock (authLock) return controllerFingerprint != null && mobile == (controllerMobileKey != null) &&
            Environment.TickCount64 < accessUntil;
    }
#endif

    private async Task<bool> PermitPrivateRequestAsync(string operation, bool mobile, CancellationToken ct)
    {
        if (Volatile.Read(ref privateRemoved) != 0) return false;
        // These entry points redeem their own single-use ticket before granting access.
        if (operation == "pair.v2" || UpdateAdminProof.IsAdminRequest(operation)) return true;
#if RD_NATIVE_DESKTOP
        var decision = PrivateAccessDecision(mobile, operation is "power.resume" or "update.resume");
        if (decision != LeaseDecision.Check) return decision == LeaseDecision.Current;
#else
        if (operation is not ("power.resume" or "update.resume") && AccessCurrent(mobile)) return true;
#endif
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
#if RD_NATIVE_DESKTOP
            LeaseDecision decision;
            lock (authLock)
            {
                decision = privateLease.Response(status, Volatile.Read(ref privateRemoved) == 0 && !grant.IsCancellationRequested &&
                    grant == grantLifetime.Token && controllerFingerprint == controller && controllerMobileKey == mobileKey);
            }
            if (decision == LeaseDecision.Current) return true;
            if (decision == LeaseDecision.Remove) OnPrivateRemoval();
            if (decision == LeaseDecision.Revoke) await EndPrivateGrantAsync(mobile, grant);
#else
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
#endif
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
#if !RD_NATIVE_DESKTOP
        long next = 0;
#endif
        try
        {
            while (!stop.IsCancellationRequested)
            {
                if (PrivateAccess.IsRemoved(securityRoot, privateProfile!)) { OnPrivateRemoval(); return; }
#if RD_NATIVE_DESKTOP
                bool paired, mobile, due;
                int delay;
                CancellationToken grant;
                lock (authLock)
                {
                    paired = tokenHash.Length != 0;
                    mobile = controllerMobileKey != null;
                    grant = grantLifetime.Token;
                    due = privateLease.Due(paired, out delay);
                }
                if (due) await CheckPrivateAccessAsync(mobile, stop.Token);
                if (paired && !AccessCurrent(mobile)) await EndPrivateGrantAsync(mobile, grant);
                await Task.Delay(delay, stop.Token);
#else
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
#endif
            }
        }
        catch (OperationCanceledException) when (stop.IsCancellationRequested) { }
    }

    private async Task EndPrivateGrantAsync(bool mobile, CancellationToken grant)
    {
        lock (authLock)
        {
            if (privateRemoved != 0 || tokenHash.Length == 0 || grant.IsCancellationRequested || mobile != (controllerMobileKey != null)) return;
#if RD_NATIVE_DESKTOP
            if (grant != grantLifetime.Token) return;
            var decision = privateLease.End(mobile, UnattendedSupport.IsPresence);
#endif
            BindController(null);
            grantLifetime.Cancel();
#if RD_NATIVE_DESKTOP
            if (decision == LeaseDecision.Reset)
#else
            if (mobile && !UnattendedSupport.IsPresence)
#endif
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
