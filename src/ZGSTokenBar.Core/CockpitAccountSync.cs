using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Core;

public sealed class CockpitAccountsException(string code, string message) : Exception(message)
{
    public string Code { get; } = code;
}

internal sealed record CockpitSavedAccount(string Id, string Label, string? IdentityHash, string? NameHash,
    string? Plan, string QuotaStatus, DateTimeOffset? SampledAt, UsageWindow[] Windows, UsageCredits? Credits);

internal sealed record CockpitSavedPlatform(string Id, CockpitSavedAccount[] Accounts);

internal sealed record CockpitSavedAccounts(DateTimeOffset SyncedAt, CockpitSavedPlatform[] Platforms);

/// <summary>Follows the account directory and saved quotas through Cockpit's same-user read-only CLI.</summary>
public sealed class CockpitAccountSync
{
    internal const string FileName = "cockpit-accounts.json";
    public const string SourceKind = "cockpit-cache";
    private const int PageSize = 12;
    private static readonly TimeSpan MaxQuotaAge = TimeSpan.FromHours(24);
    private static readonly TimeSpan RefreshInterval = TimeSpan.FromMinutes(5);
    private static readonly TimeSpan PartialRetryInterval = TimeSpan.FromSeconds(30);

    private readonly SemaphoreSlim _gate = new(1, 1);
    private readonly Dictionary<(string Platform, string AccountId), DateTimeOffset> _lastAccountRefresh = [];
    private readonly Func<IReadOnlyList<string>, CancellationToken, Task<string?>> _run;
    private readonly string _path;
    private CockpitSavedAccounts? _saved;
    private DateTimeOffset _nextRefresh;

    public CockpitAccountSync(string dataDirectory) : this(dataDirectory, RunInstalledAsync) { }

    internal CockpitAccountSync(string dataDirectory, Func<IReadOnlyList<string>, CancellationToken, Task<string?>> run)
    {
        _path = Path.Combine(dataDirectory, FileName);
        _run = run;
        _saved = Load();
    }

    public CockpitAccountsResult List(string? platform, int offset)
    {
        if (offset < 0 || platform is not null && !ValidPlatform(platform))
            throw new CockpitAccountsException("invalid_arguments", "Use a Cockpit platform ID and a nonnegative offset.");
        return Describe(Volatile.Read(ref _saved), platform is null ? null : CanonicalPlatform(platform), offset, DateTimeOffset.UtcNow);
    }

    public async Task<CockpitAccountsResult> SyncAsync(CancellationToken token)
    {
        await _gate.WaitAsync(token).ConfigureAwait(false);
        try
        {
            var platforms = await ReadPlatformsAsync(token).ConfigureAwait(false);
            var groups = new List<CockpitSavedPlatform>(platforms.Length);
            foreach (var platform in platforms)
            {
                var accounts = await ReadAccountsAsync(platform, token).ConfigureAwait(false);
                groups.Add(new(platform, accounts));
            }

            var now = DateTimeOffset.UtcNow;
            var previous = Keys(_saved);
            var next = new CockpitSavedAccounts(now, groups.ToArray());
            var current = Keys(next);
            token.ThrowIfCancellationRequested();
            Save(next);
            _lastAccountRefresh.Clear();
            _nextRefresh = now + RefreshInterval;
            return Describe(next, null, 0, now) with
            {
                Added = current.Except(previous).Count(),
                Removed = previous.Except(current).Count(),
            };
        }
        finally { _gate.Release(); }
    }

