using System.Diagnostics;
using System.Runtime.InteropServices;

namespace ZGSTokenBar.Core;

public sealed record UsageActivitySnapshot(
    IReadOnlyDictionary<string, bool?> ProviderActivity,
    IReadOnlySet<string>? ActiveAntigravityIdentities);

public static class ProviderProcessActivity
{
    private const int GwlExStyle = -20;
    private const uint GwOwner = 4;
    private const long WsExToolWindow = 0x00000080L;
    private const int MinimumVisibleWindowWidth = 48;
    private const int MinimumVisibleWindowHeight = 24;

    private static readonly IReadOnlyDictionary<ProviderKind, string[]> ProcessNames =
        new Dictionary<ProviderKind, string[]>
        {
            [ProviderKind.Claude] = ProviderCatalog.Find(UsageProviderIds.Claude)!.ActivityProcessNames.ToArray(),
            [ProviderKind.Codex] = ProviderCatalog.Find(UsageProviderIds.Codex)!.ActivityProcessNames.ToArray(),
        };

    private static readonly HashSet<string> WatchedNames =
        ProcessNames.Values.SelectMany(names => names).ToHashSet(StringComparer.OrdinalIgnoreCase);

    /// <summary>A single read-only process + visible-window snapshot serves every provider. Unknown is not idle.</summary>
    public static UsageActivitySnapshot DetectUsageActivitySnapshot()
    {
        try
        {
            var processes = CockpitCodexInstanceActivity.TryReadProcessEntries(out var entries) ? entries : null;
            var visiblePids = processes is not null && TryReadVisibleWindowProcessIds(out var pids) ? pids : null;
            var observerId = Environment.ProcessId;
            return new(
                FromProcessSnapshot(processes, observerId, visiblePids),
                AntigravityInstanceActivity.FromProcessSnapshot(processes, observerId, visiblePids));
        }
        catch
        {
            return new(FromProcessSnapshot(null, Environment.ProcessId), null);
        }
    }

    /// <summary>A single read-only process snapshot serves every provider. Unknown is not idle.</summary>
    public static IReadOnlyDictionary<string, bool?> DetectUsageProviderActivity() =>
        DetectUsageActivitySnapshot().ProviderActivity;

    internal static IReadOnlyDictionary<string, bool?> FromProcessSnapshot(
        IReadOnlyList<CockpitCodexInstanceActivity.ProcessEntry>? processes,
        int observerId,
        IReadOnlySet<int>? visibleWindowProcessIds = null)
    {
        var allNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var visibleDesktopNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        if (processes is not null)
        {
            var byId = new Dictionary<int, CockpitCodexInstanceActivity.ProcessEntry>(processes.Count);
            foreach (var process in processes)
                byId.TryAdd(process.ProcessId, process);

            var visibleTrees = CollectVisibleProcessTree(byId, visibleWindowProcessIds);

            foreach (var process in processes)
            {
                if (CockpitCodexInstanceActivity.IsDescendantOf(process.ProcessId, observerId, byId)) continue;
                allNames.Add(process.ProcessName);
                if (visibleTrees is null || visibleTrees.Contains(process.ProcessId))
                    visibleDesktopNames.Add(process.ProcessName);
            }
        }

        return ProviderCatalog.All.ToDictionary(provider => provider.Id, provider =>
        {
            if (processes is null || provider.ActivityProcessNames.Count == 0) return (bool?)null;
            var desktopOnly = provider.DesktopWindowProcessNames.Count > 0
                ? new HashSet<string>(provider.DesktopWindowProcessNames, StringComparer.OrdinalIgnoreCase)
                : null;
            foreach (var name in provider.ActivityProcessNames)
            {
                if (desktopOnly is not null && desktopOnly.Contains(name))
                {
                    if (visibleDesktopNames.Contains(name)) return true;
                }
                else if (allNames.Contains(name))
                {
                    return true;
                }
            }
            return false;
        }, StringComparer.Ordinal);
    }

