using System.Text.Json;

namespace ZGSTokenBar.Core;

/// <summary>
/// Resolves which Antigravity account identities (opaque SHA-256 hashes, never raw emails)
/// are actively running across live Antigravity desktop instances and the <c>agy</c> CLI.
/// </summary>
internal static class AntigravityInstanceActivity
{
    private const long MaximumStorageBytes = 1024 * 1024;
    private const string StorageFileName = "app_storage.json";
    private const string LastLoginUsernameKey = "agy.onboarding.lastLoginUsername";

    internal static IReadOnlySet<string>? FromProcessSnapshot(
        IReadOnlyList<CockpitCodexInstanceActivity.ProcessEntry>? processes,
        int observerId,
        IReadOnlySet<int>? visibleWindowProcessIds = null,
        Func<int, string?>? readCommandLine = null,
        string? defaultUserDataDirectory = null,
        Func<string?>? readCliAccount = null)
    {
        if (processes is null) return null;

        var byId = new Dictionary<int, CockpitCodexInstanceActivity.ProcessEntry>(processes.Count);
        foreach (var process in processes)
            byId.TryAdd(process.ProcessId, process);

        var visibleTrees = ProviderProcessActivity.CollectVisibleProcessTree(byId, visibleWindowProcessIds);

        var defaultDir = defaultUserDataDirectory
            ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "Antigravity");
        var commandLineReader = readCommandLine ?? CockpitCodexInstanceActivity.TryReadProcessCommandLine;
        var userDataDirs = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var cliRunning = false;

        foreach (var process in processes)
        {
            if (CockpitCodexInstanceActivity.IsDescendantOf(process.ProcessId, observerId, byId)) continue;

            if (string.Equals(process.ProcessName, "agy", StringComparison.OrdinalIgnoreCase))
            {
                cliRunning = true;
                continue;
            }

            if (!string.Equals(process.ProcessName, "Antigravity", StringComparison.OrdinalIgnoreCase)) continue;
            if (visibleTrees is not null && !visibleTrees.Contains(process.ProcessId)) continue;

            var commandLine = commandLineReader(process.ProcessId);
            // Skip exited or inaccessible processes rather than misattributing a custom profile to defaultDir.
            if (string.IsNullOrWhiteSpace(commandLine)
                || commandLine.Contains("--type=", StringComparison.OrdinalIgnoreCase))
            {
                continue;
            }

            var userDataDir = ExtractUserDataDir(commandLine) ?? defaultDir;
            if (!string.IsNullOrWhiteSpace(userDataDir))
                userDataDirs.Add(userDataDir);
        }

        var activeHashes = new HashSet<string>(StringComparer.Ordinal);
        foreach (var dir in userDataDirs)
        {
            if (TryReadSignedInIdentityHash(dir) is { } hash)
                activeHashes.Add(hash);
        }

        if (cliRunning)
        {
            var cliEmail = readCliAccount is not null
                ? readCliAccount()
                : UsageAccountDirectory.AntigravitySignedInAccount(UsagePaths.Current());
            if (AppSettingsStore.HashUsageIdentity(cliEmail) is { } cliHash)
                activeHashes.Add(cliHash);
        }

        return activeHashes;
    }

    internal static string? ExtractUserDataDir(string? commandLine)
    {
        if (string.IsNullOrWhiteSpace(commandLine)) return null;
        const string flag = "--user-data-dir";
        var index = 0;
        while ((index = commandLine.IndexOf(flag, index, StringComparison.OrdinalIgnoreCase)) >= 0)
        {
            if (index > 0 && !char.IsWhiteSpace(commandLine[index - 1]) && commandLine[index - 1] != '"')
            {
                index += flag.Length;
                continue;
            }
            var after = index + flag.Length;
            if (after >= commandLine.Length) return null;
            var sep = commandLine[after];
            if (sep == '=')
            {
                after++;
            }
            else if (char.IsWhiteSpace(sep))
            {
                while (after < commandLine.Length && char.IsWhiteSpace(commandLine[after])) after++;
            }
            else
            {
                index = after;
                continue;
            }

            if (after >= commandLine.Length) return null;
            if (commandLine[after] == '"')
            {
                var close = commandLine.IndexOf('"', after + 1);
                var value = close > after + 1 ? commandLine[(after + 1)..close] : commandLine[(after + 1)..];
                return string.IsNullOrWhiteSpace(value) ? null : value.Trim();
            }

            var end = after;
            while (end < commandLine.Length && !char.IsWhiteSpace(commandLine[end])) end++;
            var raw = commandLine[after..end].Trim();
            return raw.Length > 0 ? raw : null;
        }

        return null;
    }

    internal static string? TryReadSignedInIdentityHash(string userDataDirectory)
    {
        try
        {
            var path = Path.Combine(userDataDirectory, StorageFileName);
            var info = new FileInfo(path);
            if (!info.Exists || info.Length is <= 0 or > MaximumStorageBytes) return null;

            using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            using var document = JsonDocument.Parse(stream);
            if (document.RootElement.ValueKind != JsonValueKind.Object) return null;
            if (!document.RootElement.TryGetProperty(LastLoginUsernameKey, out var value)
                || value.ValueKind != JsonValueKind.String)
            {
                return null;
            }

            var email = NormalizeStoredEmail(value.GetString());
            return email is { Length: > 0 } && email.Contains('@')
                ? AppSettingsStore.HashUsageIdentity(email)
                : null;
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException or JsonException or ArgumentException)
        {
            return null;
        }
    }

    internal static string? NormalizeStoredEmail(string? raw)
    {
        var email = raw?.Trim();
        // The app stores some values JSON-encoded a second time ("\"name@example.com\"").
        if (email is { Length: > 1 } && email[0] == '"' && email[^1] == '"') email = email[1..^1].Trim();
        return email;
    }
}
