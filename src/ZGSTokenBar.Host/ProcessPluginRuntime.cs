using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

namespace ZGSTokenBar.Host;

internal sealed record ContainedPluginProcess(
    Process Process,
    WindowsJobObject Job,
    FileStream StandardInput,
    FileStream StandardOutput,
    StreamReader StandardError);

internal sealed class WindowsJobObject : IDisposable
{
    private const uint JobObjectExtendedLimitInformationClass = 9;
    private const uint JobObjectLimitKillOnJobClose = 0x00002000;
    private const uint HandleFlagInherit = 0x00000001;
    private const uint StartfUseStdHandles = 0x00000100;
    private const uint CreateSuspended = 0x00000004;
    private const uint CreateUnicodeEnvironment = 0x00000400;
    private const uint ExtendedStartupInfoPresent = 0x00080000;
    private const uint CreateNoWindow = 0x08000000;
    private const nint ProcThreadAttributeHandleList = 0x00020002;
    private const uint PipeAccessInbound = 0x00000001;
    private const uint PipeAccessOutbound = 0x00000002;
    private const uint FileFlagFirstPipeInstance = 0x00080000;
    private const uint FileFlagOverlapped = 0x40000000;
    private const uint PipeTypeByte = 0x00000000;
    private const uint PipeReadModeByte = 0x00000000;
    private const uint PipeWait = 0x00000000;
    private const uint PipeRejectRemoteClients = 0x00000008;
    private const uint GenericRead = 0x80000000;
    private const uint GenericWrite = 0x40000000;
    private const uint OpenExisting = 3;
    private const uint FileAttributeNormal = 0x00000080;
    private static readonly nint InvalidHandleValue = new(-1);
    private nint _handle;

    private WindowsJobObject(nint handle)
    {
        _handle = handle;
    }

    public static ContainedPluginProcess LaunchContained(
        string entrypoint,
        string workingDirectory,
        IReadOnlyDictionary<string, string> environment,
        out bool createdProcess)
    {
        createdProcess = false;
        if (!OperatingSystem.IsWindows()) throw new PlatformNotSupportedException();

        nint childStdinRead = 0, parentStdinWrite = 0;
        nint parentStdoutRead = 0, childStdoutWrite = 0;
        nint parentStderrRead = 0, childStderrWrite = 0;
        nint attributeList = 0, handleListBuffer = 0;
        var attributeListInitialized = false;
        var processInfo = default(ProcessInformation);
        GCHandle environmentHandle = default;
        GCHandle commandLineHandle = default;
        WindowsJobObject? job = null;
        Process? process = null;
        FileStream? stdinStream = null;
        FileStream? stdoutStream = null;
        StreamReader? stderrReader = null;

        try
        {
            CreateInheritedPipe(out childStdinRead, out parentStdinWrite, inheritReadEnd: true);
            CreateInheritedPipe(out parentStdoutRead, out childStdoutWrite, inheritReadEnd: false);
            CreateInheritedPipe(out parentStderrRead, out childStderrWrite, inheritReadEnd: false);

            nint attributeListSize = 0;
            InitializeProcThreadAttributeList(0, 1, 0, ref attributeListSize);
            if (attributeListSize <= 0) throw new Win32Exception(Marshal.GetLastWin32Error());
            attributeList = Marshal.AllocHGlobal(attributeListSize);
            if (!InitializeProcThreadAttributeList(attributeList, 1, 0, ref attributeListSize))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }
            attributeListInitialized = true;

            handleListBuffer = Marshal.AllocHGlobal(nint.Size * 3);
            Marshal.WriteIntPtr(handleListBuffer, 0, childStdinRead);
            Marshal.WriteIntPtr(handleListBuffer, nint.Size, childStdoutWrite);
            Marshal.WriteIntPtr(handleListBuffer, nint.Size * 2, childStderrWrite);
            if (!UpdateProcThreadAttribute(
                    attributeList,
                    0,
                    ProcThreadAttributeHandleList,
                    handleListBuffer,
                    (nuint)(nint.Size * 3),
                    0,
                    0))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }

