using System.Buffers.Binary;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace ZGSTokenBar.Core;

// The unprivileged NTFS journal supplies file IDs, including the first buffered write
// before a writer closes. Keep only records belonging to the observed project tree.
internal sealed class ClaudeChangeJournal : IDisposable
{
    private const uint QueryJournal = 0x900f4;
    private const uint ReadUnprivilegedJournal = 0x903ab;
    private const uint DataOrMetadata = 0x7 /* data overwrite/extend/truncate */ | NamespaceChanges | 0x8000 /* basic info */ | 0x80000000 /* close */;
    private const uint NamespaceChanges = 0x100 | 0x200 | 0x1000 | 0x2000 | 0x10000 | 0x100000;
    private readonly SafeFileHandle _volume;
    private readonly byte[] _buffer = new byte[64 * 1024];
    private ulong _journalId;
    private long _cursor;

    private readonly uint _volumeSerial;

    private ClaudeChangeJournal(SafeFileHandle volume, uint serial) => (_volume, _volumeSerial) = (volume, serial);

    internal static ClaudeChangeJournal? Open(string root)
    {
        if (!OperatingSystem.IsWindows() || Path.GetPathRoot(root) is not { Length: 3 } volumeRoot) return null;
        try
        {
            if (!new DriveInfo(volumeRoot).DriveFormat.Equals("NTFS", StringComparison.OrdinalIgnoreCase)) return null;
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException) { return null; }
        var handle = OpenAttributes(volumeRoot);
        if (!handle.IsInvalid && GetFileInformationByHandle(handle, out var info))
            return new ClaudeChangeJournal(handle, info.VolumeSerial);
        handle.Dispose();
        return null;
    }

    internal bool Reset()
    {
        if (!Query(out _journalId, out _, out _cursor)) return false;
        return true;
    }

    // False requests a fresh census. Capture the high watermark before enumeration
    // so changes racing a rebuild are still seen on the following poll.
    internal bool Read(HashSet<ulong> directories, HashSet<ulong> changed)
    {
        if (!Query(out var id, out var first, out var end) || id != _journalId || _cursor < first || _cursor > end)
            return false;
        var request = new ReadRequest { JournalId = id, ReasonMask = DataOrMetadata, MinVersion = 2, MaxVersion = 3 };
        for (var page = 0; _cursor < end; page++)
        {
            if (page == 32) return false;
            request.Start = _cursor;
            if (!ReadControl(_volume, ReadUnprivilegedJournal, ref request, Marshal.SizeOf<ReadRequest>(),
                    _buffer, _buffer.Length, out var count, 0) || count < 8) return false;
            var data = _buffer.AsSpan(0, count);
            var next = BinaryPrimitives.ReadInt64LittleEndian(data);
            if (next <= _cursor) return false;
            for (var offset = 8; offset < count;)
            {
                var record = data[offset..];
                if (record.Length < 8) return false;
                var length = BinaryPrimitives.ReadInt32LittleEndian(record);
                var version = BinaryPrimitives.ReadUInt16LittleEndian(record[4..]);
                if (version is not (2 or 3) || length > record.Length || length < (version == 2 ? 60 : 76)) return false;
                record = record[..length];
                // NTFS file references fit in 64 bits. Other record formats use the polling fallback.
                if (version == 3 && (BinaryPrimitives.ReadUInt64LittleEndian(record[16..]) != 0
                    || BinaryPrimitives.ReadUInt64LittleEndian(record[32..]) != 0)) return false;
                var file = BinaryPrimitives.ReadUInt64LittleEndian(record[8..]);
                var parent = BinaryPrimitives.ReadUInt64LittleEndian(record[(version == 2 ? 16 : 24)..]);
                if (directories.Contains(parent) || directories.Contains(file))
                {
                    var reason = BinaryPrimitives.ReadUInt32LittleEndian(record[(version == 2 ? 40 : 56)..]);
                    if ((reason & NamespaceChanges) != 0) return false;
                    changed.Add(file);
                }
                offset += length;
            }
            _cursor = next;
        }
        return true;
    }

    private bool Query(out ulong id, out long first, out long end)
    {
        id = 0; first = end = 0;
        if (!QueryControl(_volume, QueryJournal, 0, 0, _buffer, _buffer.Length, out var size, 0) || size < 24)
            return false;
        id = BinaryPrimitives.ReadUInt64LittleEndian(_buffer);
        first = BinaryPrimitives.ReadInt64LittleEndian(_buffer.AsSpan(8));
        end = BinaryPrimitives.ReadInt64LittleEndian(_buffer.AsSpan(16));
        return true;
    }

