using System.Security.Cryptography;
using System.Text.Json;

namespace ZGSTokenBar.Core;

internal sealed record CockpitCodexQuotaAccount(
    string Key,
    string? AccountId,
    string? Email,
    string? Plan,
    bool Active,
    string? AccessToken,
    CodexUsageData? Usage,
    DateTimeOffset? CapturedAt)
{
    public string? ApiProviderName { get; init; }
    public DateTimeOffset? SubscriptionActiveUntil { get; init; }
    public int? ResetCreditsAvailable { get; init; }
    public int? ApplicableResetCredits { get; init; }
    public DateTimeOffset? NextResetCreditExpiry { get; init; }
    public bool NextResetCreditCoversMainQuota { get; init; }
    public IReadOnlyList<CodexResetCreditBatch> ResetCreditBatches { get; init; } = [];
    public bool IsApiService => string.Equals(Plan, "api_key", StringComparison.Ordinal);
}

internal static class CockpitCodexQuotaReader
{
    internal static readonly TimeSpan MaxSnapshotAge = TimeSpan.FromDays(7);
    private static readonly TimeSpan FutureClockTolerance = TimeSpan.FromMinutes(5);
    private const int AuthenticationTagBytes = 16;
    private const int MaximumAccountFiles = 100;
    private const long MaximumJsonBytes = 1024 * 1024;

    internal static string DefaultHome()
    {
        var configured = Environment.GetEnvironmentVariable("COCKPIT_TOOLS_DATA_DIR");
        if (!string.IsNullOrWhiteSpace(configured) && Path.IsPathFullyQualified(configured)) return configured;
        var profile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        var legacy = Path.Combine(profile, ".antigravity_cockpit");
        return Directory.Exists(legacy) ? legacy : Path.Combine(profile, ".cockpit_tools");
    }

    internal static IReadOnlyList<CockpitCodexQuotaAccount> Discover(string home, DateTimeOffset now) =>
        Read(home, now, linkedAccountIds: null, discover: true);

    public static IReadOnlyList<CockpitCodexQuotaAccount> Read(string home, DateTimeOffset now,
        IReadOnlySet<string>? linkedAccountIds = null) =>
        Read(home, now, linkedAccountIds, discover: false);

    private static IReadOnlyList<CockpitCodexQuotaAccount> Read(string home, DateTimeOffset now,
        IReadOnlySet<string>? linkedAccountIds, bool discover)
    {
        byte[]? key = null;
        try
        {
            var (selectedAccounts, currentId, activeAccountIds) = ReadSelectedAccountIds(home, now,
                includeUnconfirmedPlans: discover || linkedAccountIds is { Count: > 0 }, observeActivity: !discover);
            if (selectedAccounts.Count == 0) return [];

            key = ReadKey(Path.Combine(home, "secure-account-storage.key"));
            if (key is null) return [];

            var accountsDirectory = Path.Combine(home, "codex_accounts");
            if (!Directory.Exists(accountsDirectory)) return [];
            var accounts = new List<CockpitCodexQuotaAccount>();
            foreach (var path in Directory
                         .EnumerateFiles(accountsDirectory, "*.json", SearchOption.TopDirectoryOnly)
                         .OrderBy(path => path, StringComparer.Ordinal)
                         .Take(MaximumAccountFiles))
            {
                var account = ReadAccount(path, key, selectedAccounts, currentId, activeAccountIds, now,
                    linkedAccountIds, discover);
                if (account is not null) accounts.Add(account);
            }

            return accounts
                .GroupBy(account => account.Key, StringComparer.Ordinal)
                .Select(group => group.OrderByDescending(account => account.CapturedAt).First())
                .OrderByDescending(account => account.Active)
                .ThenBy(account => account.Key, StringComparer.Ordinal)
                .ToArray();
        }
        catch
        {
            return [];
        }
        finally
        {
            if (key is not null) CryptographicOperations.ZeroMemory(key);
        }
    }