    // With an opted-in synced roster, follow enabled platforms' account additions, removals,
    // plan changes, and saved quota readings in Cockpit without requiring a manual resync.
    public async Task<bool> RefreshCachedQuotasAsync(Func<string, bool> enabled, DateTimeOffset now, CancellationToken token)
    {
        if (Volatile.Read(ref _saved) is null || !await _gate.WaitAsync(0, token).ConfigureAwait(false)) return false;
        try
        {
            if (_saved is not { } saved || now < _nextRefresh) return false;
            _nextRefresh = now + RefreshInterval;
            var changed = false;
            var groups = saved.Platforms.ToArray();
            var completedAll = true;
            for (var index = 0; index < groups.Length; index++)
            {
                var group = groups[index];
                if (UsageParsers.CockpitUsageProvider(group.Id) is not { } provider || !enabled(provider)) continue;
                var existing = group.Accounts.ToDictionary(account => account.Id, StringComparer.Ordinal);
                CockpitSavedAccount Seed(CockpitSavedAccount candidate) => existing.TryGetValue(candidate.Id, out var prior)
                    ? prior with
                    {
                        Label = candidate.Label,
                        IdentityHash = candidate.IdentityHash,
                        NameHash = candidate.NameHash,
                        Plan = candidate.Plan,
                    }
                    : candidate;

                CockpitSavedAccount[]? roster;
                try
                {
                    roster = await TryReadAccountRosterAsync(group.Id, token).ConfigureAwait(false);
                }
                catch (OperationCanceledException) when (token.IsCancellationRequested)
                {
                    completedAll = false;
                    break;
                }
                var sourceAccounts = roster ?? group.Accounts;
                var updatedAccounts = new CockpitSavedAccount[sourceAccounts.Length];
                var accountIndex = 0;
                try
                {
                    for (; accountIndex < sourceAccounts.Length; accountIndex++)
                    {
                        var candidate = sourceAccounts[accountIndex];
                        var seed = Seed(candidate);
                        var key = (group.Id, candidate.Id);
                        if (_lastAccountRefresh.TryGetValue(key, out var checkedAt)
                            && checkedAt <= now
                            && now - checkedAt < RefreshInterval)
                        {
                            updatedAccounts[accountIndex] = seed;
                            continue;
                        }
                        var updated = await ReadQuotaAsync(group.Id, seed, token).ConfigureAwait(false);
                        _lastAccountRefresh[key] = now;
                        // A missing reply leaves this account's last observation in place until it expires.
                        updatedAccounts[accountIndex] = updated ?? seed;
                    }
                }
                catch (OperationCanceledException) when (token.IsCancellationRequested)
                {
                    for (var remaining = accountIndex; remaining < sourceAccounts.Length; remaining++)
                        updatedAccounts[remaining] = Seed(sourceAccounts[remaining]);
                    completedAll = false;
                }
                if (!AccountsEqual(group.Accounts, updatedAccounts))
                {
                    groups[index] = group with { Accounts = updatedAccounts };
                    changed = true;
                }
                if (!completedAll) break;
            }
            if (!completedAll)
            {
                _nextRefresh = now + PartialRetryInterval;
                if (changed)
                {
                    try { Save(saved with { Platforms = groups }); }
                    catch (CockpitAccountsException) { }
                }
                token.ThrowIfCancellationRequested();
            }
            if (!changed) return false;
            token.ThrowIfCancellationRequested();
            Save(saved with { Platforms = groups });
            return true;
        }
        finally { _gate.Release(); }
    }

    public UsageBoard MergeUsage(UsageBoard board, Func<string, bool> enabled, DateTimeOffset now)
    {
        if (Volatile.Read(ref _saved) is not { } saved) return board;
        var providers = board.Providers.ToArray();
        var incoming = new List<UsageProviderSnapshot>();
        foreach (var group in saved.Platforms)
        {
            if (UsageParsers.CockpitUsageProvider(group.Id) is not { } providerId || !enabled(providerId)
                || ProviderCatalog.Find(providerId) is not { } definition) continue;
            var index = Array.FindIndex(providers, provider => provider.ProviderId == providerId);
            var local = index >= 0 ? providers[index].Accounts : [];
            if (providerId == UsageProviderIds.Antigravity && index >= 0)
            {
                local = local.Select(account => WithAntigravityPlan(account, group.Accounts)).ToArray();
                providers[index] = providers[index] with { Accounts = local };
            }
            var known = local.Where(account => account.SourceKind != "probe")
                .Select(account => AppSettingsStore.HashUsageIdentity(account.Label))
                .OfType<string>()
                .ToHashSet(StringComparer.Ordinal);
            var accounts = group.Accounts
                .Where(account => !known.Contains(account.IdentityHash ?? "") && !known.Contains(account.NameHash ?? ""))
                .Select(account => ToUsage(account, now))
                .ToArray();
            incoming.Add(UsageProviderEngine.Snapshot(definition, accounts));
        }
        return UsageProviderEngine.Merge(new(providers), incoming);
    }

