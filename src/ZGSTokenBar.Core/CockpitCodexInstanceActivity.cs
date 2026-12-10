using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Json;

namespace ZGSTokenBar.Core;

internal static class CockpitCodexInstanceActivity
{
    private const long MaximumJsonBytes = 1024 * 1024;
    private const uint SnapshotProcesses = 0x00000002;
    private const uint ProcessQueryLimitedInformation = 0x1000;
    private const int ProcessCommandLineInformation = 60;
    private const int MaximumCommandLineBufferBytes = 65536;
    private static readonly nint InvalidHandleValue = new(-1);
    private static readonly HashSet<string> ActiveProcessNames =
        new(StringComparer.OrdinalIgnoreCase)
        {
            "ChatGPT",
            "codex",
            "codex-cli",
        };

    internal static IReadOnlySet<string>? ReadActiveAccountIds(
        string home,
        Func<int, bool>? processIsActive = null,
        Func<IReadOnlyList<ProcessEntry>>? processSnapshot = null)
    {
        try
        {
            var path = Path.Combine(home, "codex_instances.json");
            var file = new FileInfo(path);
            if (!file.Exists || file.Length is <= 0 or > MaximumJsonBytes) return null;

            using var document = JsonDocument.Parse(File.ReadAllText(path));
            var root = document.RootElement;
            var bindings = new List<(string? AccountId, int? ProcessId, bool IsDefault)>();
            if (root.TryGetProperty("instances", out var instances)
                && instances.ValueKind == JsonValueKind.Array)
            {
                foreach (var instance in instances.EnumerateArray())
                {
                    bindings.Add((
                        instance.StringProperty("bindAccountId"),
                        ProcessId(instance.StringProperty("lastPid"), instance),
                        false));
                }
            }

            if (root.TryGetProperty("defaultSettings", out var defaults)
                && defaults.ValueKind == JsonValueKind.Object)
            {
                bindings.Add((
                    defaults.StringProperty("bindAccountId"),
                    ProcessId(defaults.StringProperty("lastPid"), defaults),
                    true));
            }

            return SelectActiveAccountIds(
                bindings,
                processIsActive ?? IsActiveProcess,
                processSnapshot ?? ReadProcessSnapshot);
        }
        catch
        {
            return null;
        }
    }

