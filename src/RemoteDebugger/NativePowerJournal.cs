#if RD_NATIVE_DESKTOP
using System.Runtime.ExceptionServices;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativePowerJournal
{
    private delegate int Accept(nint bytes, int length);
    private delegate int Read(Accept accept);
    private delegate int Write(byte[] data, int length);
    internal enum Cleanup { Disable = 1, ClearSecret, Restore, ReleaseOwner }
    private delegate int Apply(Cleanup step);
    private delegate int Finish(int once, Apply apply);
    private static readonly Read ReadRecord = NativeSupportBroker.Export<Read>("rd_power_journal_load");
    private static readonly Read ReadSnapshot = NativeSupportBroker.Export<Read>("rd_logon_snapshot");
    private static readonly Write WriteRecord = NativeSupportBroker.Export<Write>("rd_power_journal_save");
    private static readonly Finish FinishRecord = NativeSupportBroker.Export<Finish>("rd_power_journal_finish");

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

    internal static void Complete(bool once, Action<Cleanup> perform)
    {
        ExceptionDispatchInfo? failure = null;
        int error = FinishRecord(once ? 1 : 0, step =>
        {
            try { perform(step); return 1; }
            catch (Exception ex) { failure = ExceptionDispatchInfo.Capture(ex); return 0; }
        });
        failure?.Throw();
        Check(error);
    }

    private static void Check(int error)
    {
        if (error != 0) throw new IOException("Cannot update the power recovery journal.", new System.ComponentModel.Win32Exception(error));
    }
}
#endif