    private static UsageAccountSnapshot WithAntigravityPlan(UsageAccountSnapshot local, CockpitSavedAccount[] accounts)
    {
        if (!string.IsNullOrWhiteSpace(local.Plan) || local.SourceKind is "probe" or SourceKind
            || !local.Label.Contains('@') || AppSettingsStore.HashUsageIdentity(local.Label) is not { } identity) return local;
        // The live reading owns quota. Borrow the roster's tier only for a unique match on the signed-in email.
        var matches = accounts.Where(account => account.IdentityHash == identity).Take(2).ToArray();
        return matches is [{ Plan: { Length: > 0 } plan }] ? local with { Plan = plan } : local;
    }

    private async Task<string[]> ReadPlatformsAsync(CancellationToken token)
    {
        using var document = await RunAsync(["account", "platforms", "--json"], token).ConfigureAwait(false);
        if (document?.RootElement.ValueKind != JsonValueKind.Array)
            throw new CockpitAccountsException("cockpit_cli_unavailable", "Cockpit's account CLI is unavailable. Open a compatible Cockpit Tools installation.");
        var ids = document.RootElement.EnumerateArray()
            .Select(item => item.ValueKind == JsonValueKind.String ? item.GetString() : null).ToArray();
        if (ids.Length == 0 || ids.Any(id => id is null || !ValidPlatform(id)))
            throw new CockpitAccountsException("cockpit_invalid_response", "Cockpit returned an invalid platform directory.");
        // The IDE and CLI launch targets share the same underlying account libraries.
        var targets = ids.OfType<string>().ToHashSet(StringComparer.Ordinal);
        return targets.Where(id => id == CanonicalPlatform(id) || !targets.Contains(CanonicalPlatform(id)))
            .Order(StringComparer.Ordinal).ToArray();
    }

    private async Task<CockpitSavedAccount[]> ReadAccountsAsync(string platform, CancellationToken token)
    {
        using var document = await RunAsync(["account", "list", platform, "--json"], token).ConfigureAwait(false);
        if (document?.RootElement.ValueKind != JsonValueKind.Array)
            throw new CockpitAccountsException("cockpit_list_failed", $"Could not read the {platform} account library from Cockpit.");
        var roster = ParseAccountRoster(platform, document.RootElement, strict: true)
            ?? throw new CockpitAccountsException("cockpit_invalid_response", $"Cockpit returned an invalid {platform} account ID.");
        for (var index = 0; index < roster.Length; index++)
        {
            roster[index] = await ReadQuotaAsync(platform, roster[index], token).ConfigureAwait(false) ?? roster[index];
        }
        return roster;
    }

    private async Task<CockpitSavedAccount[]?> TryReadAccountRosterAsync(string platform, CancellationToken token)
    {
        using var document = await RunAsync(["account", "list", platform, "--json"], token).ConfigureAwait(false);
        return document?.RootElement.ValueKind == JsonValueKind.Array
            ? ParseAccountRoster(platform, document.RootElement, strict: false)
            : null;
    }

    private static CockpitSavedAccount[]? ParseAccountRoster(string platform, JsonElement array, bool strict)
    {
        var accounts = new Dictionary<string, CockpitSavedAccount>(StringComparer.Ordinal);
        foreach (var item in array.EnumerateArray())
        {
            var id = item.StringProperty("id");
            if (id is null || id.Length > 256 || id.StartsWith('-') || id.Any(char.IsControl))
            {
                if (strict)
                    throw new CockpitAccountsException("cockpit_invalid_response", $"Cockpit returned an invalid {platform} account ID.");
                return null;
            }
            if (accounts.ContainsKey(id)) continue;
            var email = DisplayText(item.StringProperty("email"));
            var name = DisplayText(item.StringProperty("name"));
            var label = email is not null && email.Contains('@') ? CodexAccountFormatting.MaskEmail(email) : name ?? email ?? platform;
            accounts.Add(id, new CockpitSavedAccount(id, label, AppSettingsStore.HashUsageIdentity(email),
                AppSettingsStore.HashUsageIdentity(name), DisplayText(item.StringProperty("plan")), "unavailable", null, [], null));
        }
        return accounts.Values.OrderBy(account => account.Id, StringComparer.Ordinal).ToArray();
    }

