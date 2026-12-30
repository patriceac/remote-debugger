using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using System.ServiceProcess;
using System.Text;
using System.Text.Json;
using Microsoft.Win32;
using RemoteDebugger.Core;
using static RemoteDebugger.SupportPlatformPaths;

namespace RemoteDebugger;

internal sealed record NativeDesktopSlot(string Image, string Metadata, string? PreviousMetadata,
    string? PreviousConfiguration, string? PreviousReceipt);

internal static partial class SupportInstaller
{
    internal static partial class UpdateGuard
    {
#if RD_NATIVE_DESKTOP
        private static bool HasDesktopPayload => true;
#else
        private static bool HasDesktopPayload => false;
#endif
        private const string DesktopName = "RemoteDebugger.Desktop.exe";
        private const string NoticeName = "RemoteDebugger.Notice.dll";
        private const string FrameName = "RemoteDebugger.FramePrep.dll";
        private const string ServiceModuleName = "RemoteDebugger.Service.dll";
        private static readonly string[] DesktopFiles =
        [
            @"codecs\avcodec-63.dll", @"codecs\avutil-61.dll", @"codecs\swscale-10.dll",
            @"codecs\swresample-7.dll", @"codecs\LICENSE.txt", NoticeName, FrameName, ServiceModuleName, DesktopName
        ];
        private static string DesktopPath(string relative) => PrivilegedPathSafety.RequireUnderNonReparseRoot(
            Path.Combine(ProductDirectory, relative), Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));

