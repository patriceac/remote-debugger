#if RD_NATIVE_DESKTOP
using System.Runtime.ExceptionServices;
using System.Text.Json;
using Microsoft.Win32;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativePowerJournal
{
    private delegate int Accept(nint bytes, int length);
    private delegate int Read(Accept accept);
    private delegate int Write(byte[] data, int length);
    private enum Mode { JournalOnly, Temporary, Orphan }
    private enum Cleanup { ClearSecret = 1, Restore }
    private delegate int Apply(Cleanup step);
    private delegate int Finish(Mode mode, nint key, Apply apply);
    private static readonly Read ReadRecord = NativeSupportBroker.Export<Read>("rd_power_journal_load");
    private static readonly Read ReadSnapshot = NativeSupportBroker.Export<Read>("rd_logon_snapshot");
    private static readonly Write WriteRecord = NativeSupportBroker.Export<Write>("rd_power_journal_save");
    private static readonly Finish FinishRecord = NativeSupportBroker.Export<Finish>("rd_power_journal_finish_v2");

    // Bind exactly the same camel-case fields that Rust validates before
    // offering a candidate. Reject malformed nested records and try the backup.
    private static readonly JsonSerializerOptions Format = new(Json.Options) { PropertyNameCaseInsensitive = false };
    internal static unsafe SavedLogonValue[] Snapshot()
    {
        SavedLogonValue[]? values = null;
        int Decode(nint bytes, int length)
        {
            try
            {
                values = JsonSerializer.Deserialize<SavedLogonValue[]>(new ReadOnlySpan<byte>((void*)bytes, length), Format);
                return values is { Length: 4 } ? 1 : 0;
            }
            catch (Exception) { return 0; }
        }
        if (ReadSnapshot(Decode) != 1 || values == null)
            throw new InvalidOperationException("Unsupported existing Windows sign-in setting.");
        return values;
    }

    internal static unsafe PowerJournal? Load()
    {
        PowerJournal? journal = null;
        int Decode(nint bytes, int length)
        {
            try
            {
                journal = JsonSerializer.Deserialize<PowerJournal>(new ReadOnlySpan<byte>((void*)bytes, length), Format);
                return journal == null ? 0 : 1;
            }
            catch (Exception) { return 0; } // Never unwind across the native callback.
        }
        return ReadRecord(Decode) switch
        {
            0 => null,
            1 when journal != null => journal,
            _ => throw new InvalidDataException("Invalid power recovery journal.")
        };
    }

    internal static void Save(PowerJournal journal)
    {
        var data = JsonSerializer.SerializeToUtf8Bytes(journal, Format);
        Check(WriteRecord(data, data.Length));
    }

    internal static void DisableOrphan(RegistryKey key) => Complete(Mode.Orphan, key, null);
    internal static void Complete(RegistryKey? key, Action restore) =>
        Complete(key == null ? Mode.JournalOnly : Mode.Temporary, key, restore);

    private static void Complete(Mode mode, RegistryKey? key, Action? restore)
    {
        ExceptionDispatchInfo? failure = null;
        var handle = key?.Handle;
        int error = FinishRecord(mode, handle?.DangerousGetHandle() ?? 0, step =>
        {
            try
            {
                if (step == Cleanup.ClearSecret) LogonSecret.Store(null);
                else if (step == Cleanup.Restore && restore != null) restore();
                else return 0;
                return 1;
            }
            catch (Exception ex) { failure = ExceptionDispatchInfo.Capture(ex); return 0; }
        });
        GC.KeepAlive(handle);
        failure?.Throw();
        Check(error);
    }

    private static void Check(int error)
    {
        if (error != 0) throw new IOException("Cannot update the power recovery journal.", new System.ComponentModel.Win32Exception(error));
    }
}
#endif
