using System.Security.Cryptography;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ZGSTokenBar.Core;

// Only the fields needed for quota and renewal enter TokenBar's private store.
internal sealed record ImportedCodexLogin(string AccountId, string? Email, string? Plan,
    string AccessToken, string RefreshToken, string ClientId, DateTimeOffset? UpdatedAt)
{
    public string? ExportFingerprint { get; init; }
    public bool CockpitLinked { get; init; }
    public override string ToString() => nameof(ImportedCodexLogin);
}

[JsonSerializable(typeof(ImportedCodexLogin[]))]
internal sealed partial class ImportedCodexJson : JsonSerializerContext;

internal sealed class ImportedCodexStore(string dataDirectory)
{
    internal const int Capacity = 64;
    private readonly string _path = Path.Combine(dataDirectory, "codex-imports.v1.dpapi");
    internal bool Exists => File.Exists(_path);

    internal bool TryRead(out Dictionary<string, ImportedCodexLogin> rows)
    {
        try { rows = Read(); return true; }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or CryptographicException
            or JsonException or InvalidDataException or ArgumentException)
        {
            rows = new(StringComparer.Ordinal);
            return false;
        }
    }

    internal Dictionary<string, ImportedCodexLogin> Read()
    {
        if (!OperatingSystem.IsWindows()) return new(StringComparer.Ordinal);
        byte[] encrypted;
        try
        {
            using var file = new FileStream(_path, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete);
            if (file.Length is <= 0 or > 16 * 1024 * 1024) throw new InvalidDataException("Invalid account store.");
            encrypted = new byte[(int)file.Length];
            file.ReadExactly(encrypted);
        }
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException)
        {
            return new(StringComparer.Ordinal);
        }

        var plaintext = ProtectedData.Unprotect(encrypted, null, DataProtectionScope.CurrentUser);
        try
        {
            var rows = JsonSerializer.Deserialize(plaintext, ImportedCodexJson.Default.ImportedCodexLoginArray)
                ?? throw new InvalidDataException("Invalid account store.");
            return rows.ToDictionary(row => row.AccountId, StringComparer.Ordinal);
        }
        finally { CryptographicOperations.ZeroMemory(plaintext); }
    }

    internal int SaveSelection(IEnumerable<string> removed, IEnumerable<ImportedCodexLogin> added, bool upgradeToCockpitLink = false)
    {
        using var lease = CredentialSupport.AcquireWriteLockFor(_path) ?? throw new IOException("Account store is busy.");
        var rows = Read();
        var changed = 0;
        foreach (var id in removed) if (rows.Remove(id)) changed++;
        foreach (var login in added)
        {
            if (rows.TryGetValue(login.AccountId, out var previous))
            {
                if (login.CockpitLinked)
                {
                    if (previous.CockpitLinked)
                    {
                        if (string.Equals(previous.Email, login.Email, StringComparison.Ordinal)
                            && string.Equals(previous.Plan, login.Plan, StringComparison.Ordinal))
                            continue;
                    }
                    else if (!upgradeToCockpitLink)
                    {
                        continue;
                    }
                }
                else if (previous.CockpitLinked)
                {
                    // Never silently downgrade an automatically followed Cockpit link to a static refresh token.
                    continue;
                }
                // A repeated file import must not roll a rotated token back, even for an undated export.
                else if (previous == login || (previous.ExportFingerprint is { } fingerprint && fingerprint == login.ExportFingerprint)
                    || (previous.UpdatedAt is { } updated && login.UpdatedAt is { } sourceTime && updated > sourceTime)) continue;
            }
            rows[login.AccountId] = login;
            changed++;
        }
        if (rows.Count > Capacity) throw new InvalidDataException("Too many selected accounts.");
        if (changed > 0) Write(rows);
        return changed;
    }

    // Serialize refresh-token rotation for the same account across both app and headless readers.
    internal FileStream AcquireRefreshLease(string accountId) =>
        CredentialSupport.AcquireWriteLockFor(_path + "." + CodexQuotaService.StableCardKey(accountId))
        ?? throw new IOException("Account refresh is busy.");

    internal ImportedCodexLogin? SaveRotation(string accountId, string expectedAccess, string expectedRefresh,
        string access, string? refresh)
    {
        using var lease = CredentialSupport.AcquireWriteLockFor(_path) ?? throw new IOException("Account store is busy.");
        var rows = Read();
        if (!rows.TryGetValue(accountId, out var current)) return null;
        if (current.AccessToken != expectedAccess || current.RefreshToken != expectedRefresh) return current;
        var next = current with { AccessToken = access, RefreshToken = refresh ?? current.RefreshToken, UpdatedAt = DateTimeOffset.UtcNow };
        rows[accountId] = next;
        Write(rows);
        return next;
    }

    private void Write(Dictionary<string, ImportedCodexLogin> rows)
    {
        if (!OperatingSystem.IsWindows()) throw new PlatformNotSupportedException();
        if (rows.Count == 0) { File.Delete(_path); return; }
        var bytes = JsonSerializer.SerializeToUtf8Bytes(rows.Values.ToArray(), ImportedCodexJson.Default.ImportedCodexLoginArray);
        try
        {
            var encrypted = ProtectedData.Protect(bytes, null, DataProtectionScope.CurrentUser);
            CredentialSupport.AtomicWriteLockedBytes(_path, encrypted);
        }
        finally { CryptographicOperations.ZeroMemory(bytes); }
    }
}