    private static (
        IReadOnlyDictionary<string, SelectedAccount> SelectedAccounts,
        string? CurrentId,
        IReadOnlySet<string>? ActiveAccountIds)
        ReadSelectedAccountIds(string home, DateTimeOffset now, bool includeUnconfirmedPlans, bool observeActivity)
    {
        var selectedAccounts = new Dictionary<string, SelectedAccount>(StringComparer.Ordinal);
        var invalidIds = new HashSet<string>(StringComparer.Ordinal);
        string? currentId = null;
        var activeAccountIds = observeActivity ? CockpitCodexInstanceActivity.ReadActiveAccountIds(home) : null;
        using (var index = ReadDocument(Path.Combine(home, "codex_accounts.json")))
        {
            currentId = index?.RootElement.StringProperty("current_account_id");
            if (index?.RootElement.TryGetProperty("accounts", out var items) == true
                && items.ValueKind == JsonValueKind.Array)
            {
                foreach (var item in items.EnumerateArray())
                {
                    var accountId = item.StringProperty("id");
                    var plan = CodexPlanNormalization.Normalize(item.StringProperty("plan_type"));
                    var subscription = SubscriptionActiveUntil(item);
                    if (string.IsNullOrWhiteSpace(accountId)
                        || !includeUnconfirmedPlans && (plan is null || !SubscriptionIsUsable(plan, subscription, now))
                        || IsInactive(item))
                    {
                        continue;
                    }

                    if (invalidIds.Contains(accountId)) continue;
                    var candidate = new SelectedAccount(plan, subscription);
                    if (selectedAccounts.TryGetValue(accountId, out var existing)
                        && (existing.Plan != candidate.Plan
                            || existing.SubscriptionActiveUntil != candidate.SubscriptionActiveUntil))
                    {
                        selectedAccounts.Remove(accountId);
                        invalidIds.Add(accountId);
                        continue;
                    }

                    selectedAccounts[accountId] = candidate;
                }
            }
        }

        return (selectedAccounts, currentId, activeAccountIds);
    }