        // This is the same resource-only assembly that ships in the signed single-file host.
        // Keeping the large DLLs there avoids duplicating them in the always-loaded assembly.
        private static Stream Resource(string name)
        {
            var assembly = typeof(SupportInstaller).Assembly;
            if (name.StartsWith(@"codecs\", StringComparison.Ordinal))
            {
                name = Path.GetFileName(name);
                if (name == "LICENSE.txt") name = "RemoteDebugger.Desktop.LICENSE.txt";
                else assembly = System.Reflection.Assembly.Load("RemoteDebugger.Codecs");
            }
            return assembly.GetManifestResourceStream(name) ?? throw new InvalidDataException("Missing desktop resource.");
        }

        private static string ResourceDigest(string name)
        {
            using var stream = Resource(name);
            return Convert.ToHexString(SHA256.HashData(stream));
        }

        private static JsonElement DesktopManifest()
        {
            using var stream = Resource("RemoteDebugger.Desktop.trial.json");
            return JsonSerializer.Deserialize<JsonElement>(stream);
        }

#if RD_NATIVE_DESKTOP
        // The user-facing module is only for the installed interactive host.
        internal static nint LoadNotice()
        {
            if (!Environment.UserInteractive || !PathsEqual(Environment.ProcessPath!, ApplicationExecutable))
                throw new InvalidOperationException("The notice needs the installed desktop host.");
            return LoadInstalledModule(NoticeName);
        }

        internal static nint LoadFramePrep() => LoadInstalledModule(FrameName);

        internal static nint LoadService()
        {
            if (Environment.UserInteractive || Environment.ProcessPath is not { } host || !PathsEqual(host, ServiceExecutable))
                throw new InvalidOperationException("The service module needs the installed support service host.");
            return LoadInstalledModule(ServiceModuleName);
        }

        // No arbitrary path or environment-based lookup. Pin the exact signed bytes
        // embedded by the host and disallow writes/deletes through LoadLibraryEx.
        private static nint LoadInstalledModule(string name)
        {
            if (!NativeStandby.Installed || name is not (NoticeName or FrameName or ServiceModuleName))
                throw new InvalidOperationException("The installed trial host is required.");
            return LoadVerifiedModule(DesktopPath(name), name);
        }

        private static nint LoadVerifiedModule(string path, string name)
        {
            using var image = File.OpenRead(path);
            Verify(path, ResourceDigest(name), DesktopManifest().Str("publisher"));
            const uint SearchSystem32 = 0x800;
            nint module = LoadLibraryExW(path, 0, SearchSystem32);
            if (module == 0) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            return module;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
        private static extern nint LoadLibraryExW(string path, nint file, uint flags);

        private delegate int DesktopCheck(byte[] data, nuint length);
        private static bool DesktopValid<T>(T request)
        {
            byte[] data = JsonSerializer.SerializeToUtf8Bytes(request);
            return NativeInstall.Export<DesktopCheck>("rd_desktop_install_check")(data, (nuint)data.Length) == 1;
        }
#endif

        private static Dictionary<string, string> DesktopPins(string publisher)
        {
#if RD_NATIVE_DESKTOP
            var manifest = DesktopManifest();
            var expected = DesktopFiles.Append("RemoteDebugger.Tray.exe").ToDictionary(name => name,
                name => name.StartsWith(@"codecs\", StringComparison.Ordinal) ? null : ResourceDigest(name));
            // Count before converting to a dictionary so repeated file names cannot disappear.
            int entries = manifest.GetProperty("files").EnumerateObject().Count();
            if (!DesktopValid(new { package = new { manifest, publisher, expected, entries } }))
                throw new InvalidDataException("The signed native trial package is inconsistent.");
            var files = manifest.GetProperty("files").Deserialize<Dictionary<string, string>>()!;
            using var image = Resource("RemoteDebugger.Tray.exe");
            using var tray = new MemoryStream();
            image.CopyTo(tray);
            if (tray.ToArray().AsSpan().IndexOf(Encoding.ASCII.GetBytes(files[DesktopName])) < 0)
                throw new InvalidDataException("The tray is not bound to this desktop.");
            return files;
#else
            throw new InvalidDataException("Missing desktop resource.");
#endif
        }

        private static void PreflightDesktopSlot(string publisher)
        {
            var pins = DesktopPins(publisher);
            string staging = Path.GetFullPath(Path.Combine(AppContext.BaseDirectory, "..", "..", "native-desktop"));
            foreach (string name in DesktopFiles)
            {
                string staged = PrivilegedPathSafety.RequireUnderNonReparseRoot(Path.Combine(staging, name), staging);
                if (ResourceDigest(name) != pins[name] || Digest(staged) != pins[name])
                    throw new InvalidDataException("Embedded and staged desktop files differ.");
                if (name is DesktopName or NoticeName or FrameName or ServiceModuleName) Verify(staged, pins[name], publisher);
            }
        }

        private static void RequireEmptyDesktopSlot()
        {
            foreach (var name in new[] { DesktopName, NoticeName, FrameName, ServiceModuleName, "codecs" })
                if (Path.Exists(DesktopPath(name))) throw new IOException("An existing desktop path must be preserved.");
            _ = DesktopPath("build-info.json");
        }

        // All 0.12.7 desktop trials use the same signed codec inventory. Recovery
        // preserves unknown files, so reject a dirty slot before starting recovery.
        internal static void VerifyCodecInventory(string folder, IReadOnlyDictionary<string, string> pins)
        {
            var expected = DesktopFiles.Where(name => name.StartsWith(@"codecs\", StringComparison.Ordinal)).ToHashSet(StringComparer.Ordinal);
            if (File.GetAttributes(folder).HasFlag(FileAttributes.ReparsePoint) ||
                !expected.SetEquals(Directory.EnumerateFileSystemEntries(folder).Select(p => @"codecs\" + Path.GetFileName(p))))
                throw new InvalidDataException("The installed codec inventory changed.");
            foreach (string name in expected)
            {
                string path = PrivilegedPathSafety.RequireUnderNonReparseRoot(Path.Combine(folder, Path.GetFileName(name)), folder);
                if (!File.Exists(path) || !pins.TryGetValue(name, out string? pin) || Digest(path) != pin)
                    throw new InvalidDataException("An installed codec file changed.");
            }
        }

        // The metadata contains the signed host's digest, so it travels beside the
        // host. Treat it as untrusted until every executable pin is established.
        internal static bool MatchesNativeBuild(JsonElement info, string candidate, string desktop,
            IReadOnlyDictionary<string, string> payload)
        {
#if RD_NATIVE_DESKTOP
            return DesktopValid(new { build = new { info, candidate, desktop, payload } });
#else
            return false;
#endif
        }

        private static Dictionary<string, string> PayloadDigests() => new[] { "Updater", "UpdateJob", "Standby", "Tray" }
            .ToDictionary(key => key, key => ResourceDigest($"RemoteDebugger.{key}.exe"));

        private static byte[] ReadInstallerBuild()
        {
            if (!NativeStandby.Trial || NativeStandby.Installed || !Environment.MachineName.Equals("PC-PATRICE", StringComparison.OrdinalIgnoreCase))
                throw new InvalidOperationException("The native desktop trial requires the local installer.");
            var config = Read<SupportConfiguration>(ConfigurationPath);
            var pins = DesktopPins(config.PublisherThumbprint);
            string helper = Environment.ProcessPath!;
            string directory = Path.GetDirectoryName(helper)!;
            using var file = File.OpenRead(PrivilegedPathSafety.RequireUnderNonReparseRoot(
                Path.Combine(directory, "RemoteDebugger-InstallerBuild.json"), directory));
            if (file.Length is <= 0 or > 65536) throw new InvalidDataException("Invalid build information.");
            byte[] data = new byte[file.Length];
            file.ReadExactly(data);
            if (!MatchesNativeBuild(JsonSerializer.Deserialize<JsonElement>(data), Digest(helper), pins[DesktopName], PayloadDigests()))
                throw new InvalidDataException("The trial metadata does not match the signed package.");
            return data;
        }

        private static void PermitLaunch(FileSystemInfo item)
        {
            if (item is DirectoryInfo directory)
            {
                var acl = directory.GetAccessControl(AccessControlSections.Access);
                if (ConsoleShareBroker.AllowInteractiveLaunch(acl)) directory.SetAccessControl(acl);
            }
            else if (item is FileInfo file)
            {
                var acl = file.GetAccessControl(AccessControlSections.Access);
                if (ConsoleShareBroker.AllowInteractiveLaunch(acl)) file.SetAccessControl(acl);
            }
        }

        private static string PendingFile(GuardedRelease record, string name) =>
            Guid.TryParseExact(record.Id, "N", out _) ? DesktopPath(name + "." + record.Id + ".part") :
            throw new InvalidDataException("Invalid trial transaction.");

        private static void InstallDesktopSlot(GuardedRelease record, byte[] metadata)
        {
            if (record.Desktop is not { } slot || record.PreviousUpdater == null || record.TransactionId != null)
                throw new InvalidDataException("Missing desktop transaction.");
            RequireEmptyDesktopSlot();
            var pins = DesktopPins(record.Publisher);
            PermitLaunch(Directory.CreateDirectory(DesktopPath("codecs")));
            foreach (string name in DesktopFiles.Append("build-info.json"))
            {
                bool build = name == "build-info.json";
                string part = PendingFile(record, name);
                using (var output = new FileStream(part, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                {
                    if (build) output.Write(metadata);
                    else { using var input = Resource(name); input.CopyTo(output); }
                    output.Flush(true);
                }
                if (Digest(part) != (build ? slot.Metadata : pins[name])) throw new InvalidDataException("Unexpected native file.");
                if (name == DesktopName) Verify(part, slot.Image, record.Publisher);
                if (name is NoticeName or FrameName or ServiceModuleName) Verify(part, pins[name], record.Publisher);
                var file = new FileInfo(part);
                if (build)
                {
                    // This public version-and-digest manifest is read by every
                    // signed-in desktop. Do not grant execution or inheritance.
                    var acl = file.GetAccessControl(AccessControlSections.Access);
                    acl.AddAccessRule(new FileSystemAccessRule(new SecurityIdentifier(WellKnownSidType.InteractiveSid, null),
                        FileSystemRights.Read, AccessControlType.Allow));
                    file.SetAccessControl(acl);
                    UpdateTrial.Replace(part, DesktopPath(name));
                }
                else
                {
                    if (name != ServiceModuleName) PermitLaunch(file);
                    File.Move(part, DesktopPath(name)); // Never replace an unrelated file.
                }
            }
        }

        private static void VerifyDesktopSlot(GuardedRelease record)
        {
            if (record.Desktop is not { } slot || !HasDesktopPayload || record.PreviousUpdater == null ||
                record.TransactionId != null || Digest(DesktopPath("build-info.json")) != slot.Metadata)
                throw new InvalidDataException("The native metadata changed.");
            var pins = DesktopPins(record.Publisher);
            Verify(DesktopPath(DesktopName), slot.Image, record.Publisher);
            Verify(DesktopPath(NoticeName), pins[NoticeName], record.Publisher);
            Verify(DesktopPath(FrameName), pins[FrameName], record.Publisher);
            Verify(DesktopPath(ServiceModuleName), pins[ServiceModuleName], record.Publisher);
            foreach (string name in DesktopFiles)
                if (Digest(DesktopPath(name)) != pins[name]) throw new InvalidDataException("A native trial file changed.");
        }

        private sealed class DesktopBusyException() : IOException(
            "Close Remote Debugger on PC-PATRICE before refreshing or restoring the trial.") { }

        internal static bool UsesTrialDesktop(string? executable, bool exited) =>
            !exited && executable != null && PathsEqual(executable, Path.Combine(ProductDirectory, DesktopName));

        // A refresh may replace a different signed desktop build. Pin the
        // installed slot, never the incoming one. Do not close the user's UI.
        private static void RequireDesktopIdle(GuardedRelease record, bool partial = false)
        {
            if (record.Desktop is not { } slot) return;
            if (NativeStandby.Busy) throw new InvalidOperationException("Finish the current support session first.");
            string path = DesktopPath(DesktopName);
            // Recovery may have started before the first desktop was extracted.
            // It must still restore the old host and preserve unrelated files.
            if (partial && (!File.Exists(path) || Digest(path) != slot.Image)) return;
            using var image = File.OpenRead(path);
            Verify(path, slot.Image, record.Publisher);
            foreach (var process in Process.GetProcessesByName(Path.GetFileNameWithoutExtension(DesktopName)))
            using (process)
            {
                try
                {
                    if (UsesTrialDesktop(process.MainModule?.FileName, process.HasExited))
                        throw new DesktopBusyException();
                }
                catch (InvalidOperationException) when (process.HasExited) { }
            }
        }

#if RD_NATIVE_DESKTOP
        private static void VerifySavedState(string id, NativeDesktopSlot slot)
        {
            Check("config", slot.PreviousConfiguration);
            Check("receipt", slot.PreviousReceipt);
            Check("build", slot.PreviousMetadata);

            void Check(string name, string? previous)
            {
                string path = Backup(id, name);
                bool exists = !MachineMarkerAbsent(path);
                string? actual = exists && previous != null ? Digest(path) : null;
                if ((name == "config" && !exists) || !DesktopValid(new { backup = new { previous, exists, actual } }))
                    throw new InvalidDataException($"The saved {name} file changed.");
            }
        }
#endif

        private static Dictionary<string, string> ValidateDesktopRemoval(GuardedRelease record)
        {
#if RD_NATIVE_DESKTOP
            if (record.Desktop is not { } slot || !DesktopValid(new { rollback = new {
                image = slot.Image, embedded = ResourceDigest(DesktopName),
                local = record.TransactionId == null, updater = record.PreviousUpdater != null } }))
                throw new InvalidDataException("Invalid native rollback record.");
            Verify(Worker, record.Candidate, record.Publisher);
            var pins = DesktopPins(record.Publisher);
            VerifySavedState(record.Id, slot);
            RequireDesktopIdle(record, partial: true);
            foreach (string name in DesktopFiles.Append("build-info.json"))
            {
                _ = DesktopPath(name);
                _ = PendingFile(record, name);
            }
            return pins;
#else
            throw new InvalidDataException("Invalid native rollback record.");
#endif
        }

        private static void RemoveDesktopSlot(GuardedRelease record, IReadOnlyDictionary<string, string> pins)
        {
            var slot = record.Desktop ?? throw new InvalidDataException("Missing native rollback slot.");
            RequireDesktopIdle(record, partial: true);
            // The SCM can report Stopped before Windows unmaps a service DLL.
            // Bound retries across the whole slot and recheck each candidate.
            long until = Environment.TickCount64 + 5000;
            foreach (string name in DesktopFiles.Reverse())
            {
                while (true)
                {
                    try
                    {
                        string path = DesktopPath(name);
                        if (File.Exists(path) && Digest(path) == pins[name]) File.Delete(path);
                        break;
                    }
                    catch (Exception ex) when (Environment.TickCount64 < until && (ex is IOException or UnauthorizedAccessException) &&
                        (ex.HResult & 0xffff) is 5 or 32 or 33 or 1224)
                    { Thread.Sleep(100); }
                }
                DeleteIfExists(PendingFile(record, name));
            }
            DeleteIfExists(PendingFile(record, "build-info.json"));
            if (slot.PreviousMetadata == null && File.Exists(DesktopPath("build-info.json")) && Digest(BuildInfo) == slot.Metadata)
                File.Delete(BuildInfo);
            // Preserve any unrecognized or independently changed file. Never recurse.
            string folder = DesktopPath("codecs");
            if (Directory.Exists(folder) && !Directory.EnumerateFileSystemEntries(folder).Any()) Directory.Delete(folder);
        }

        internal static bool TrialServiceMatches(string? actual, string expected, string? account, object? type, object? start, int required) =>
            type is (int)ServiceType.Win32OwnProcess && start is int mode && mode == required &&
            string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase) &&
            string.Equals(account, "LocalSystem", StringComparison.OrdinalIgnoreCase);

        internal static bool CanRetargetStartLink(string target, string working, string arguments, bool restore) =>
            arguments.Length == 0 &&
            string.Equals(working, ProductDirectory, StringComparison.OrdinalIgnoreCase) &&
            string.Equals(target, restore ? NativeStandby.TrayPath : ApplicationExecutable, StringComparison.OrdinalIgnoreCase);

        // The native desktop is an upgrade only. Only migrate the standard,
        // argument-free machine Start entry. Never change a user's custom link.
        private static void SwitchTrialStartLink(GuardedRelease record, bool restore)
        {
            if (record.Desktop == null || !Guid.TryParseExact(record.Id, "N", out _)) return;
            string folder = Environment.GetFolderPath(Environment.SpecialFolder.CommonPrograms);
            if (!Path.IsPathFullyQualified(folder) || !Directory.Exists(folder)) return;
            string Safe(string leaf) => PrivilegedPathSafety.RequireUnderNonReparseRoot(Path.Combine(folder, leaf),
                Environment.GetFolderPath(Environment.SpecialFolder.CommonApplicationData));
            string path = Safe("Remote Debugger.lnk");
            string pending = Safe($"Remote Debugger.{record.Id}.part.lnk");
            dynamic shell = Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell")!)!;
            try
            {
                bool Matches(string file, bool tray)
                {
                    dynamic link = shell.CreateShortcut(file);
                    try
                    {
                        return CanRetargetStartLink((string)link.TargetPath, (string)link.WorkingDirectory,
                            (string)link.Arguments, restore: tray);
                    }
                    finally { Marshal.FinalReleaseComObject(link); }
                }
                if (!MachineMarkerAbsent(pending))
                {
                    if (!restore || !(Matches(pending, true) || Matches(pending, false))) return;
                    File.Delete(pending);
                }
                bool missing = MachineMarkerAbsent(path);
                if (!missing && !Matches(path, restore)) return;
                // Publish atomically. An interrupted save cannot corrupt the
                // previous shortcut or write through a hard link.
                dynamic next = shell.CreateShortcut(pending);
                try
                {
                    next.TargetPath = restore ? ApplicationExecutable : NativeStandby.TrayPath;
                    next.WorkingDirectory = ProductDirectory;
                    next.Arguments = "";
                    next.Save();
                }
                finally { Marshal.FinalReleaseComObject(next); }
                if (!Matches(pending, !restore)) throw new InvalidDataException("Unexpected staged Start menu entry.");
                if (missing) File.Move(pending, path);
                else if (Matches(path, restore)) UpdateTrial.Replace(pending, path);
                else File.Delete(pending);
            }
            finally { Marshal.FinalReleaseComObject(shell); }
        }

        private static void VerifyTrialRegistration(GuardedRelease record)
        {
            static void Registered(string name, string command, int start)
            {
                using var key = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\" + name);
                string? ReadString(string field) => key?.GetValue(field, null, RegistryValueOptions.DoNotExpandEnvironmentNames) as string;
                if (!TrialServiceMatches(ReadString("ImagePath"), command, ReadString("ObjectName"),
                    key?.GetValue("Type"), key?.GetValue("Start"), start))
                    throw new InvalidDataException("A trial service registration changed.");
                if (start == 2)
                {
                    using var service = new ServiceController(name);
                    if (service.Status != ServiceControllerStatus.Running)
                        throw new InvalidOperationException("The trial background service did not remain running.");
                }
            }

            Registered(ServiceName, SupportServiceRegistration.Command, 3);
            Registered(NativeStandby.ServiceName, $"\"{NativeStandby.ServicePath}\"", 2);
            Registered(WindowsFeed.ServiceName, $"\"{Updater}\"", 2);
            foreach (string path in Sidecars.Append(Updater))
                Verify(path, ResourceDigest(Path.GetFileName(path)), record.Publisher);
            if (!File.Exists(CommonStartup)) throw new InvalidDataException("Missing tray shortcut.");
            dynamic shell = Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell")!)!;
            try
            {
                dynamic link = shell.CreateShortcut(CommonStartup);
                try
                {
                    if (!PathsEqual((string)link.TargetPath, NativeStandby.TrayPath) ||
                        !PathsEqual((string)link.WorkingDirectory, ProductDirectory) || (string)link.Arguments != "--startup")
                        throw new InvalidDataException("Unexpected tray startup shortcut.");
                }
                finally { Marshal.FinalReleaseComObject(link); }
            }
            finally { Marshal.FinalReleaseComObject(shell); }
        }

        internal static bool ActiveTrialDesktop(string machine, int session, uint console, bool? locked,
            bool active, bool elevated, bool pending) => machine.Equals("PC-PATRICE", StringComparison.OrdinalIgnoreCase) &&
            session > 0 && session == console && locked == false && active && !elevated && !pending;

        // File.Exists also returns false for access denied. Only an absent leaf
        // in an existing installation is proof that no transaction is pending.
        internal static bool MachineMarkerAbsent(string path)
        {
            try { _ = File.GetAttributes(path); return false; }
            catch (FileNotFoundException) { return true; }
        }

        internal static bool CanOpenTrial()
        {
            using var self = Process.GetCurrentProcess();
            return ActiveTrialDesktop(Environment.MachineName, self.SessionId, InteractiveProcessLauncher.ActiveConsoleSessionId,
                InteractiveProcessLauncher.SessionLocked(self.SessionId), Environment.UserInteractive && DesktopCapture.UserDesktopIsActive,
                Native.IsElevated(), UpdateTrial.IsPending || !MachineMarkerAbsent(UpdateTrial.Marker) || !MachineMarkerAbsent(WindowsFeed.Pending) ||
                File.Exists(new UpdateAdminStore(Vault.DefaultRoot).PendingPath) ||
                File.Exists(new SecurityMigrationStore(Vault.DefaultRoot).PendingSetupPath));
        }

        private static (string Image, string Publisher)? DesktopBinding()
        {
            GuardedRelease record;
            try { record = Read<GuardedRelease>(LastGood); }
            catch (UnauthorizedAccessException)
            {
                // Other Windows logins cannot read the registered user's recovery
                // slot. The public file supplies no trust anchor or launch path.
                using var build = File.OpenRead(DesktopPath("build-info.json"));
                if (build.Length is <= 0 or > 65536) return null;
                var info = JsonSerializer.Deserialize<JsonElement>(build);
                string publisher = DesktopManifest().Str("publisher"), candidate = info.Str("executableSha256");
                Verify(DesktopPath("RemoteDebugger.exe"), candidate, publisher);
                var pins = DesktopPins(publisher);
                if (!MatchesNativeBuild(info, candidate, pins[DesktopName], PayloadDigests())) return null;
                Verify(DesktopPath("RemoteDebugger.Tray.exe"), pins["RemoteDebugger.Tray.exe"], publisher);
                return (pins[DesktopName], publisher);
            }
            if (record is not { TransactionId: null, Abort: false, Desktop: { } slot } ||
                slot.Image != ResourceDigest(DesktopName) || Digest(DesktopPath("build-info.json")) != slot.Metadata ||
                record.Candidate != InstalledImages.ConnectionHash(ApplicationExecutable, InstalledImages.RecordPath,
                    ApplicationExecutable, ServiceExecutable)) return null;
            return (slot.Image, record.Publisher);
        }

        // A query routed from the installed executable must never bounce back
        // to it. Only pass known, non-interactive arguments to the paired image.
        internal static bool TrialQuery(string[] args) => args is
            ["cli"] or ["cli", "help" or "check-video" or "catalog-list" or "catalog-search"] or
            ["cli", "catalog-search", "--query", _] or
            ["cli", "screenshot", "--file", _] or
            ["cli", "screenshot", "--file", _, "--monitor", _] or
            ["cli", "screenshot", "--monitor", _, "--file", _] or
            ["cli", "device-id" or "admin-status" or "discover" or "updater-status"] or
            ["cli", "device-id" or "admin-status" or "discover" or "updater-status", "--data-root", _] or
            ["cli", "auto-wan", "status"] or ["cli", "auto-wan", "status", "--data-root", _];

#if RD_NATIVE_DESKTOP
        internal static int? TryTrialQuery(string[] args)
        {
            if (!TrialQuery(args) || !NativeStandby.Trial || !NativeStandby.Installed ||
                !PathsEqual(Environment.ProcessPath!, ApplicationExecutable)) return null;
            bool started = false;
            try
            {
                if (!CanOpenTrial() || DesktopBinding() is not { } binding) return null;
                string path = DesktopPath(DesktopName);
                using var locked = File.OpenRead(path);
                Verify(path, binding.Image, binding.Publisher);
                var start = new ProcessStartInfo(path) { UseShellExecute = false, RedirectStandardOutput = true };
                start.ArgumentList.Add("--trial-query");
                foreach (string arg in args) start.ArgumentList.Add(arg);
                using var child = Process.Start(start) ?? throw new IOException();
                started = true;
                child.StandardOutput.BaseStream.CopyTo(Console.OpenStandardOutput());
                child.WaitForExit();
                // 86 is reserved for an unrecognized argument shape, before I/O.
                return child.ExitCode == 86 ? null : child.ExitCode;
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or InvalidOperationException or
                System.ComponentModel.Win32Exception or CryptographicException)
            {
                Trace.WriteLine("Trial query: " + ex.GetType().Name);
                return started ? 2 : null;
            }
        }
#endif

        internal static bool TrialWorkspace(string[] args) => args is [] or ["--controller"];

        internal static bool TryOpenTrialDesktop(string[] args)
        {
            if (!TrialWorkspace(args) || !HasDesktopPayload || !NativeStandby.Trial || !NativeStandby.Installed ||
                !string.Equals(Environment.ProcessPath, ApplicationExecutable, StringComparison.OrdinalIgnoreCase)) return false;
            try
            {
                if (!CanOpenTrial() || !SupportServiceRegistration.HasStandby || DesktopBinding() is not { } binding) return false;
                // The native desktop opens Take control by default for enrolled controllers.
                // Keep the LAN-only controller in the host when no such profile exists.
                if (args.Length != 0 && (!new UpdateAdminStore(Vault.DefaultRoot).CanControl ||
                    InternetSettings.Load(Vault.DefaultRoot) is not { IsProtected: true } profile ||
                    profile.RelayUrl.TrimEnd('/') != WindowsFeed.Origin)) return false;
                string desktop = DesktopPath(DesktopName);
                using var locked = File.OpenRead(desktop);
                Verify(desktop, binding.Image, binding.Publisher);
                using var standby = new ServiceController(NativeStandby.ServiceName);
                if (!CanOpenTrial() || standby.Status != ServiceControllerStatus.Running) return false;
                using var child = Process.Start(new ProcessStartInfo(desktop)
                    { UseShellExecute = false, WorkingDirectory = ProductDirectory });
                return child != null;
            }
            catch (Exception ex) { Trace.WriteLine("Desktop activation unavailable: " + ex.GetType().Name); return false; }
        }
    }
}