    private static bool AccountsEqual(CockpitSavedAccount[] left, CockpitSavedAccount[] right)
    {
        if (left.Length != right.Length) return false;
        for (var i = 0; i < left.Length; i++)
        {
            var a = left[i];
            var b = right[i];
            if (a.Id != b.Id || a.Label != b.Label || a.IdentityHash != b.IdentityHash
                || a.NameHash != b.NameHash || a.Plan != b.Plan || a.QuotaStatus != b.QuotaStatus
                || a.SampledAt != b.SampledAt || a.Credits != b.Credits || !a.Windows.SequenceEqual(b.Windows))
                return false;
        }
        return true;
    }

    private async Task<CockpitSavedAccount?> ReadQuotaAsync(string platform, CockpitSavedAccount account, CancellationToken token)
    {
        using var document = await RunAsync(["account", "quota", platform, account.Id, "--json"], token).ConfigureAwait(false);
        if (document is null) return null;
        var root = document.RootElement;
        var responsePlatform = root.StringProperty("platform");
        if (responsePlatform is null || CanonicalPlatform(responsePlatform) != CanonicalPlatform(platform)
            || root.StringProperty("accountId") != account.Id || root.ObjectProperty("quota") is not { } quota) return null;
        var status = quota.StringProperty("status");
        var sampledAt = UsageParsers.CockpitQuotaTimestamp(quota);
        var data = quota.ObjectProperty("data");
        var usage = status == "available" && data is { } payload
            ? UsageParsers.ParseCockpitUsage(platform, payload) : null;
        var summaryStale = data is { } raw
            && raw.TryGetProperty("summaryStale", out var staleFlag)
            && staleFlag.ValueKind == JsonValueKind.True;
        var normalizedStatus = status == "available" && UsageParsers.CockpitUsageProvider(platform) is not null && usage is null
            ? (summaryStale ? "stale" : "unavailable")
            : status is "available" or "stale" or "failed" ? status : "unavailable";
        return account with
        {
            QuotaStatus = normalizedStatus,
            SampledAt = sampledAt,
            Windows = usage?.Windows.Take(8).ToArray() ?? [],
            Credits = usage?.Credits,
        };
    }

    private async Task<JsonDocument?> RunAsync(IReadOnlyList<string> args, CancellationToken token)
    {
        var result = await _run(args, token).ConfigureAwait(false);
        if (string.IsNullOrWhiteSpace(result)) return null;
        try { return JsonDocument.Parse(result); }
        catch (JsonException) { return null; }
    }