    private static CockpitCodexQuotaAccount? ReadAccount(
        string path,
        byte[] key,
        IReadOnlyDictionary<string, SelectedAccount> selectedAccounts,
        string? currentId,
        IReadOnlySet<string>? activeAccountIds,
        DateTimeOffset now,
        IReadOnlySet<string>? linkedAccountIds,
        bool discover)
    {
        byte[]? encrypted = null;
        byte[]? ciphertext = null;
        byte[]? tag = null;
        byte[]? plaintext = null;
        try
        {
            var file = new FileInfo(path);
            if (!file.Exists || file.Length is <= 0 or > MaximumJsonBytes) return null;
            using var envelope = JsonDocument.Parse(File.ReadAllText(path));
            var root = envelope.RootElement;
            if (!string.Equals(root.StringProperty("kind"), "codex", StringComparison.Ordinal)
                || !string.Equals(root.StringProperty("algorithm"), "AES-256-GCM", StringComparison.Ordinal))
            {
                return null;
            }

            var nonceText = root.StringProperty("nonce");
            var ciphertextText = root.StringProperty("ciphertext");
            if (string.IsNullOrWhiteSpace(nonceText) || string.IsNullOrWhiteSpace(ciphertextText)) return null;
            var nonce = Convert.FromBase64String(nonceText);
            encrypted = Convert.FromBase64String(ciphertextText);
            if (nonce.Length != 12 || encrypted.Length <= AuthenticationTagBytes) return null;

            var ciphertextLength = encrypted.Length - AuthenticationTagBytes;
            ciphertext = encrypted.AsSpan(0, ciphertextLength).ToArray();
            tag = encrypted.AsSpan(ciphertextLength, AuthenticationTagBytes).ToArray();
            plaintext = new byte[ciphertextLength];
            using (var aes = new AesGcm(key, AuthenticationTagBytes))
            {
                aes.Decrypt(nonce, ciphertext, tag, plaintext);
            }

            using var accountDocument = JsonDocument.Parse(plaintext.AsMemory());
            var account = accountDocument.RootElement;
            var id = account.StringProperty("id");
            if (string.IsNullOrWhiteSpace(id) || !selectedAccounts.TryGetValue(id, out var selected)) return null;

            var plan = CodexPlanNormalization.Normalize(account.StringProperty("plan_type"));
            var subscription = SubscriptionActiveUntil(account);
            var accountId = account.StringProperty("account_id");
            var apiService = plan == "api_key" || selected.Plan == "api_key";
            var linked = !apiService && accountId is not null && (discover || linkedAccountIds?.Contains(accountId) == true);
            if ((discover && !linked) || (!linked && (plan is null || plan != selected.Plan
                || !SubscriptionIsUsable(plan, selected.SubscriptionActiveUntil, now)
                || !SubscriptionIsUsable(plan, subscription, now)))) return null;
            if (IsInactive(account)) return null;

            var active = activeAccountIds is null
                ? string.Equals(id, currentId, StringComparison.Ordinal)
                : activeAccountIds.Contains(id);
            if (string.Equals(plan, "api_key", StringComparison.Ordinal))
            {
                return new CockpitCodexQuotaAccount(
                    $"cockpit:{id}",
                    accountId ?? id,
                    account.StringProperty("email"),
                    plan,
                    active,
                    null,
                    null,
                    null)
                {
                    ApiProviderName = account.StringProperty("api_provider_name"),
                };
            }

            if (string.IsNullOrWhiteSpace(accountId)) return null;
            var tokens = account.ObjectProperty("tokens");
            var accessToken = tokens?.StringProperty("access_token");
            var idToken = tokens?.StringProperty("id_token");
            var refreshToken = tokens?.StringProperty("refresh_token");
            if (string.IsNullOrWhiteSpace(accessToken) || (!linked &&
                (string.IsNullOrWhiteSpace(idToken) || string.IsNullOrWhiteSpace(refreshToken))))
            {
                return null;
            }
            if (linked && (!CockpitAccountImport.ValidToken(accountId, 256)
                || !CockpitAccountImport.ValidToken(accessToken, 32768)
                || account.StringProperty("auth_mode") is "agentIdentity" or "apikey"
                || !MatchesAccountIdentity(accountId, accessToken) || !MatchesAccountIdentity(accountId, idToken))) return null;

            var capturedAt = UnixTime(account.NumberProperty("usage_updated_at"));
            var quota = account.ObjectProperty("quota");
            CodexUsageData? usage = null;
            JsonElement? rawData = null;
            if (capturedAt is { } snapshotAt
                && snapshotAt >= now - MaxSnapshotAge
                && snapshotAt <= now + FutureClockTolerance)
            {
                rawData = quota?.ObjectProperty("raw_data");
                if (rawData?.ValueKind == JsonValueKind.Object)
                {
                    var parsed = CodexUsageParser.Parse(rawData.Value.GetRawText());
                    var usageAccountId = rawData.Value.StringProperty("account_id");
                    var usagePlan = CodexPlanNormalization.Normalize(parsed.Plan);
                    if (parsed.Windows.Any(window => window.UsedPercent is not null)
                        && string.Equals(usageAccountId, accountId, StringComparison.Ordinal)
                        && (parsed.Plan is null
                            || usagePlan is not null
                                && string.Equals(usagePlan, plan, StringComparison.Ordinal)))
                    {
                        usage = parsed with { Plan = usagePlan };
                    }
                }
            }
            var rawCreditCount = quota?.NumberProperty("reset_credits_available");
            int? creditCount = usage?.ResetCreditsAvailable ?? (rawCreditCount is >= 0 and <= int.MaxValue
                && rawCreditCount == Math.Truncate(rawCreditCount.Value) ? (int)rawCreditCount : null);
            var creditBatches = ReadResetCreditBatches(quota, now, creditCount);
            var creditExpiry = UnixTime(quota?.NumberProperty("reset_credits_next_expires_at"));
            if (creditExpiry <= now || creditCount == 0) creditExpiry = null;
            if (creditBatches.FirstOrDefault() is { } first && (creditExpiry is null || first.ExpiresAt < creditExpiry))
                creditExpiry = first.ExpiresAt;
            return new CockpitCodexQuotaAccount(
                $"cockpit:{id}",
                accountId,
                account.StringProperty("email") ?? rawData?.StringProperty("email"),
                plan,
                active,
                discover ? null : accessToken,
                usage,
                usage is null ? null : capturedAt)
            {
                SubscriptionActiveUntil = selected.SubscriptionActiveUntil is { } indexed
                    && subscription is { } detailed && indexed < detailed
                        ? indexed
                        : subscription,
                ResetCreditsAvailable = creditCount,
                ApplicableResetCredits = usage?.ApplicableResetCredits,
                NextResetCreditExpiry = creditExpiry,
                NextResetCreditCoversMainQuota = creditBatches.Any(batch =>
                    batch.ExpiresAt == creditExpiry && batch.CoversMainQuota),
                ResetCreditBatches = creditBatches,
            };
        }
        catch
        {
            return null;
        }
        finally
        {
            if (encrypted is not null) CryptographicOperations.ZeroMemory(encrypted);
            if (ciphertext is not null) CryptographicOperations.ZeroMemory(ciphertext);
            if (tag is not null) CryptographicOperations.ZeroMemory(tag);
            if (plaintext is not null) CryptographicOperations.ZeroMemory(plaintext);
        }
    }

    private static byte[]? ReadKey(string path)
    {
        var file = new FileInfo(path);
        if (!file.Exists || file.Length is <= 0 or > 256) return null;
        var key = Convert.FromBase64String(File.ReadAllText(path).Trim());
        if (key.Length == 32) return key;
        CryptographicOperations.ZeroMemory(key);
        return null;
    }

