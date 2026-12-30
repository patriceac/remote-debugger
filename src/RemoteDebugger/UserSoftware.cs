using System.Diagnostics;
using System.Net;
using System.Net.Http;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Text.Json;
using Microsoft.Win32.SafeHandles;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class UserSoftware
{
    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern bool GetTokenInformation(SafeAccessTokenHandle token, int type, out int value, int size, out int length);

    internal static bool StandardUser(WindowsIdentity user) =>
        user.User != null && !user.IsSystem && !user.IsAnonymous && !user.IsGuest &&
        !new WindowsPrincipal(user).IsInRole(WindowsBuiltInRole.Administrator) &&
        GetTokenInformation(user.AccessToken, 20 /* TokenElevation */, out int elevated, sizeof(int), out _) && elevated == 0;

#if RD_NATIVE_DESKTOP
    private delegate int Eligible(nint ticket);
    private delegate SoftwareExit Profile(nint json, int length, [MarshalAs(UnmanagedType.LPWStr)] string file,
        nint recheck, nint ticket);
    private delegate SoftwareExit Worker(byte[] id, nuint length, byte[] locale, nuint count, Profile profile);

    internal static Task<SoftwareExit> RunAsync(string id) => Task.Run(() =>
    {
        try
        {
            var job = Encoding.UTF8.GetBytes(id);
            var locale = Encoding.UTF8.GetBytes(System.Globalization.CultureInfo.CurrentUICulture.TwoLetterISOLanguageName);
            return NativeFrames.Export<Worker>("rd_user_software")(job, (nuint)job.Length, locale, (nuint)locale.Length, ApplyProfile);
        }
        catch (Exception) { return SoftwareExit.Failed; }
    });

    // Rust holds the verified file and ticket until the synchronous callback returns.
    private static unsafe SoftwareExit ApplyProfile(nint json, int length, string file, nint recheck, nint ticket)
    {
        try
        {
            var entry = JsonSerializer.Deserialize<CatalogEntry>(new ReadOnlySpan<byte>((void*)json, length), Json.Options)
                ?? throw new InvalidDataException();
            InstallerProfile.Verify(file, entry);
            if (recheck == 0) return SoftwareExit.Prepared;
            var eligible = Marshal.GetDelegateForFunctionPointer<Eligible>(recheck);
            bool Current() => eligible(ticket) switch
            {
                1 => true, 0 => false, _ => throw new InvalidDataException("Invalid software ticket.")
            };
            return InstallerProfile.InstallAsync(entry, file, Current).GetAwaiter().GetResult();
        }
        catch (Exception ex) when (ex is CryptographicException or JsonException or UnauthorizedAccessException or
            InvalidDataException or FormatException or ArgumentException) { return SoftwareExit.InvalidPackage; }
        catch (IOException) { return SoftwareExit.StorageFailure; }
        catch (Exception) { return SoftwareExit.Failed; }
    }
#else
    private static readonly HttpClient Http = new(new HttpClientHandler
    {
        AllowAutoRedirect = false, UseCookies = false, UseDefaultCredentials = false
    }) { Timeout = TimeSpan.FromSeconds(90), MaxResponseContentBufferSize = UserPackage.ChunkSize };

    private static bool Current(int session) => session > 0 && InteractiveProcessLauncher.ActiveConsoleSessionId == session &&
        InteractiveProcessLauncher.SessionLocked(session) == false;

    internal static async Task<SoftwareExit> RunAsync(string id)
    {
        try
        {
            using var self = Process.GetCurrentProcess();
            using var user = WindowsIdentity.GetCurrent();
            if (!StandardUser(user)) return SoftwareExit.Elevated;
            if (!Current(self.SessionId)) return SoftwareExit.NoUser;
            var ticket = SoftwareMailbox.Read<SoftwareTicket>(SoftwareMailbox.Ticket);
            if (ticket == null || ticket.Order.Id != id ||
                !string.Equals(Environment.ProcessPath, SupportPlatformPaths.ApplicationExecutable, StringComparison.OrdinalIgnoreCase))
                return SoftwareExit.InvalidPackage;
            string sid = user.User!.Value;
            var order = ticket.Order;
            SoftwareMailbox.Verify(ticket, order.Target, sid, DateTimeOffset.UtcNow);
            using var once = new Mutex(false, @"Local\RemoteDebugger.UserSoftware", out bool created);
            if (!created) return SoftwareExit.Retry;
            byte[] metadata = await GetAsync(order, "manifest.json");
            var release = order.PackageId == MaintenanceOrder.Solitaire ? UserPackage.Parse(metadata, order) : null;
            var entry = release == null ? CatalogEntry.Parse(metadata, order) : null;
            string local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
            string cache = PrivilegedPathSafety.RequireUnderNonReparseRoot(Path.Combine(local,
                "RemoteDebugger", "Software", order.Sha256 + (entry?.Extension ?? ".exe")), local);

            bool Eligible()
            {
                if (!Current(self.SessionId) || !StandardUser(user)) return false;
                SoftwareMailbox.Verify(ticket, order.Target, sid, DateTimeOffset.UtcNow);
                return true;
            }

            if (release != null)
            {
                PrivilegedPathSafety.RequireUnderNonReparseRoot(UserPackage.AppRoot, local);
                if (release.Installed(ticket.Phase == "inspect") is { } existing)
                {
                    if (ticket.Phase == "inspect" && existing == SoftwareExit.LauncherPending && Eligible())
                        release.ResumeActivation();
                    if (File.Exists(cache)) File.Delete(cache);
                    return existing;
                }
            }

            void Verify(string path)
            {
                if (entry != null) InstallerProfile.Verify(path, entry);
                else release!.VerifyInstaller(path);
            }

            if (ticket.Phase == "prepare")
            {
                Directory.CreateDirectory(Path.GetDirectoryName(cache)!);
                await PrepareAsync(order, entry?.Size ?? release!.Size,
                    entry == null ? UserPackage.ChunkSize : CatalogEntry.ChunkSize, cache, Verify);
                return SoftwareExit.Prepared;
            }
            if (ticket.Phase != "install") return SoftwareExit.Failed;
            if (!File.Exists(cache)) return SoftwareExit.Retry;
            bool keep = false;
            try
            {
                // Hold the exact verified object through CreateProcess. Shell
                // execution, runas, arbitrary options and reboot are unavailable.
                using var held = File.OpenRead(cache);
                Verify(cache);
                if (entry != null)
                {
                    var outcome = await InstallerProfile.InstallAsync(entry, cache, Eligible);
                    keep = outcome == SoftwareExit.InUse;
                    return outcome;
                }
                if (!Eligible()) return SoftwareExit.NoUser;
                using var setup = Process.Start(Setup(cache)) ?? throw new IOException("Setup did not start.");
                await setup.WaitForExitAsync();
                if (setup.ExitCode != 0) return SoftwareExit.Failed;
                return release!.Installed(true) ?? SoftwareExit.Failed;
            }
            finally { if (!keep) File.Delete(cache); }
        }
        catch (Exception ex) when (ex is HttpRequestException or TaskCanceledException) { return SoftwareExit.Retry; }
        catch (Exception ex) when (ex is CryptographicException or JsonException or UnauthorizedAccessException or
            InvalidDataException or FormatException or ArgumentException) { return SoftwareExit.InvalidPackage; }
        catch (IOException) { return SoftwareExit.StorageFailure; }
        catch (Exception) { return SoftwareExit.Failed; }
    }

    internal static ProcessStartInfo Setup(string cache) => new(cache)
    {
        UseShellExecute = false, CreateNoWindow = true, WorkingDirectory = Path.GetDirectoryName(cache)!,
        ArgumentList = { "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/NOCLOSEAPPLICATIONS",
            "/NORESTARTAPPLICATIONS", "/SP-", "/LANG=" + UserPackage.SetupLanguage() }
    };

    private static async Task<byte[]> GetAsync(MaintenanceOrder order, string file)
    {
        using var message = new HttpRequestMessage(HttpMethod.Get,
            $"{WindowsFeed.Origin}/v1/windows/jobs/package/{order.Id}/{file}");
        message.Headers.Add("X-Software-Order", order.Signature);
        using var response = await Http.SendAsync(message);
        if (response.StatusCode != HttpStatusCode.OK) throw new HttpRequestException("Software order unavailable.");
        return await response.Content.ReadAsByteArrayAsync();
    }

    private static async Task PrepareAsync(MaintenanceOrder order, int size, int chunkSize, string destination, Action<string> verify)
    {
        string partial = Path.ChangeExtension(destination, ".part" + Path.GetExtension(destination));
        PrivilegedPathSafety.RequireUnderNonReparseRoot(partial, Path.GetDirectoryName(destination)!);
        try
        {
            using (var file = File.Create(partial))
            {
                for (int i = 0; file.Length < size; i++)
                {
                    byte[] bytes = await GetAsync(order, $"{i}.bin");
                    if (bytes.Length != Math.Min(chunkSize, size - file.Length))
                        throw new InvalidDataException("Wrong software chunk size.");
                    await file.WriteAsync(bytes);
                }
                file.Flush(true);
            }
            verify(partial);
            File.Move(partial, destination, true);
        }
        finally { File.Delete(partial); }
    }
#endif
}