    internal static IReadOnlyList<CockpitCodexRolloutSource> ReadRolloutSources() =>
        ReadRolloutSources(Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
            ".antigravity_cockpit"));

    internal static IReadOnlyList<CockpitCodexRolloutSource> ReadRolloutSources(string home) =>
        ReadInstanceDirectories(home)
            .Where(source => !string.IsNullOrWhiteSpace(source.AccountId))
            .Select(source => new CockpitCodexRolloutSource(source.AccountId!,
                CodexQuotaService.StableCardKey($"cockpit:{source.AccountId}"), source.CodexHome))
            .GroupBy(source => source.CardKey, StringComparer.Ordinal)
            .Select(group => group.First())
            .OrderBy(source => source.CardKey, StringComparer.Ordinal)
            .ToArray();

    internal static IReadOnlyList<string> ReadTokenUsageHomes(string? home = null) =>
        ReadInstanceDirectories(home ?? Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".antigravity_cockpit"))
            .Select(source => source.CodexHome)
            .Distinct(StringComparer.OrdinalIgnoreCase)
            .ToArray();

    internal static IReadOnlyDictionary<string, string> ReadHomeAccountIds(
        string? home = null,
        string? defaultCodexHome = null)
    {
        var cockpitHome = home ?? Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".antigravity_cockpit");
        var result = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        var resolvedDefault = NormalizeDirectory(defaultCodexHome ?? CodexQuotaService.CodexHome());
        try
        {
            var path = Path.Combine(cockpitHome, "codex_instances.json");
            var file = new FileInfo(path);
            if (file.Exists && file.Length is > 0 and <= MaximumJsonBytes)
            {
                using var document = JsonDocument.Parse(File.ReadAllText(path));
                if (document.RootElement.TryGetProperty("defaultSettings", out var defaults)
                    && defaults.ValueKind == JsonValueKind.Object
                    && defaults.StringProperty("bindAccountId") is { Length: > 0 } defaultAccountId
                    && resolvedDefault is not null)
                {
                    result[resolvedDefault] = defaultAccountId;
                }
            }
        }
        catch
        {
            // Keep partial instance mappings if codex_instances.json cannot be parsed.
        }

        foreach (var (accountId, codexHome) in ReadInstanceDirectories(cockpitHome))
        {
            if (string.IsNullOrWhiteSpace(accountId)) continue;
            if (NormalizeDirectory(codexHome) is { } normalized) result[normalized] = accountId;
        }

        if (resolvedDefault is not null
            && !result.ContainsKey(resolvedDefault)
            && TryResolveDefaultHomeAccountId(cockpitHome, resolvedDefault) is { Length: > 0 } fallbackAccountId)
        {
            result[resolvedDefault] = fallbackAccountId;
        }

        return result;
    }

    private static string? TryResolveDefaultHomeAccountId(string cockpitHome, string defaultCodexHome)
    {
        string? authAccountId = null;
        string? authEmail = null;
        try
        {
            var authPath = Path.Combine(defaultCodexHome, "auth.json");
            var authFile = new FileInfo(authPath);
            if (authFile.Exists && authFile.Length is > 0 and <= MaximumJsonBytes)
            {
                using var document = JsonDocument.Parse(File.ReadAllText(authPath));
                var root = document.RootElement;
                var tokens = root.ObjectProperty("tokens");
                var accessToken = tokens?.StringProperty("access_token");
                var idToken = tokens?.StringProperty("id_token");
                authAccountId = tokens?.StringProperty("account_id")
                    ?? root.StringProperty("account_id")
                    ?? OpenAiAccountId(idToken)
                    ?? OpenAiAccountId(accessToken);
                authEmail = tokens?.StringProperty("email")
                    ?? root.StringProperty("email")
                    ?? CredentialSupport.JwtString(idToken, "email")
                    ?? CredentialSupport.JwtString(accessToken, "email");
            }
        }
        catch
        {
            // Fall back to Cockpit's index if auth.json is unreadable.
        }

        try
        {
            var indexPath = Path.Combine(cockpitHome, "codex_accounts.json");
            var indexFile = new FileInfo(indexPath);
            if (indexFile.Exists && indexFile.Length is > 0 and <= MaximumJsonBytes)
            {
                using var index = JsonDocument.Parse(File.ReadAllText(indexPath));
                if (index.RootElement.TryGetProperty("accounts", out var items)
                    && items.ValueKind == JsonValueKind.Array)
                {
                    foreach (var item in items.EnumerateArray())
                    {
                        var id = item.StringProperty("id");
                        if (string.IsNullOrWhiteSpace(id)) continue;
                        if (!string.IsNullOrWhiteSpace(authAccountId)
                            && (string.Equals(id, authAccountId, StringComparison.Ordinal)
                                || string.Equals(item.StringProperty("account_id"), authAccountId, StringComparison.Ordinal)))
                        {
                            return id;
                        }
                        if (!string.IsNullOrWhiteSpace(authEmail)
                            && string.Equals(item.StringProperty("email"), authEmail, StringComparison.OrdinalIgnoreCase))
                        {
                            return id;
                        }
                    }
                }
                if (string.IsNullOrWhiteSpace(authAccountId)
                    && index.RootElement.StringProperty("current_account_id") is { Length: > 0 } currentId)
                {
                    return currentId;
                }
            }
        }
        catch
        {
            // Keep auth.json account_id fallback if Cockpit's index cannot be read.
        }

        return string.IsNullOrWhiteSpace(authAccountId) ? null : authAccountId;
    }

    private static string? OpenAiAccountId(string? token) =>
        CredentialSupport.JwtNestedString(token, "https://api.openai.com/auth", "chatgpt_account_id")
        ?? CredentialSupport.JwtString(
            token,
            "chatgpt_account_id",
            "https://api.openai.com/auth.chatgpt_account_id");

    internal static string? NormalizeDirectory(string? path)
    {
        if (string.IsNullOrWhiteSpace(path)) return null;
        try
        {
            return Path.GetFullPath(path).TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
        }
        catch
        {
            return null;
        }
    }

    private static IReadOnlyList<(string? AccountId, string CodexHome)> ReadInstanceDirectories(string home)
    {
        try
        {
            var path = Path.Combine(home, "codex_instances.json");
            var file = new FileInfo(path);
            if (!file.Exists || file.Length is <= 0 or > MaximumJsonBytes) return [];

            var instancesRoot = Path.GetFullPath(Path.Combine(home, "instances", "codex"));
            var rootPrefix = instancesRoot.TrimEnd(
                Path.DirectorySeparatorChar,
                Path.AltDirectorySeparatorChar) + Path.DirectorySeparatorChar;
            using var document = JsonDocument.Parse(File.ReadAllText(path));
            if (!document.RootElement.TryGetProperty("instances", out var instances)
                || instances.ValueKind != JsonValueKind.Array)
            {
                return [];
            }

            var result = new List<(string? AccountId, string CodexHome)>();
            foreach (var instance in instances.EnumerateArray())
            {
                var accountId = instance.StringProperty("bindAccountId");
                var configuredDirectory = instance.StringProperty("userDataDir");
                if (string.IsNullOrWhiteSpace(configuredDirectory))
                {
                    continue;
                }

                try
                {
                    var directory = Path.GetFullPath(configuredDirectory);
                    if (!directory.StartsWith(rootPrefix, StringComparison.OrdinalIgnoreCase)
                        || !Directory.Exists(directory)
                        || ContainsReparsePoint(instancesRoot, directory)) continue;
                    result.Add((accountId, directory));
                }
                catch (Exception exception) when (exception is ArgumentException or NotSupportedException or IOException or UnauthorizedAccessException)
                {
                    // One invalid instance must not hide the remaining registered directories.
                }
            }

            return result;
        }
        catch
        {
            return [];
        }
    }

    private static bool ContainsReparsePoint(string root, string directory)
    {
        var current = new DirectoryInfo(directory);
        while (true)
        {
            if ((current.Attributes & FileAttributes.ReparsePoint) != 0) return true;
            if (string.Equals(current.FullName, root, StringComparison.OrdinalIgnoreCase)) return false;
            current = current.Parent;
            if (current is null) return true;
        }
    }

    internal static IReadOnlySet<string> SelectActiveAccountIds(
        IEnumerable<(string? AccountId, int? ProcessId)> bindings,
        Func<int, bool> processIsActive) => SelectActiveAccountIds(
            bindings.Select(binding => (binding.AccountId, binding.ProcessId, false)),
            processIsActive,
            () => []);

    internal static IReadOnlySet<string> SelectActiveAccountIds(
        IEnumerable<(string? AccountId, int? ProcessId, bool IsDefault)> bindings,
        Func<int, bool> processIsActive,
        Func<IReadOnlyList<ProcessEntry>> processSnapshot)
    {
        var candidates = bindings
            .Where(binding => !string.IsNullOrWhiteSpace(binding.AccountId))
            .ToArray();
        var activeProcessIds = candidates
            .Where(binding => binding.ProcessId is > 0)
            .Select(binding => binding.ProcessId!.Value)
            .Distinct()
            .Where(processIsActive)
            .ToHashSet();
        var activeAccountIds = candidates
            .Where(binding => binding.ProcessId is > 0
                && activeProcessIds.Contains(binding.ProcessId.Value))
            .Select(binding => binding.AccountId!)
            .ToHashSet(StringComparer.Ordinal);

        var defaultBinding = candidates.FirstOrDefault(binding => binding.IsDefault);
        if (string.IsNullOrWhiteSpace(defaultBinding.AccountId)
            || activeAccountIds.Contains(defaultBinding.AccountId))
        {
            return activeAccountIds;
        }

        // The default API-key service is not a desktop Codex instance. Do not
        // infer it from an unrelated active ChatGPT root process.
        if (defaultBinding.AccountId.StartsWith("codex_apikey_", StringComparison.OrdinalIgnoreCase))
        {
            return activeAccountIds;
        }

        var processes = processSnapshot();
        var activeProcesses = processes
            .Where(process => ActiveProcessNames.Contains(process.ProcessName))
            .ToDictionary(process => process.ProcessId);
        var activeRootCount = activeProcesses.Values.Count(process =>
            !activeProcesses.ContainsKey(process.ParentProcessId));
        var activeManagedProcessCount = candidates
            .Where(binding => !binding.IsDefault
                && binding.ProcessId is > 0
                && activeProcessIds.Contains(binding.ProcessId.Value))
            .Select(binding => binding.ProcessId!.Value)
            .Distinct()
            .Count();
        if (activeRootCount > activeManagedProcessCount)
        {
            activeAccountIds.Add(defaultBinding.AccountId);
        }

        return activeAccountIds;
    }

    private static int? ProcessId(string? value, JsonElement item)
    {
        if (item.TryGetProperty("lastPid", out var property))
        {
            if (property.ValueKind == JsonValueKind.Number && property.TryGetInt32(out var number))
            {
                return number;
            }

            if (property.ValueKind == JsonValueKind.String
                && int.TryParse(property.GetString(), out var parsed))
            {
                return parsed;
            }
        }

        return int.TryParse(value, out var fallback) ? fallback : null;
    }

    private static bool IsActiveProcess(int processId)
    {
        try
        {
            using var process = Process.GetProcessById(processId);
            return ActiveProcessNames.Contains(process.ProcessName);
        }
        catch
        {
            return false;
        }
    }

    private static IReadOnlyList<ProcessEntry> ReadProcessSnapshot()
    {
        var snapshot = CreateToolhelp32Snapshot(SnapshotProcesses, 0);
        if (snapshot == 0 || snapshot == InvalidHandleValue) return [];

        try
        {
            var result = new List<ProcessEntry>();
            var entry = new ProcessEntry32
            {
                Size = (uint)Marshal.SizeOf<ProcessEntry32>(),
            };
            if (!Process32First(snapshot, ref entry)) return result;

            do
            {
                var processName = Path.GetFileNameWithoutExtension(entry.ExecutableFile);
                if (ActiveProcessNames.Contains(processName))
                {
                    result.Add(new ProcessEntry(
                        (int)entry.ProcessId,
                        (int)entry.ParentProcessId,
                        processName));
                }
            }
            while (Process32Next(snapshot, ref entry));

            return result;
        }
        finally
        {
            CloseHandle(snapshot);
        }
    }

    /// <summary>
    /// Adds the names (without extension) of running processes that appear in
    /// <paramref name="wanted"/> to <paramref name="found"/>. A Toolhelp snapshot reads only
    /// names, unlike <see cref="System.Diagnostics.Process.GetProcesses()"/>, which also
    /// materialises every thread of every process. Returns false if the snapshot fails.
    /// </summary>
    internal static bool TryReadRunningProcessNames(IReadOnlySet<string> wanted, ISet<string> found, int ignoredParentProcessId = 0)
    {
        if (!TryReadProcessEntries(out var processes)) return false;
        var byId = processes.ToDictionary(process => process.ProcessId);
        foreach (var process in processes)
            if (wanted.Contains(process.ProcessName)
                && (ignoredParentProcessId == 0 || !IsDescendantOf(process.ProcessId, ignoredParentProcessId, byId)))
                found.Add(process.ProcessName);
        return true;
    }

    internal static bool IsDescendantOf(int processId, int ancestorId, IReadOnlyDictionary<int, ProcessEntry> processes)
    {
        var seen = new HashSet<int>();
        while (processId != 0 && seen.Add(processId) && processes.TryGetValue(processId, out var process))
        {
            if (processId == ancestorId || process.ParentProcessId == ancestorId) return true;
            processId = process.ParentProcessId;
        }
        return false;
    }

    internal static IReadOnlyList<string> ReadActiveProcessCommandLines()
    {
        if (!OperatingSystem.IsWindows()) return [];
        if (!TryReadProcessEntries(out var processes)) return [];

        var commandLines = new List<string>();
        foreach (var process in processes)
        {
            if (!ActiveProcessNames.Contains(process.ProcessName)) continue;
            if (TryReadProcessCommandLine(process.ProcessId) is { Length: > 0 } commandLine)
            {
                commandLines.Add(commandLine);
            }
        }

        return commandLines;
    }

    internal static string? TryReadProcessCommandLine(int processId)
    {
        var handle = OpenProcess(ProcessQueryLimitedInformation, false, (uint)processId);
        if (handle == 0) return null;

        try
        {
            _ = NtQueryInformationProcess(handle, ProcessCommandLineInformation, 0, 0, out var needed);
            if (needed <= 0 || needed > MaximumCommandLineBufferBytes) return null;

            var buffer = Marshal.AllocHGlobal(needed);
            try
            {
                var status = NtQueryInformationProcess(handle, ProcessCommandLineInformation, buffer, needed, out _);
                if (status != 0) return null;

                var value = Marshal.PtrToStructure<UnicodeString>(buffer);
                if (value.Buffer == 0 || value.Length == 0) return null;
                return Marshal.PtrToStringUni(value.Buffer, value.Length / 2);
            }
            finally
            {
                Marshal.FreeHGlobal(buffer);
            }
        }
        catch
        {
            return null;
        }
        finally
        {
            CloseHandle(handle);
        }
    }

    internal static bool TryReadProcessEntries(out IReadOnlyList<ProcessEntry> processes)
    {
        processes = [];
        if (!OperatingSystem.IsWindows()) return false;
        var snapshot = CreateToolhelp32Snapshot(SnapshotProcesses, 0);
        if (snapshot == 0 || snapshot == InvalidHandleValue) return false;
        try
        {
            var result = new List<ProcessEntry>();
            var entry = new ProcessEntry32 { Size = (uint)Marshal.SizeOf<ProcessEntry32>() };
            if (!Process32First(snapshot, ref entry)) return false;
            do
            {
                result.Add(new((int)entry.ProcessId, (int)entry.ParentProcessId,
                    Path.GetFileNameWithoutExtension(entry.ExecutableFile)));
            }
            while (Process32Next(snapshot, ref entry));
            processes = result;
            return true;
        }
        finally
        {
            CloseHandle(snapshot);
        }
    }

    internal readonly record struct ProcessEntry(
        int ProcessId,
        int ParentProcessId,
        string ProcessName);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct ProcessEntry32
    {
        public uint Size;
        public uint UsageCount;
        public uint ProcessId;
        public nuint DefaultHeapId;
        public uint ModuleId;
        public uint ThreadCount;
        public uint ParentProcessId;
        public int BasePriority;
        public uint Flags;

        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string ExecutableFile;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern nint CreateToolhelp32Snapshot(uint flags, uint processId);

    [DllImport("kernel32.dll", EntryPoint = "Process32FirstW", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool Process32First(nint snapshot, ref ProcessEntry32 entry);

    [DllImport("kernel32.dll", EntryPoint = "Process32NextW", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool Process32Next(nint snapshot, ref ProcessEntry32 entry);

    [StructLayout(LayoutKind.Sequential)]
    private struct UnicodeString
    {
        public ushort Length;
        public ushort MaximumLength;
        public nint Buffer;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern nint OpenProcess(uint desiredAccess, [MarshalAs(UnmanagedType.Bool)] bool inheritHandle, uint processId);

    [DllImport("ntdll.dll")]
    private static extern int NtQueryInformationProcess(nint processHandle, int processInformationClass, nint processInformation, int processInformationLength, out int returnLength);

    [DllImport("kernel32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CloseHandle(nint handle);
}

internal sealed record CockpitCodexRolloutSource(
    string AccountId,
    string CardKey,
    string CodexHome);
