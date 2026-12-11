using System.ComponentModel;
using System.Diagnostics;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using System.Text.RegularExpressions;

namespace ZGSTokenBar.Core;

public sealed partial class AppSettingsStore
{
    public const string DataDirectoryEnvironmentVariable = "ZGSTOKENBAR_DATA_DIRECTORY";
    private const int SettingsLoadAttempts = 3;
    private const int SettingsLoadRetryMilliseconds = 25;
    private readonly string? _legacySettingsPath;
    private readonly object _writeProtectionSync = new();
    private readonly HashSet<string> _writeProtectedPaths = new(StringComparer.OrdinalIgnoreCase);
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
        PropertyNameCaseInsensitive = true,
        WriteIndented = true,
        Converters = { new WindowPlacementProfilesJsonConverter() },
    };
    private static readonly AppSettingsJsonContext SettingsJsonContext = new(
        new JsonSerializerOptions(JsonOptions));
    private static readonly AppSettingsJsonContext CompactLedgerJsonContext = new(
        new JsonSerializerOptions
        {
            PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
            PropertyNameCaseInsensitive = true,
            WriteIndented = false,
        });

    public AppSettingsStore(
        string? dataDirectory = null,
        string? legacySettingsPath = null)
    {
        var configuredDirectory = Environment.GetEnvironmentVariable(
            DataDirectoryEnvironmentVariable);
        if (dataDirectory is null
            && !string.IsNullOrWhiteSpace(configuredDirectory)
            && Path.IsPathFullyQualified(configuredDirectory))
        {
            dataDirectory = configuredDirectory;
        }
        var roamingDirectory = Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData);
        if (string.IsNullOrWhiteSpace(roamingDirectory))
        {
            roamingDirectory = Environment.GetEnvironmentVariable("APPDATA") ?? string.Empty;
        }
        DataDirectory = dataDirectory ?? Path.Combine(roamingDirectory, "ZGSTokenBar");
        _legacySettingsPath = legacySettingsPath;
    }

    public string DataDirectory { get; }

    public string SettingsPath => Path.Combine(DataDirectory, "settings.json");
    public string CachePath => Path.Combine(DataDirectory, "quota-cache.json");
    public string UsageBoardCachePath => Path.Combine(DataDirectory, "usage-board-cache.json");
    public string QuotaRateHistoryPath => Path.Combine(DataDirectory, "quota-rate-history.json");
    public string CodexTokenUsageIndexPath => Path.Combine(DataDirectory, "codex-token-usage-index.json");
    public string CodexConversationCheckpointDirectory => Path.Combine(DataDirectory, "conversation-checkpoints-v1");
    public string CodexQuotaTokenHistoryPath => Path.Combine(DataDirectory, "codex-quota-token-history.json");
    public string CodexPlanChangeHistoryPath => Path.Combine(DataDirectory, "codex-plan-change-history.json");

    public bool SettingsReadPending
    {
        get { lock (_writeProtectionSync) return _writeProtectedPaths.Contains(SettingsPath); }
    }

    public bool TryLoad(out AppSettings settings)
    {
        settings = Load();
        return !SettingsReadPending;
    }

    public AppSettings Load()
    {
        var loaded = TryLoadSettingsFile(SettingsPath, out var invalidContents);
        if (loaded is not null) return loaded;
        if (SettingsReadPending)
        {
            var pending = new AppSettings();
            pending.Normalize();
            return pending;
        }

        if (invalidContents is not null) PreserveCorruptSettings(invalidContents);
        if (File.Exists(SettingsPath + ".corrupt.bak"))
        {
            var recovered = TryLoadSettingsFile(SettingsPath + ".corrupt.bak", out _);
            if (recovered is not null) return recovered;
        }

        var legacy = ImportLegacySettings();
        var imported = legacy ?? new AppSettings();
        if (legacy is not null) imported.CapturePlacementMigrationSeed();
        imported.Normalize();
        return imported;
    }

    public void Save(AppSettings settings)
    {
        EnsureWritable(SettingsPath, "Settings must be reloaded before they can be saved.");
        settings.Normalize();
        Directory.CreateDirectory(DataDirectory);
        if (!CredentialSupport.AtomicWrite(
                SettingsPath,
                JsonSerializer.Serialize(settings, SettingsJsonContext.AppSettings)))
        {
            throw new IOException("Settings file is busy. Please retry.");
        }
    }

    public void SetAiGatewayBalanceEnabled(bool enabled)
    {
        EnsureWritable(SettingsPath, "Settings file is busy. Please retry.");
        CredentialSupport.AtomicUpdate(SettingsPath, existing =>
        {
            var settings = ParseOrInitializeSettingsObject(existing);
            settings["schemaVersion"] = AppSettings.CurrentSchemaVersion;
            settings["enableAiGatewayBalance"] = enabled;
            var pluginEnabled = settings["pluginEnabled"] as JsonObject ?? new JsonObject();
            pluginEnabled["zgstokenbar.provider.ai-gateway"] = enabled;
            settings["pluginEnabled"] = pluginEnabled;
            var decisions = settings["pluginEnablementDecisions"] as JsonArray ?? [];
            if (!decisions.Any(value =>
                    value is JsonValue jsonValue
                    && jsonValue.TryGetValue<string>(out var item)
                    && string.Equals(item, "zgstokenbar.provider.ai-gateway", StringComparison.Ordinal)))
            {
                decisions.Add(JsonSerializer.SerializeToNode(
                    "zgstokenbar.provider.ai-gateway",
                    SettingsJsonContext.String));
            }
            settings["pluginEnablementDecisions"] = decisions;
            return (settings.ToJsonString(new JsonSerializerOptions { WriteIndented = true }), true);
        });
    }

    public void SetSub2ApiPoolEnabled(bool enabled)
    {
        EnsureWritable(SettingsPath, "Settings file is busy. Please retry.");
        CredentialSupport.AtomicUpdate(SettingsPath, existing =>
        {
            var settings = ParseOrInitializeSettingsObject(existing);
            settings["schemaVersion"] = AppSettings.CurrentSchemaVersion;
            settings["enableSub2ApiPool"] = enabled;
            return (settings.ToJsonString(new JsonSerializerOptions { WriteIndented = true }), true);
        });
    }

    private static JsonObject ParseOrInitializeSettingsObject(string? existing)
    {
        if (existing is not null)
        {
            try
            {
                return JsonNode.Parse(existing) as JsonObject
                    ?? throw new JsonException("Settings root must be an object.");
            }
            catch (JsonException exception)
            {
                throw new IOException("Settings file is invalid. Please repair it before changing this setting.", exception);
            }
        }

        var defaults = new AppSettings();
        defaults.Normalize();
        return JsonSerializer.SerializeToNode(defaults, SettingsJsonContext.AppSettings) as JsonObject
            ?? new JsonObject();
    }

    public bool IsAiGatewayBalanceEnabled()
    {
        try
        {
            if (!File.Exists(SettingsPath)) return false;
            var settings = JsonNode.Parse(File.ReadAllText(SettingsPath)) as JsonObject;
            return settings?["enableAiGatewayBalance"]?.GetValue<bool>() == true;
        }
        catch
        {
            return false;
        }
    }

    public bool IsSub2ApiPoolEnabled()
    {
        try
        {
            if (!File.Exists(SettingsPath)) return false;
            var settings = JsonNode.Parse(File.ReadAllText(SettingsPath)) as JsonObject;
            return settings?["enableSub2ApiPool"]?.GetValue<bool>() == true;
        }
        catch
        {
            return false;
        }
    }

    public QuotaSnapshot? LoadCache(DateTimeOffset now)
    {
        try
        {
            if (!File.Exists(CachePath)) return null;
            var snapshot = JsonSerializer.Deserialize(File.ReadAllText(CachePath), SettingsJsonContext.QuotaSnapshot);
            if (snapshot is null || snapshot.CapturedAt > now.AddMinutes(1) || now - snapshot.CapturedAt > TimeSpan.FromDays(7))
            {
                return null;
            }

            var freshCards = snapshot.Cards
                .Where(card => QuotaCoordinator.IsFresh(card.CapturedAt ?? snapshot.CapturedAt, now))
                .Select(card => NormalizeCachedCard(card, now))
                .ToArray();
            return snapshot with { Cards = freshCards };
        }
        catch
        {
            return null;
        }
    }

    public void SaveCache(QuotaSnapshot snapshot)
    {
        Directory.CreateDirectory(DataDirectory);
        if (!CredentialSupport.AtomicWrite(CachePath, JsonSerializer.Serialize(snapshot, JsonOptions)))
        {
            throw new IOException("Quota cache file is busy. Please retry.");
        }
    }

    public static string? HashUsageIdentity(string? value)
    {
        if (string.IsNullOrWhiteSpace(value)) return null;
        return Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(value.Trim().ToLowerInvariant())));
    }

    private sealed record UsageBoardCacheEnvelope(
        int SchemaVersion,
        DateTimeOffset CapturedAt,
        string? AntigravityAccountHash,
        IReadOnlyList<UsageProviderSnapshot> Providers);

    public UsageBoard? LoadUsageBoardCache(DateTimeOffset now, string? antigravityAccountHash = null)
    {
        try
        {
            if (!File.Exists(UsageBoardCachePath)) return null;
            var envelope = JsonSerializer.Deserialize<UsageBoardCacheEnvelope>(
                File.ReadAllText(UsageBoardCachePath), JsonOptions);
            if (envelope is null
                || envelope.SchemaVersion != 1
                || envelope.CapturedAt > now.AddMinutes(1)
                || now - envelope.CapturedAt > TimeSpan.FromHours(24)
                || envelope.Providers is null)
            {
                return null;
            }

            var providers = new List<UsageProviderSnapshot>();
            foreach (var provider in envelope.Providers)
            {
                if (ProviderCatalog.Find(provider.ProviderId) is not { Surface: UsageSurface.Mini } definition)
                    continue;
                if (provider.ProviderId == UsageProviderIds.Antigravity
                    && !string.Equals(envelope.AntigravityAccountHash, antigravityAccountHash, StringComparison.Ordinal))
                    continue;

                var cachedAccounts = (provider.Accounts ?? [])
                    .Where(account => IsCachedUsageAccountValid(account, envelope.CapturedAt, now))
                    .Select(account => account with { Freshness = UsageFreshness.Cached })
                    .ToArray();
                var normalized = UsageAccounts.Normalize(cachedAccounts);
                if (normalized.Count == 0) continue;
                providers.Add(new UsageProviderSnapshot(
                    definition.Id,
                    definition.DisplayName,
                    definition.Accent,
                    definition.Order,
                    normalized));
            }

            return providers.Count == 0 ? null : new UsageBoard(providers);
        }
        catch
        {
            return null;
        }
    }

    public void SaveUsageBoardCache(UsageBoard board, DateTimeOffset now, string? antigravityAccountHash = null)
    {
        var providers = new List<UsageProviderSnapshot>();
        foreach (var provider in board.Providers)
        {
            if (ProviderCatalog.Find(provider.ProviderId) is not { Surface: UsageSurface.Mini } definition)
                continue;
            var liveAccounts = provider.Accounts
                .Where(account => account.Freshness switch
                {
                    UsageFreshness.Current => HasUsableUsageData(account),
                    UsageFreshness.Cached => account.SampledAt is not null && IsCachedUsageAccountValid(account, now, now),
                    _ => false,
                })
                .ToArray();
            var normalized = UsageAccounts.Normalize(liveAccounts);
            if (normalized.Count == 0) continue;
            providers.Add(new UsageProviderSnapshot(
                definition.Id,
                definition.DisplayName,
                definition.Accent,
                definition.Order,
                normalized));
        }

        if (providers.Count == 0)
        {
            try
            {
                if (File.Exists(UsageBoardCachePath)) File.Delete(UsageBoardCachePath);
            }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException) { }
            return;
        }

        Directory.CreateDirectory(DataDirectory);
        var envelope = new UsageBoardCacheEnvelope(1, now, antigravityAccountHash, providers);
        if (!CredentialSupport.AtomicWrite(UsageBoardCachePath, JsonSerializer.Serialize(envelope, JsonOptions)))
        {
            throw new IOException("Usage board cache file is busy. Please retry.");
        }
    }

    private static bool IsCachedUsageAccountValid(
        UsageAccountSnapshot account,
        DateTimeOffset capturedAt,
        DateTimeOffset now)
    {
        if (account.Freshness is not (UsageFreshness.Current or UsageFreshness.Cached)) return false;
        if (!HasUsableUsageData(account)) return false;
        var sampledAt = account.SampledAt ?? capturedAt;
        return sampledAt <= now.AddMinutes(1) && now - sampledAt <= TimeSpan.FromHours(24);
    }

    private static bool HasUsableUsageData(UsageAccountSnapshot account) =>
        account.Windows.Any(window => window.UsedPercent is not null) || account.Credits is not null;

    private static QuotaCard NormalizeCachedCard(QuotaCard card, DateTimeOffset now)
    {
        var normalized = card;
        if (card.Balance is { } balance)
        {
            var status = AiGatewayBalancePolicy.EffectiveStatus(balance, now);
            if (status != balance.Status) normalized = normalized with { Balance = balance with { Status = status } };
        }
        if (normalized.Sub2ApiPool is { } pool)
        {
            var status = Sub2ApiPoolPolicy.EffectiveStatus(pool, now);
            if (status != pool.Status) normalized = normalized with { Sub2ApiPool = pool with { Status = status } };
        }
        if (normalized.Sub2ApiUsage is { } usage)
        {
            var status = Sub2ApiUsagePolicy.EffectiveStatus(usage, now);
            if (status != usage.Status) normalized = normalized with { Sub2ApiUsage = usage with { Status = status } };
        }
        if (normalized.Sub2ApiQuota is { } quota)
        {
            var status = Sub2ApiQuotaPolicy.EffectiveStatus(quota, now);
            if (status != quota.Status) normalized = normalized with { Sub2ApiQuota = quota with { Status = status } };
        }
        if (normalized.Sub2ApiAccountAvailability is { } availability)
        {
            var effective = Sub2ApiAccountAvailabilityPolicy.EffectiveAvailability(availability, now);
            if (effective != availability) normalized = normalized with { Sub2ApiAccountAvailability = effective };
        }
        return normalized;
    }

    public QuotaRateHistory LoadQuotaRateHistory(DateTimeOffset now)
    {
        try
        {
            var json = ReadTextWithRetry(QuotaRateHistoryPath);
            using var document = JsonDocument.Parse(json);
            var schemaVersion = document.RootElement.TryGetProperty("schemaVersion", out var schema)
                && schema.TryGetInt32(out var parsedSchema)
                    ? parsedSchema
                    : 1;
            if (schemaVersion is not (1 or QuotaRateHistory.CurrentSchemaVersion))
            {
                throw new JsonException("Unsupported quota rate history schema.");
            }

            var history = JsonSerializer.Deserialize<QuotaRateHistory>(
                json,
                JsonOptions);
            if (history is null)
            {
                throw new JsonException("Invalid quota rate history.");
            }

            var result = new QuotaPaceTracker(history).Export(now);
            ClearWriteProtection(QuotaRateHistoryPath);
            return result;
        }
        catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
        {
            ClearWriteProtection(QuotaRateHistoryPath);
            return new QuotaRateHistory();
        }
        catch (IOException)
        {
            ProtectWritePath(QuotaRateHistoryPath);
            return new QuotaRateHistory();
        }
        catch (UnauthorizedAccessException)
        {
            ProtectWritePath(QuotaRateHistoryPath);
            return new QuotaRateHistory();
        }
        catch (Exception exception) when (exception is JsonException or InvalidOperationException)
        {
            PreserveCorruptFile(QuotaRateHistoryPath);
            return new QuotaRateHistory();
        }
    }

    public void SaveQuotaRateHistory(QuotaRateHistory history)
    {
        EnsureWritable(QuotaRateHistoryPath, "Quota rate history file is busy. Please retry.");
        Directory.CreateDirectory(DataDirectory);
        history.SchemaVersion = QuotaRateHistory.CurrentSchemaVersion;
        using var writeLock = CredentialSupport.AcquireWriteLockFor(QuotaRateHistoryPath)
            ?? throw new IOException("Quota rate history file is busy. Please retry.");
        CredentialSupport.AtomicWriteLockedStream(
            QuotaRateHistoryPath,
            stream => JsonSerializer.Serialize(stream, history, JsonOptions));
    }

    private static readonly Regex OrphanedTempFilePattern = new(
        @"^\..+\.(\d+)\.[0-9a-fA-F]{32}\.tmp$",
        RegexOptions.Compiled);

    /// <summary>
    /// Removes stale temp files left behind in <see cref="DataDirectory"/> by dead processes from
    /// earlier crashed atomic writes. Active-PID files and normal state/backup files are untouched.
    /// </summary>
    public int CleanupOrphanedTempFiles(TimeSpan? minimumAge = null)
    {
        if (!Directory.Exists(DataDirectory)) return 0;
        var cutoffUtc = DateTime.UtcNow - (minimumAge ?? TimeSpan.FromHours(24));
        var deleted = 0;
        IEnumerable<string> candidates;
        try
        {
            candidates = Directory.EnumerateFiles(DataDirectory, ".*.tmp", SearchOption.TopDirectoryOnly);
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            return 0;
        }

        foreach (var path in candidates)
        {
            var match = OrphanedTempFilePattern.Match(Path.GetFileName(path));
            if (!match.Success || !int.TryParse(match.Groups[1].Value, out var pid) || pid <= 0) continue;
            try
            {
                var info = new FileInfo(path);
                if (!info.Exists
                    || (info.Attributes & FileAttributes.ReparsePoint) != 0
                    || info.LastWriteTimeUtc > cutoffUtc
                    || IsProcessAlive(pid))
                {
                    continue;
                }

                info.Delete();
                deleted++;
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
            {
            }
        }
        return deleted;
    }

    private static bool IsProcessAlive(int pid)
    {
        try
        {
            using var process = Process.GetProcessById(pid);
            return !process.HasExited;
        }
        catch (ArgumentException)
        {
            return false;
        }
        catch (InvalidOperationException)
        {
            return false;
        }
        catch (Win32Exception)
        {
            return true;
        }
    }

    private static string ReadTextWithRetry(string path)
    {
        for (var attempt = 0; ; attempt++)
        {
            try
            {
                return File.ReadAllText(path);
            }
            catch (Exception exception) when (
                exception is IOException or UnauthorizedAccessException
                && exception is not FileNotFoundException and not DirectoryNotFoundException
                && attempt + 1 < SettingsLoadAttempts)
            {
                Thread.Sleep(SettingsLoadRetryMilliseconds);
            }
        }
    }

    private void ProtectWritePath(string path)
    {
        lock (_writeProtectionSync) _writeProtectedPaths.Add(path);
    }

    private void ClearWriteProtection(string path)
    {
        lock (_writeProtectionSync) _writeProtectedPaths.Remove(path);
    }

    private void EnsureWritable(string path, string message)
    {
        lock (_writeProtectionSync)
        {
            if (_writeProtectedPaths.Contains(path)) throw new IOException(message);
        }
    }

    private AppSettings? TryLoadSettingsFile(string path, out string? invalidContents)
    {
        invalidContents = null;
        for (var attempt = 0; attempt < SettingsLoadAttempts; attempt++)
        {
            string? json = null;
            try
            {
                json = File.ReadAllText(path);
                using var document = JsonDocument.Parse(json);
                var schemaVersion = document.RootElement.TryGetProperty("schemaVersion", out var schema)
                    && schema.TryGetInt32(out var parsedSchema)
                        ? parsedSchema
                        : 1;
                if (schemaVersion > AppSettings.TransitionalProvenanceSchemaVersion)
                {
                    throw new UnsupportedFutureSchemaException("Unsupported future settings schema.");
                }
                if (schemaVersion is not (1 or 2 or AppSettings.TransitionalProvenanceSchemaVersion))
                {
                    throw new JsonException("Unsupported settings schema.");
                }
                var hasLocale = document.RootElement.TryGetProperty("locale", out _);
                var hasTaskbarDocked = document.RootElement.TryGetProperty("taskbarDocked", out _);
                var hasLegacyTaskbarMode = document.RootElement.TryGetProperty("useTaskbarRings", out _);
                var hasPlacementSchema = document.RootElement.TryGetProperty("placementSchemaVersion", out _);
                var hasPluginEnablementProvenance =
                    document.RootElement.TryGetProperty("pluginEnablementDecisions", out _)
                    && document.RootElement.TryGetProperty("autoEnabledPlugins", out _);
                var needsMigration = schemaVersion != AppSettings.CurrentSchemaVersion
                    || !hasPluginEnablementProvenance;
                var loaded = JsonSerializer.Deserialize(json, SettingsJsonContext.AppSettings)
                    ?? new AppSettings();
                if (!hasLocale) loaded.Locale = "en";
                if (!hasTaskbarDocked && hasLegacyTaskbarMode)
                {
                    loaded.TaskbarDocked = loaded.UseTaskbarRings;
                }
                if (!hasPlacementSchema) loaded.CapturePlacementMigrationSeed();
                if (!hasPluginEnablementProvenance)
                {
                    loaded.CaptureLegacyPluginEnablementDecisions();
                }
                if (loaded.GlassDockMaxRings == GlassDockLayout.LegacyDefaultMaxVisibleRings)
                {
                    loaded.GlassDockMaxRings = GlassDockLayout.MaxVisibleRings;
                }
                loaded.Normalize();
                ClearWriteProtection(path);
                if (needsMigration
                    && string.Equals(path, SettingsPath, StringComparison.OrdinalIgnoreCase))
                {
                    try
                    {
                        PreserveLegacySettings(json, schemaVersion);
                        Save(loaded);
                    }
                    catch (Exception exception) when (
                        exception is IOException or UnauthorizedAccessException)
                    {
                        // A valid older settings file remains usable when migration persistence
                        // is temporarily blocked; a later startup can retry the atomic write.
                    }
                }
                return loaded;
            }
            catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
            {
                ClearWriteProtection(path);
                return null;
            }
            catch (Exception) when (attempt + 1 < SettingsLoadAttempts)
            {
                Thread.Sleep(SettingsLoadRetryMilliseconds);
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
            {
                ProtectWritePath(path);
                return null;
            }
            catch (UnsupportedFutureSchemaException)
            {
                ProtectWritePath(path);
                invalidContents = json;
                return null;
            }
            catch (Exception)
            {
                ClearWriteProtection(path);
                invalidContents = json;
                return null;
            }
        }

        return null;
    }

    private sealed class UnsupportedFutureSchemaException(string message) : JsonException(message);

    private void PreserveCorruptSettings(string contents)
    {
        try
        {
            var backupPath = SettingsPath + ".corrupt.bak";
            if (!File.Exists(backupPath))
            {
                File.WriteAllText(backupPath, contents);
                return;
            }
            if (!string.Equals(File.ReadAllText(backupPath), contents, StringComparison.Ordinal))
            {
                var stamped = $"{SettingsPath}.corrupt.{DateTime.UtcNow:yyyyMMddHHmmssfff}.bak";
                if (!File.Exists(stamped)) File.WriteAllText(stamped, contents);
            }
        }
        catch
        {
            // Recovery is best-effort and must not prevent startup.
        }
    }

    private void PreserveLegacySettings(string contents, int schemaVersion)
    {
        var backupPath = SettingsPath + $".v{schemaVersion}.bak";
        if (File.Exists(backupPath)) return;
        Directory.CreateDirectory(DataDirectory);
        if (!CredentialSupport.AtomicWrite(backupPath, contents))
        {
            throw new IOException("Version 1 settings backup could not be written.");
        }
    }

    private static void PreserveCorruptFile(string path)
    {
        try
        {
            if (!File.Exists(path)) return;
            var backupPath = path + ".corrupt.bak";
            if (!File.Exists(backupPath))
            {
                File.Copy(path, backupPath, false);
                return;
            }
            var stamped = $"{path}.corrupt.{DateTime.UtcNow:yyyyMMddHHmmssfff}.bak";
            if (!File.Exists(stamped)) File.Copy(path, stamped, false);
        }
        catch
        {
            // Recovery is best-effort and must not prevent startup.
        }
    }

    private AppSettings? ImportLegacySettings()
    {
        if (string.IsNullOrWhiteSpace(_legacySettingsPath) || !File.Exists(_legacySettingsPath)) return null;

        try
        {
            using var document = JsonDocument.Parse(File.ReadAllText(_legacySettingsPath));
            var root = document.RootElement;
            var settings = new AppSettings();
            if (root.TryGetProperty("enabledProviders", out var providers) && providers.ValueKind == JsonValueKind.Array)
            {
                settings.EnabledProviders = providers.EnumerateArray()
                    .Where(item => item.ValueKind == JsonValueKind.String)
                    .Select(item => item.GetString()!)
                    .ToArray();
            }

            if (root.TryGetProperty("autoRefreshClaudeOAuth", out var oauth) && oauth.ValueKind is JsonValueKind.True or JsonValueKind.False)
            {
                settings.AutoRefreshClaudeOAuth = oauth.GetBoolean();
            }

            if (root.TryGetProperty("openAtLogin", out var login) && login.ValueKind is JsonValueKind.True or JsonValueKind.False)
            {
                settings.OpenAtLogin = login.GetBoolean();
            }

            if (root.TryGetProperty("enableAlerts", out var alerts) && alerts.ValueKind is JsonValueKind.True or JsonValueKind.False)
            {
                settings.EnableAlerts = alerts.GetBoolean();
            }

            if (root.TryGetProperty("locale", out var locale) && locale.ValueKind == JsonValueKind.String)
            {
                settings.Locale = locale.GetString() ?? "zh-CN";
            }

            if (root.TryGetProperty("pinnedBarPosition", out var position) && position.ValueKind == JsonValueKind.Object)
            {
                if (position.TryGetProperty("x", out var x) && x.TryGetInt32(out var xValue)) settings.WindowX = xValue;
                if (position.TryGetProperty("y", out var y) && y.TryGetInt32(out var yValue)) settings.WindowY = yValue;
            }

            return settings;
        }
        catch
        {
            return null;
        }
    }
}
