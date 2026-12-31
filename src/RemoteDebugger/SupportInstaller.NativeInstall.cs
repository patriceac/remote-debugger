#if RD_NATIVE_DESKTOP
using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
using static RemoteDebugger.SupportPlatformPaths;

namespace RemoteDebugger;

internal static partial class SupportInstaller
{
    internal static partial class UpdateGuard
    {
        // Select a verified image, without interpreting a command. An installed
        // image that cannot be authenticated permits only embedded setup and
        // recovery. Never retry a callback that has already started.
        internal static int WithEntry<T>(Func<T, bool, int> run) where T : Delegate
        {
            const string entry = "rd_application_entry";
            bool installed = NativeStandby.Installed;
            if (installed)
            {
                nint module;
                try { module = LoadInstalledModule(FrameName); }
                catch (Exception ex) { Trace.WriteLine(ex.GetType().Name); module = 0; }
                if (module != 0)
                {
                    try
                    {
                        var read = Marshal.GetDelegateForFunctionPointer<Core.NativePreferences.Query>(
                            NativeLibrary.GetExport(module, Core.NativePreferences.Export));
                        return Core.NativePreferences.WithImage(read,
                            () => run(Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(module, entry)), false));
                    }
                    finally { NativeLibrary.Free(module); }
                }
            }
            bool elevated = Native.IsElevated();
            bool setupOnly = installed || elevated;
            using var image = new NativeInstall(preflight: !elevated, application: !setupOnly, bootstrap: true);
            return Core.NativePreferences.WithImage(
                NativeInstall.Export<Core.NativePreferences.Query>(Core.NativePreferences.Export),
                () => run(NativeInstall.Export<T>(entry), setupOnly));
        }

        // The installer can run before the first desktop slot exists. Keep the
        // verified image alive only for the duration of a synchronous call.
        internal static TResult WithInstallModule<T, TResult>(string name, Func<T, TResult> call) where T : Delegate
        {
            if (NativeInstall.HasScope) return call(NativeInstall.Export<T>(name));
            if (!Environment.UserInteractive && Environment.ProcessPath is { } path && PathsEqual(path, ServiceExecutable))
                return call(NativeFrames.Export<T>(name));
            using var image = new NativeInstall(preflight: !Native.IsElevated(), bootstrap: true);
            return call(NativeInstall.Export<T>(name));
        }

        private sealed class NativeInstall : IDisposable
        {
            [ThreadStatic] private static NativeInstall? active;
            internal static bool HasScope => active != null;
            private static readonly Lazy<nint> reader = new(LoadFramePrep);
            private readonly string path;
            private readonly nint module;

            private readonly bool application;
            internal static nint ApplicationModule => active is { application: true } launch ? launch.module : 0;

            internal NativeInstall(bool preflight = false, bool application = false, bool bootstrap = false)
            {
                if (active != null || Native.IsElevated() == preflight) throw new InvalidOperationException("Invalid upgrade scope.");
                this.application = application;
                var folder = preflight ? Path.GetTempPath() : InstallDirectory;
                // The first installer helper may precede the Support directory.
                if (bootstrap && !preflight && !Directory.Exists(folder))
                    folder = Directory.Exists(ProductDirectory) ? ProductDirectory : Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles);
                path = PrivilegedPathSafety.RequireUnderNonReparseRoot(
                    Path.Combine(folder, $"install-{Guid.NewGuid():N}.dll"),
                    preflight ? folder : Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
                using var input = Resource(FrameName);
                var output = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None);
                try
                {
                    using (output) { input.CopyTo(output); output.Flush(true); }
                    module = LoadVerifiedModule(path, FrameName);
                    active = this;
                }
                catch { Dispose(); throw; }
            }

            public void Dispose()
            {
                active = null;
                if (module != 0) NativeLibrary.Free(module);
                try { File.Delete(path); }
                catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
                { Trace.WriteLine("Upgrade module cleanup: " + ex.GetType().Name); }
            }

            internal static T Export<T>(string name) where T : Delegate =>
                Marshal.GetDelegateForFunctionPointer<T>(NativeLibrary.GetExport(active?.module ?? reader.Value, name));

            private delegate int CopyFile(SafeFileHandle source, SafeFileHandle destination);
            internal static void Copy(FileStream input, FileStream output)
            {
                var error = Export<CopyFile>("rd_install_copy")(input.SafeFileHandle, output.SafeFileHandle);
                if (error != 0) throw new System.ComponentModel.Win32Exception(error);
            }

            internal delegate int Resolve(int completed, int cancelled, long expected, long observed, long deadline, long now);
        }
    }
}
#endif
