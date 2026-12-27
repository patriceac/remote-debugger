using System.Reflection.PortableExecutable;
using SevenZip.Compression.LZMA;
using static System.Buffers.Binary.BinaryPrimitives;

namespace RemoteDebugger;

// Inno's loader is asInvoker even for administrator-only packages. Read the
// actual SetupHeader without executing the installer or its compiled script.
// Layout: jrsoftware/issrc tag is-7_0_2, Shared.Struct.pas and Compression.Base.pas.
internal static class InnoScope
{
    private const int Limit = 4 * 1024 * 1024;

    internal static bool SupportsCurrentUser(string path) => InspectCurrentUser(path) == true;

    // Unknown format versions may be independently classified by a trusted
    // package source. Corruption or a failure to decode a known format is a veto.
    internal static bool? InspectCurrentUser(string path)
    {
        try
        {
            using var file = File.OpenRead(path);
            using var pe = new PEReader(file, PEStreamOptions.LeaveOpen);
            var directory = pe.PEHeaders.PEHeader?.ResourceTableDirectory ?? default;
            if (directory.Size is < 64 or > Limit || !pe.PEHeaders.TryGetDirectoryOffset(directory, out int offset))
                return false;
            file.Position = offset;
            var bytes = new byte[directory.Size];
            file.ReadExactly(bytes);
            // RT_RCDATA / SetupLdrOffsetTableResID / exactly one language.
            int item = Resource(bytes, Resource(bytes, Resource(bytes, 0, 10), 11111), null);
            int size = ReadInt32LittleEndian(bytes.AsSpan(item + 4));
            int start = checked(ReadInt32LittleEndian(bytes.AsSpan(item)) - directory.RelativeVirtualAddress);
            ReadOnlySpan<byte> table = bytes.AsSpan(start, size);
            if (!table.StartsWith("rDlPtS"u8)) return false;
            if (size != 64 || ReadInt32LittleEndian(table[12..]) != 2) return null;
            if (!table[..12].SequenceEqual(new byte[] { 114,68,108,80,116,83,205,230,215,123,11,42 }) ||
                Crc(table[..60]) != ReadUInt32LittleEndian(table[60..])) return false;

            long total = ReadInt64LittleEndian(table[16..]);
            long setupExe = ReadInt64LittleEndian(table[24..]);
            long metadata = ReadInt64LittleEndian(table[40..]);
            if (total > file.Length || setupExe >= total || metadata < 0 || metadata > setupExe - 130) return false;
            file.Position = metadata;
            Span<byte> header = stackalloc byte[130];
            file.ReadExactly(header);
            ReadOnlySpan<byte> id = header[..64].TrimEnd((byte)0);
            if (!id.StartsWith("Inno Setup Setup Data ("u8)) return false;
            if (!id.SequenceEqual("Inno Setup Setup Data (7.0.0.3)"u8)) return null;

            // Skip the CRC-prefixed 49-byte encryption record and 9-byte block header.
            long stored = ReadInt64LittleEndian(header[121..]);
            if (header[68] != 0 || header[129] != 1 || stored is < 14 or > Limit ||
                stored > setupExe - file.Position || !Valid(header[64..117]) || !Valid(header[117..])) return false;
            var block = new byte[(int)stored];
            file.ReadExactly(block);
            int length = 0;
            for (int i = 0; i < block.Length; i += 4100)
            {
                var chunk = block.AsSpan(i, Math.Min(4100, block.Length - i));
                if (chunk.Length <= 4 || !Valid(chunk)) return false;
                chunk[4..].CopyTo(block.AsSpan(length));
                length += chunk.Length - 4;
            }

            // Fixed LZMA1 settings, including a 2 MiB dictionary. Reject other
            // settings before passing any attacker-controlled size to the SDK.
            if (block[0] != 0x5d || ReadUInt32LittleEndian(block.AsSpan(1)) != 2 * 1024 * 1024) return false;
            var decoder = new Decoder();
            decoder.SetDecoderProperties(block[..5]);
            using var input = new CompressedInput(block, length);
            using var output = new MemoryStream(new byte[Limit], 0, Limit, true, true);
            decoder.Code(input, output, input.Length, Limit, null);
            return output.Position < Limit && UserMode(output.GetBuffer().AsSpan(0, (int)output.Position));
        }
        catch { return false; }
    }

    private sealed class CompressedInput(byte[] data, int length) : MemoryStream(data, 5, length - 5, false)
    {
        public override int ReadByte() => Position < Length ? base.ReadByte() : throw new EndOfStreamException();
    }

    internal static bool UserMode(ReadOnlySpan<byte> header)
    {
        // 39 Unicode strings and four byte strings are length-prefixed. The
        // packed, fixed part has 143 bytes before the privilege and override flags.
        for (int i = 0; i < 43; i++)
        {
            if (header.Length < 4) return false;
            int length = ReadInt32LittleEndian(header);
            if (length < 0 || length > header.Length - 4 || (i < 39 && length % 2 != 0)) return false;
            header = header[(4 + length)..];
        }
        // The caller always supplies /CURRENTUSER. Inno honors it only with
        // proCommandLine (also enabled by proDialog), otherwise prLowest is required.
        return header.Length >= 166 && header[143] is 2 or 3 && header[144] is 0 or 1 or 3 &&
            (header[143] == 3 || (header[144] & 1) != 0);
    }

    private static int Resource(ReadOnlySpan<byte> section, int offset, int? id)
    {
        var table = section[offset..];
        int count = ReadUInt16LittleEndian(table[12..]) + ReadUInt16LittleEndian(table[14..]);
        if (id == null && count != 1) throw new InvalidDataException();
        int result = -1;
        for (int i = 0; i < count; i++)
        {
            var entry = table[(16 + i * 8)..];
            if (id != null && ReadInt32LittleEndian(entry) != id) continue;
            int target = ReadInt32LittleEndian(entry[4..]);
            if (result != -1 || (target < 0) != id.HasValue) throw new InvalidDataException();
            result = target & int.MaxValue;
        }
        return result >= 0 ? result : throw new InvalidDataException();
    }

    private static bool Valid(ReadOnlySpan<byte> block) => Crc(block[4..]) == ReadUInt32LittleEndian(block);

    private static uint Crc(ReadOnlySpan<byte> data)
    {
        uint crc = uint.MaxValue;
        foreach (byte value in data)
        {
            crc ^= value;
            for (int i = 0; i < 8; i++) crc = (crc >> 1) ^ ((crc & 1) == 0 ? 0u : 0xedb88320u);
        }
        return ~crc;
    }
}
