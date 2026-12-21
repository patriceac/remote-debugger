using System.Net;
using System.Net.Http;

namespace RemoteDebugger;

public sealed partial class AgentServer
{
    private InternetSettings? privateProfile;
    private int privateRemoved;
    private readonly long[] accessUntil = new long[2];

    // A grant can span several TLS sockets. They share a short lease, never across controller roles.
    private bool AccessCurrent(bool mobile) => Environment.TickCount64 < Volatile.Read(ref accessUntil[mobile ? 1 : 0]);

    private async Task<bool> PermitPrivateRequestAsync(string operation, bool mobile, CancellationToken ct)
    {
        if (Volatile.Read(ref privateRemoved) != 0) return false;
        if (operation is not ("pair.v2" or "admin.connect" or "admin.inspect" or "admin.wake" or "power.resume" or "update.resume")
            && Paired && AccessCurrent(mobile)) return true;
        return await CheckPrivateAccessAsync(mobile, ct);
    }

    private async Task<bool> CheckPrivateAccessAsync(bool mobile, CancellationToken ct)
    {
        try
        {
            if (Volatile.Read(ref privateRemoved) != 0) return false;
            var status = PrivateAccess.IsRemoved(securityRoot, privateProfile!) ? HttpStatusCode.Gone :
                await PrivateAccess.CheckAsync(privateProfile!, Fingerprint, mobile, ct);
            if (status == HttpStatusCode.NoContent && Volatile.Read(ref privateRemoved) == 0)
            {
                Volatile.Write(ref accessUntil[mobile ? 1 : 0], Environment.TickCount64 + 25_000);
                return true;
            }
            if (status == HttpStatusCode.Gone) OnPrivateRemoval();
            else if (status == HttpStatusCode.Forbidden && mobile)
            {
                Volatile.Write(ref accessUntil[1], 0);
                await EndPrivateGrantAsync(true);
            }
            return false;
        }
        catch (Exception ex) when (ex is HttpRequestException or OperationCanceledException or IOException)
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
                    bool mobile = Session.MobileController;
                    if (Environment.TickCount64 >= next)
                    {
                        next = Environment.TickCount64 + 10_000;
                        await CheckPrivateAccessAsync(mobile, stop.Token);
                    }
                    if (!AccessCurrent(mobile)) await EndPrivateGrantAsync(mobile);
                }
                await Task.Delay(500, stop.Token);
            }
        }
        catch (OperationCanceledException) when (stop.IsCancellationRequested) { }
    }

    private async Task EndPrivateGrantAsync(bool mobile)
    {
        lock (authLock)
        {
            if (privateRemoved != 0 || tokenHash.Length == 0 || mobile != (controllerMobileKey != null)) return;
            grantLifetime.Cancel();
            if (mobile)
            {
                Revoke();
                session.ResetForPairing();
                if (SupportEnabled && Internet != null) Pairing.OpenPrivate(Internet.AuthenticationSecret);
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