    internal static IReadOnlyList<CodexResetCreditBatch> ReadResetCreditBatches(
        JsonElement? quota,
        DateTimeOffset now,
        int? availableCount)
    {
        if (availableCount == 0 || quota?.ArrayProperty("reset_credits", "credits") is not { } credits) return [];
        var parsed = credits.EnumerateArray().Take(256).Select((credit, index) =>
        {
            var status = (credit.StringProperty("status") ?? credit.StringProperty("raw_status"))?
                .Trim().ToLowerInvariant();
            var expiry = CreditTime(credit, "expires_at");
            var usable = status is null or "available"
                && CreditTime(credit, "redeemed_at") is null && CreditTime(credit, "redeem_started_at") is null && expiry > now;
            var identity = credit.StringProperty("id") is { } id ? $"id:{id}" : $"row:{index}";
            return (Identity: identity, Expiry: expiry, Usable: usable,
                CoversMain: credit.StringProperty("reset_type")?.ToLowerInvariant() is "full" or "codex_rate_limits");
        });
        var batches = parsed.GroupBy(credit => credit.Identity, StringComparer.Ordinal)
            .Where(group => group.All(credit => credit.Usable)
                && group.Select(credit => (credit.Expiry, credit.CoversMain)).Distinct().Count() == 1)
            .Select(group => group.First())
            .GroupBy(credit => (Expiry: credit.Expiry!.Value, credit.CoversMain))
            .OrderBy(group => group.Key.Expiry)
            .ThenByDescending(group => group.Key.CoversMain)
            .Select(group => new CodexResetCreditBatch(group.Key.Expiry, group.Count(), group.Key.CoversMain))
            .ToArray();
        return availableCount is { } total && batches.Sum(batch => batch.Count) > total ? [] : batches;
    }

    private static DateTimeOffset? CreditTime(JsonElement credit, string name)
    {
        if (credit.NumberProperty(name) is { } number) return UnixTime(number);
        var text = credit.StringProperty(name);
        if (double.TryParse(text, System.Globalization.NumberStyles.Float,
                System.Globalization.CultureInfo.InvariantCulture, out number))
            return UnixTime(number);
        return DateTimeOffset.TryParse(text, System.Globalization.CultureInfo.InvariantCulture,
            System.Globalization.DateTimeStyles.AssumeUniversal, out var time) ? time : null;
    }

    private static JsonDocument? ReadDocument(string path)
    {
        try
        {
            var file = new FileInfo(path);
            return !file.Exists || file.Length is <= 0 or > MaximumJsonBytes
                ? null
                : JsonDocument.Parse(File.ReadAllText(path));
        }
        catch
        {
            return null;
        }
    }

    private static DateTimeOffset? UnixTime(double? value)
    {
        if (value is null || !double.IsFinite(value.Value) || value <= 0) return null;
        try
        {
            var timestamp = (long)value.Value;
            return timestamp > 10_000_000_000
                ? DateTimeOffset.FromUnixTimeMilliseconds(timestamp)
                : DateTimeOffset.FromUnixTimeSeconds(timestamp);
        }
        catch
        {
            return null;
        }
    }

    private static bool MatchesAccountIdentity(string accountId, string? token) =>
        CodexQuotaService.OpenAiAccountId(token) is not { } claimed || accountId == claimed;

    private sealed record SelectedAccount(string? Plan, DateTimeOffset? SubscriptionActiveUntil);

    private static bool SubscriptionIsUsable(
        string plan,
        DateTimeOffset? subscription,
        DateTimeOffset now) =>
        string.Equals(plan, "free", StringComparison.Ordinal)
            || string.Equals(plan, "api_key", StringComparison.Ordinal)
            ? true
            : subscription is { } value && value > now;

    internal static DateTimeOffset? SubscriptionActiveUntil(JsonElement element)
    {
        if (element.ValueKind != JsonValueKind.Object
            || !element.TryGetProperty("subscription_active_until", out var value))
        {
            return null;
        }

        if (value.ValueKind == JsonValueKind.String)
        {
            var text = value.GetString();
            if (DateTimeOffset.TryParse(
                    text,
                    System.Globalization.CultureInfo.InvariantCulture,
                    System.Globalization.DateTimeStyles.AssumeUniversal
                        | System.Globalization.DateTimeStyles.AdjustToUniversal,
                    out var parsed))
            {
                return parsed;
            }

            if (double.TryParse(
                    text,
                    System.Globalization.NumberStyles.Float,
                    System.Globalization.CultureInfo.InvariantCulture,
                    out var numericTimestamp))
            {
                return UnixTime(numericTimestamp);
            }
        }

        return value.ValueKind == JsonValueKind.Number && value.TryGetDouble(out var timestamp)
            ? UnixTime(timestamp)
            : null;
    }

    private static bool IsInactive(JsonElement element)
    {
        if (element.ValueKind != JsonValueKind.Object) return true;
        if (element.TryGetProperty("disabled", out var disabled)
            && disabled.ValueKind == JsonValueKind.True)
        {
            return true;
        }

        if (element.TryGetProperty("revoked", out var revoked)
            && revoked.ValueKind == JsonValueKind.True)
        {
            return true;
        }

        if (element.TryGetProperty("active", out var active)
            && active.ValueKind == JsonValueKind.False)
        {
            return true;
        }

        var status = element.StringProperty("status");
        return status is not null
            && status.Trim().ToLowerInvariant() is "disabled" or "inactive" or "revoked" or "expired";
    }
}