    internal bool TryStat(string path, bool directory, out ulong id, out long length, out long ticks, out bool inUse)
    {
        id = 0; length = ticks = 0; inUse = false;
        if (!directory) inUse = MayHaveOpenHandle(path);
        using var handle = OpenAttributes(path);
        if (handle.IsInvalid || !GetFileInformationByHandle(handle, out var info) || info.VolumeSerial != _volumeSerial) return false;
        id = ((ulong)info.IndexHigh << 32) | info.IndexLow;
        length = ((long)info.SizeHigh << 32) | info.SizeLow;
        var fileTime = ((long)info.WriteHigh << 32) | info.WriteLow;
        if (fileTime < 0 || fileTime > DateTime.MaxValue.Ticks - DateTime.FromFileTimeUtc(0).Ticks) return false;
        ticks = DateTime.FromFileTimeUtc(fileTime).Ticks;
        return id != 0 && (info.Attributes & (uint)FileAttributes.ReparsePoint) == 0;
    }

    private static bool MayHaveOpenHandle(string path)
    {
        // A buffered writer can predate our journal cursor. Ask NTFS whether this
        // file already has an open handle without enumerating system process handles.
        // The attributes-only reservation shares read/write/delete. Release it at
        // once without requesting an oplock or holding any log handle between polls.
        var name = Marshal.AllocHGlobal(Marshal.SizeOf<UnicodeName>());
        try
        {
            if (RtlDosPathNameToNtPathName_U_WithStatus(path, name, 0, 0) != 0) return true;
            try
            {
                var attributes = new ObjectAttributes
                {
                    Length = Marshal.SizeOf<ObjectAttributes>(), Name = name, Flags = 0x40 /* OBJ_CASE_INSENSITIVE */
                };
                var status = NtOpenFile(out var handle, 0x80 /* FILE_READ_ATTRIBUTES */, ref attributes,
                    out _, FileShare.ReadWrite | FileShare.Delete, 0x100000 /* FILE_RESERVE_OPFILTER */);
                handle.Dispose();
                return status != 0;
            }
            finally { RtlFreeUnicodeString(name); }
        }
        finally { Marshal.FreeHGlobal(name); }
    }

    private static SafeFileHandle OpenAttributes(string path) =>
        CreateFile(path, 0x80 /* FILE_READ_ATTRIBUTES */, FileShare.ReadWrite | FileShare.Delete,
            0, FileMode.Open, 0x02000000 /* FILE_FLAG_BACKUP_SEMANTICS */, 0);

    public void Dispose() => _volume.Dispose();

    [StructLayout(LayoutKind.Sequential)]
    private struct ReadRequest
    {
        public long Start;
        public uint ReasonMask, ReturnOnlyOnClose;
        public ulong Timeout, BytesToWaitFor, JournalId;
        public ushort MinVersion, MaxVersion;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct HandleInfo
    {
        public uint Attributes, CreationLow, CreationHigh, AccessLow, AccessHigh, WriteLow, WriteHigh;
        public uint VolumeSerial, SizeHigh, SizeLow, Links, IndexHigh, IndexLow;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct UnicodeName { public ushort Length, Capacity; public nint Buffer; }

    [StructLayout(LayoutKind.Sequential)]
    private struct ObjectAttributes
    {
        public int Length;
        public nint Root, Name;
        public uint Flags;
        public nint Security, QualityOfService;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct IoStatus { public nint Status; public nuint Information; }

    [DllImport("kernel32.dll", EntryPoint = "CreateFileW", CharSet = CharSet.Unicode)]
    private static extern SafeFileHandle CreateFile(string path, uint access, FileShare share, nint security,
        FileMode mode, uint flags, nint template);
    [DllImport("kernel32.dll")]
    private static extern bool GetFileInformationByHandle(SafeFileHandle file, out HandleInfo info);
    [DllImport("kernel32.dll", EntryPoint = "DeviceIoControl")]
    private static extern bool QueryControl(SafeFileHandle file, uint code, nint input, int inputSize,
        [Out] byte[] output, int outputSize, out int count, nint overlapped);
    [DllImport("kernel32.dll", EntryPoint = "DeviceIoControl")]
    private static extern bool ReadControl(SafeFileHandle file, uint code, ref ReadRequest input, int inputSize,
        [Out] byte[] output, int outputSize, out int count, nint overlapped);
    [DllImport("ntdll.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    private static extern int RtlDosPathNameToNtPathName_U_WithStatus(string path, nint name, nint filePart, nint relative);
    [DllImport("ntdll.dll")]
    private static extern void RtlFreeUnicodeString(nint name);
    [DllImport("ntdll.dll")]
    private static extern int NtOpenFile(out SafeFileHandle handle, uint access, ref ObjectAttributes attributes,
        out IoStatus status, FileShare sharing, uint options);
}