    internal static HashSet<int>? CollectVisibleProcessTree(
        IReadOnlyDictionary<int, CockpitCodexInstanceActivity.ProcessEntry> byId,
        IReadOnlySet<int>? visibleWindowProcessIds)
    {
        if (visibleWindowProcessIds is null) return null;
        var visibleTrees = new HashSet<int>();
        foreach (var pid in visibleWindowProcessIds)
        {
            var ownerName = byId.TryGetValue(pid, out var root) ? root.ProcessName : null;
            var current = pid;
            var guard = 0;
            while (current != 0 && guard++ < 64)
            {
                if (!byId.TryGetValue(current, out var entry))
                {
                    visibleTrees.Add(current);
                    break;
                }
                if (ownerName is not null && !string.Equals(entry.ProcessName, ownerName, StringComparison.OrdinalIgnoreCase))
                    break;
                if (!visibleTrees.Add(current)) break;
                current = entry.ParentProcessId;
            }
        }
        return visibleTrees;
    }

    internal static bool TryReadVisibleWindowProcessIds(out IReadOnlySet<int> processIds)
    {
        var pids = new HashSet<int>();
        processIds = pids;
        if (!OperatingSystem.IsWindows()) return false;
        try
        {
            return EnumWindows((hwnd, lParam) =>
            {
                if (IsVisibleTopLevelAppWindow(hwnd))
                {
                    _ = GetWindowThreadProcessId(hwnd, out var pid);
                    if (pid != 0) pids.Add((int)pid);
                }
                return true;
            }, 0);
        }
        catch
        {
            return false;
        }
    }

    private static bool IsVisibleTopLevelAppWindow(nint hwnd)
    {
        if (!IsWindowVisible(hwnd)) return false;
        if (GetWindow(hwnd, GwOwner) != 0) return false;
        if ((GetWindowLongPtr(hwnd, GwlExStyle).ToInt64() & WsExToolWindow) != 0) return false;
        if (!GetWindowRect(hwnd, out var rect)) return false;
        return rect.Right - rect.Left >= MinimumVisibleWindowWidth
            && rect.Bottom - rect.Top >= MinimumVisibleWindowHeight;
    }

    public static IReadOnlySet<ProviderKind> DetectActiveProviders()
    {
        try
        {
            var runningNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            if (CockpitCodexInstanceActivity.TryReadRunningProcessNames(WatchedNames, runningNames))
                return DetectFromProcessNames(runningNames);
            foreach (var process in Process.GetProcesses())
            {
                using (process)
                {
                    try
                    {
                        runningNames.Add(process.ProcessName);
                    }
                    catch
                    {
                        // A process can exit between enumeration and name lookup.
                    }
                }
            }

            return ProcessNames
                .Where(pair => pair.Value.Any(runningNames.Contains))
                .Select(pair => pair.Key)
                .ToHashSet();
        }
        catch
        {
            // A process probe failure must not hide a user's configured providers.
            return Enum.GetValues<ProviderKind>().ToHashSet();
        }
    }

    internal static IReadOnlySet<ProviderKind> DetectFromProcessNames(IEnumerable<string> processNames)
    {
        var runningNames = processNames.ToHashSet(StringComparer.OrdinalIgnoreCase);
        return ProcessNames
            .Where(pair => pair.Value.Any(runningNames.Contains))
            .Select(pair => pair.Key)
            .ToHashSet();
    }

    private delegate bool EnumWindowsProc(nint hwnd, nint lParam);

    [StructLayout(LayoutKind.Sequential)]
    private struct NativeRect
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool EnumWindows(EnumWindowsProc callback, nint lParam);

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool IsWindowVisible(nint hwnd);

    [DllImport("user32.dll")]
    private static extern nint GetWindow(nint hwnd, uint command);

    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")]
    private static extern nint GetWindowLongPtr(nint hwnd, int index);

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetWindowRect(nint hwnd, out NativeRect rect);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(nint hwnd, out uint processId);
}