    private static Task<string?> RunInstalledAsync(IReadOnlyList<string> args, CancellationToken token)
    {
        var local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        var programFiles = Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles);
        var path = new[] { local, Path.Combine(local, "Programs"), programFiles }
            .Where(Path.IsPathFullyQualified)
            .Select(root => Path.Combine(root, "Cockpit Tools", "cockpit-cli-bundled.exe"))
            .FirstOrDefault(File.Exists);
        return path is null ? Task.FromResult<string?>(null)
            : UsageCliFallback.RunProcessAsync(path, args, token, start =>
            {
                start.WorkingDirectory = Path.GetDirectoryName(path)!;
                start.StandardOutputEncoding = Encoding.UTF8;
            }, TimeSpan.FromSeconds(8));
    }

    private CockpitSavedAccounts? Load()
    {
        try
        {
            var info = new FileInfo(_path);
            if (!info.Exists || info.Length is <= 0 or > 4 * 1024 * 1024) return null;
            return JsonSerializer.Deserialize(File.ReadAllText(_path), CockpitSyncJsonContext.Default.CockpitSavedAccounts);
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException or JsonException) { return null; }
    }

    private void Save(CockpitSavedAccounts accounts)
    {
        try
        {
            if (!CredentialSupport.AtomicWrite(_path,
                JsonSerializer.Serialize(accounts, CockpitSyncJsonContext.Default.CockpitSavedAccounts)))
                throw new IOException("Account cache is busy.");
            Volatile.Write(ref _saved, accounts);
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException)
        {
            throw new CockpitAccountsException("cockpit_store_failed", "Could not save the Cockpit account snapshot.");
        }
    }

    private static CockpitAccountsResult Describe(CockpitSavedAccounts? saved, string? platform, int offset, DateTimeOffset now)
    {
        var groups = (saved?.Platforms ?? []).Where(group => platform is null || CanonicalPlatform(group.Id) == platform).ToArray();
        var summaries = groups.Select(group => new CockpitPlatformAccounts(group.Id, group.Accounts.Length,
            group.Accounts.Count(account => QuotaStatus(account, now) == "available"))).ToArray();
        var total = summaries.Sum(group => group.Total);
        var page = groups.SelectMany(group => group.Accounts.Select(account => (group.Id, Account: account)))
            .Skip(offset).Take(PageSize)
            .Select(item =>
            {
                var account = item.Account;
                var status = QuotaStatus(account, now);
                var windows = status == "available" ? CurrentWindows(account, now) : [];
                return new CockpitAccountRow(item.Id, account.Id, account.Label, account.Plan, status, account.SampledAt,
                    windows.Select(window => new CockpitQuotaWindow(window.Label,
                        UsageFormatting.Remaining(window), window.ResetsAt, window.Unlimited)).ToArray());
            }).ToArray();
        return new(summaries, page, total, saved?.SyncedAt, offset + (long)page.Length < total ? offset + page.Length : null);
    }

    private static UsageAccountSnapshot ToUsage(CockpitSavedAccount account, DateTimeOffset now)
    {
        var status = QuotaStatus(account, now);
        var windows = status == "available" ? CurrentWindows(account, now) : [];
        var credits = status == "available" ? account.Credits : null;
        var freshness = windows.Length > 0 || credits is not null ? UsageFreshness.Cached
            : status == "stale" ? UsageFreshness.Stale : UsageFreshness.Unavailable;
        return new("cockpit:" + account.Id, account.Label, account.Plan, SourceKind, windows, credits, null, [],
            freshness, account.SampledAt, freshness == UsageFreshness.Cached ? null : "unavailable")
            { IdentityHash = account.IdentityHash };
    }

    private static UsageWindow[] CurrentWindows(CockpitSavedAccount account, DateTimeOffset now) =>
        account.Windows.Where(window => window.ResetsAt is null || window.ResetsAt > now).ToArray();

    private static string QuotaStatus(CockpitSavedAccount account, DateTimeOffset now) =>
        account.QuotaStatus == "available" && (account.SampledAt is not { } captured
            || captured > now.AddMinutes(5) || now - captured > MaxQuotaAge
            || account.Windows.Length > 0 && account.Credits is null && CurrentWindows(account, now).Length == 0)
            ? "stale" : account.QuotaStatus;

    private static HashSet<(string Platform, string Id)> Keys(CockpitSavedAccounts? saved) =>
        (saved?.Platforms ?? []).SelectMany(group => group.Accounts.Select(account => (group.Id, account.Id))).ToHashSet();

    private static string CanonicalPlatform(string platform) => platform switch
    {
        "antigravity_ide" => "antigravity",
        "codebuddy_cn_cli" => "codebuddy_cn",
        _ => platform,
    };

    private static bool ValidPlatform(string platform) => platform.Length is > 0 and <= 48
        && char.IsAsciiLetterOrDigit(platform[0]) && platform.All(c => char.IsAsciiLetterOrDigit(c) || c is '_' or '-');

    private static string? DisplayText(string? value) => value is { Length: > 0 and <= 200 }
        && !value.Any(char.IsControl) ? value : null;
}

[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase)]
[JsonSerializable(typeof(CockpitSavedAccounts))]
internal partial class CockpitSyncJsonContext : JsonSerializerContext;