            var envChars = BuildUnicodeEnvironmentBlock(environment);
            environmentHandle = GCHandle.Alloc(envChars, GCHandleType.Pinned);
            var commandChars = $"\"{entrypoint}\"\0".ToCharArray();
            commandLineHandle = GCHandle.Alloc(commandChars, GCHandleType.Pinned);

            var startup = new StartupInfoEx
            {
                StartupInfo = new StartupInfo
                {
                    Size = Marshal.SizeOf<StartupInfoEx>(),
                    Flags = StartfUseStdHandles,
                    StdInput = childStdinRead,
                    StdOutput = childStdoutWrite,
                    StdError = childStderrWrite,
                },
                AttributeList = attributeList,
            };

            const uint creationFlags = CreateSuspended
                | CreateNoWindow
                | CreateUnicodeEnvironment
                | ExtendedStartupInfoPresent;
            if (!CreateProcessW(
                    entrypoint,
                    commandLineHandle.AddrOfPinnedObject(),
                    0,
                    0,
                    inheritHandles: true,
                    creationFlags,
                    environmentHandle.AddrOfPinnedObject(),
                    workingDirectory,
                    ref startup,
                    out processInfo))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }
            createdProcess = true;

            CloseIfOpen(ref childStdinRead);
            CloseIfOpen(ref childStdoutWrite);
            CloseIfOpen(ref childStderrWrite);

            // Bind the Job Object before resuming the initial thread so no child instruction
            // can spawn an escaping descendant outside the job lifecycle.
            job = AttachHandle(processInfo.ProcessHandle);
            process = Process.GetProcessById(unchecked((int)processInfo.ProcessId));
            process.EnableRaisingEvents = true;

            stdinStream = new FileStream(TakeSafeHandle(ref parentStdinWrite), FileAccess.Write, 4096, isAsync: true);
            stdoutStream = new FileStream(TakeSafeHandle(ref parentStdoutRead), FileAccess.Read, 4096, isAsync: true);
            var stderrStream = new FileStream(TakeSafeHandle(ref parentStderrRead), FileAccess.Read, 4096, isAsync: true);
            stderrReader = new StreamReader(stderrStream, Encoding.UTF8, detectEncodingFromByteOrderMarks: true, 1024, leaveOpen: false);

            if (ResumeThread(processInfo.ThreadHandle) == uint.MaxValue)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }

            var result = new ContainedPluginProcess(process, job, stdinStream, stdoutStream, stderrReader);
            process = null;
            job = null;
            stdinStream = null;
            stdoutStream = null;
            stderrReader = null;
            return result;
        }
        catch
        {
            if (processInfo.ProcessHandle != 0)
            {
                _ = TerminateProcess(processInfo.ProcessHandle, 1);
            }
            stderrReader?.Dispose();
            stdoutStream?.Dispose();
            stdinStream?.Dispose();
            process?.Dispose();
            job?.Dispose();
            throw;
        }
        finally
        {
            if (commandLineHandle.IsAllocated) commandLineHandle.Free();
            if (environmentHandle.IsAllocated) environmentHandle.Free();
            if (attributeListInitialized) DeleteProcThreadAttributeList(attributeList);
            if (handleListBuffer != 0) Marshal.FreeHGlobal(handleListBuffer);
            if (attributeList != 0) Marshal.FreeHGlobal(attributeList);
            CloseIfOpen(ref childStdinRead);
            CloseIfOpen(ref parentStdinWrite);
            CloseIfOpen(ref parentStdoutRead);
            CloseIfOpen(ref childStdoutWrite);
            CloseIfOpen(ref parentStderrRead);
            CloseIfOpen(ref childStderrWrite);
            CloseIfOpen(ref processInfo.ThreadHandle);
            CloseIfOpen(ref processInfo.ProcessHandle);
        }
    }

    public static WindowsJobObject Attach(Process process) => AttachHandle(process.Handle);

    private static WindowsJobObject AttachHandle(nint processHandle)
    {
        if (!OperatingSystem.IsWindows()) throw new PlatformNotSupportedException();
        var handle = CreateJobObject(nint.Zero, null);
        if (handle == nint.Zero) throw new InvalidOperationException();
        var job = new WindowsJobObject(handle);
        try
        {
            var information = new JobObjectExtendedLimitInformation
            {
                BasicLimitInformation = new JobObjectBasicLimitInformation
                {
                    LimitFlags = JobObjectLimitKillOnJobClose,
                },
            };
            var size = Marshal.SizeOf<JobObjectExtendedLimitInformation>();
            var pointer = Marshal.AllocHGlobal(size);
            try
            {
                Marshal.StructureToPtr(information, pointer, false);
                if (!SetInformationJobObject(
                        handle,
                        JobObjectExtendedLimitInformationClass,
                        pointer,
                        (uint)size)
                    || !AssignProcessToJobObject(handle, processHandle))
                {
                    throw new InvalidOperationException();
                }
            }
            finally
            {
                Marshal.FreeHGlobal(pointer);
            }
            return job;
        }
        catch
        {
            job.Dispose();
            throw;
        }
    }

    private static void CreateInheritedPipe(out nint readHandle, out nint writeHandle, bool inheritReadEnd)
    {
        readHandle = 0;
        writeHandle = 0;
        var pipeName = $@"\\.\pipe\ZGSTokenBar.PluginIo.{Environment.ProcessId}.{Guid.NewGuid():N}";
        var parentSecurity = new SecurityAttributes
        {
            Length = Marshal.SizeOf<SecurityAttributes>(),
            InheritHandle = 0,
        };
        var parentOpenMode = (inheritReadEnd ? PipeAccessOutbound : PipeAccessInbound)
            | FileFlagOverlapped
            | FileFlagFirstPipeInstance;
        var parentHandle = CreateNamedPipeW(
            pipeName,
            parentOpenMode,
            PipeTypeByte | PipeReadModeByte | PipeWait | PipeRejectRemoteClients,
            1,
            64 * 1024,
            64 * 1024,
            0,
            ref parentSecurity);
        if (parentHandle == InvalidHandleValue || parentHandle == 0)
        {
            throw new Win32Exception(Marshal.GetLastWin32Error());
        }

        var childSecurity = new SecurityAttributes
        {
            Length = Marshal.SizeOf<SecurityAttributes>(),
            InheritHandle = 1,
        };
        var childHandle = CreateFileW(
            pipeName,
            inheritReadEnd ? GenericRead : GenericWrite,
            0,
            ref childSecurity,
            OpenExisting,
            FileAttributeNormal,
            0);
        if (childHandle == InvalidHandleValue || childHandle == 0)
        {
            var error = Marshal.GetLastWin32Error();
            _ = CloseHandle(parentHandle);
            throw new Win32Exception(error);
        }

        if (!SetHandleInformation(childHandle, HandleFlagInherit, HandleFlagInherit))
        {
            var error = Marshal.GetLastWin32Error();
            _ = CloseHandle(childHandle);
            _ = CloseHandle(parentHandle);
            throw new Win32Exception(error);
        }

        if (inheritReadEnd)
        {
            readHandle = childHandle;
            writeHandle = parentHandle;
        }
        else
        {
            readHandle = parentHandle;
            writeHandle = childHandle;
        }
    }

    private static char[] BuildUnicodeEnvironmentBlock(IReadOnlyDictionary<string, string> environment)
    {
        var builder = new StringBuilder();
        foreach (var pair in environment.OrderBy(entry => entry.Key, StringComparer.OrdinalIgnoreCase))
        {
            if (pair.Key.IndexOf('\0') >= 0 || pair.Value.IndexOf('\0') >= 0 || pair.Key.IndexOf('=') >= 0) continue;
            builder.Append(pair.Key).Append('=').Append(pair.Value).Append('\0');
        }
        if (builder.Length == 0) builder.Append('\0');
        builder.Append('\0');
        return builder.ToString().ToCharArray();
    }

    private static SafeFileHandle TakeSafeHandle(ref nint handle)
    {
        var taken = handle;
        handle = 0;
        return new SafeFileHandle(taken, ownsHandle: true);
    }

    private static void CloseIfOpen(ref nint handle)
    {
        if (handle == 0) return;
        _ = CloseHandle(handle);
        handle = 0;
    }

    public void Dispose()
    {
        var handle = Interlocked.Exchange(ref _handle, nint.Zero);
        if (handle != nint.Zero) CloseHandle(handle);
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct SecurityAttributes
    {
        public int Length;
        public nint SecurityDescriptor;
        public int InheritHandle;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct StartupInfo
    {
        public int Size;
        public nint Reserved;
        public nint Desktop;
        public nint Title;
        public int X;
        public int Y;
        public int XSize;
        public int YSize;
        public int XCountChars;
        public int YCountChars;
        public int FillAttribute;
        public uint Flags;
        public short ShowWindow;
        public short Reserved2;
        public nint Reserved2Ptr;
        public nint StdInput;
        public nint StdOutput;
        public nint StdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct StartupInfoEx
    {
        public StartupInfo StartupInfo;
        public nint AttributeList;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInformation
    {
        public nint ProcessHandle;
        public nint ThreadHandle;
        public uint ProcessId;
        public uint ThreadId;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct IoCounters
    {
        public ulong ReadOperationCount;
        public ulong WriteOperationCount;
        public ulong OtherOperationCount;
        public ulong ReadTransferCount;
        public ulong WriteTransferCount;
        public ulong OtherTransferCount;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct JobObjectBasicLimitInformation
    {
        public long PerProcessUserTimeLimit;
        public long PerJobUserTimeLimit;
        public uint LimitFlags;
        public nuint MinimumWorkingSetSize;
        public nuint MaximumWorkingSetSize;
        public uint ActiveProcessLimit;
        public nuint Affinity;
        public uint PriorityClass;
        public uint SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct JobObjectExtendedLimitInformation
    {
        public JobObjectBasicLimitInformation BasicLimitInformation;
        public IoCounters IoInfo;
        public nuint ProcessMemoryLimit;
        public nuint JobMemoryLimit;
        public nuint PeakProcessMemoryUsed;
        public nuint PeakJobMemoryUsed;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern nint CreateNamedPipeW(
        string name,
        uint openMode,
        uint pipeMode,
        uint maxInstances,
        uint outBufferSize,
        uint inBufferSize,
        uint defaultTimeOut,
        ref SecurityAttributes securityAttributes);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern nint CreateFileW(
        string fileName,
        uint desiredAccess,
        uint shareMode,
        ref SecurityAttributes securityAttributes,
        uint creationDisposition,
        uint flagsAndAttributes,
        nint templateFile);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetHandleInformation(nint handle, uint mask, uint flags);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool InitializeProcThreadAttributeList(
        nint attributeList,
        int attributeCount,
        int flags,
        ref nint size);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool UpdateProcThreadAttribute(
        nint attributeList,
        uint flags,
        nint attribute,
        nint value,
        nuint size,
        nint previousValue,
        nint returnSize);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern void DeleteProcThreadAttributeList(nint attributeList);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcessW(
        string applicationName,
        nint commandLine,
        nint processAttributes,
        nint threadAttributes,
        bool inheritHandles,
        uint creationFlags,
        nint environment,
        string currentDirectory,
        ref StartupInfoEx startupInfo,
        out ProcessInformation processInformation);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint ResumeThread(nint thread);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateProcess(nint process, uint exitCode);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern nint CreateJobObject(nint securityAttributes, string? name);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetInformationJobObject(
        nint job,
        uint informationClass,
        nint information,
        uint informationLength);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool AssignProcessToJobObject(nint job, nint process);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(nint handle);
}
