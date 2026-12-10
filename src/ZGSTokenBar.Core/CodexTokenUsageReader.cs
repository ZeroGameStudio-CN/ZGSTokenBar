using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ZGSTokenBar.Core;

public sealed partial class CodexTokenUsageReader
{
    internal const int MaximumLineBytes = CodexJsonlReader.MaximumLineBytes;
    internal const int InitialTailBytes = 256 * 1024;
    internal const int MaximumTailProbeBytes = 8 * 1024 * 1024;
    internal const int MaximumCandidateFiles = 4096;
    internal const int SpendRetentionDays = 90;
    private const string StandardPricingTier = "standard";
    private const int MaximumSpendModelDisplayLength = 64;
    private const string UnknownSpendModel = "unknown";

    private readonly Dictionary<string, CodexTokenUsageFileIndex> _files;
    private readonly CodexSessionFileDiscovery _sessionFiles = new();
    private readonly List<CodexConversationTurn> _conversationHistory;
    private readonly long? _historicalBaselineTokens;
    private readonly DateTimeOffset? _historicalBaselineAt;

    public CodexTokenUsageReader(CodexTokenUsageIndex? index = null)
    {
        if (index?.HistoricalBaselineTokens is < 0
            || (index?.HistoricalBaselineTokens is null) != (index?.HistoricalBaselineAt is null))
            throw new InvalidDataException("Invalid historical Token baseline.");
        _historicalBaselineTokens = index?.HistoricalBaselineTokens;
        _historicalBaselineAt = index?.HistoricalBaselineAt;
        _conversationHistory = (index?.ConversationHistory ?? [])
            .Where(turn => turn.IsTerminal)
            .OrderByDescending(turn => turn.ObservedAt)
            .Take(CodexTokenUsageIndex.ConversationHistoryLimit)
            .ToList();
        _files = (index?.Files ?? [])
            .Where(file => !string.IsNullOrWhiteSpace(file.Key)
                && file.Length >= 0
                && file.TotalTokens >= 0
                && file.BaselineTokens is null or >= 0
                && file.LastTotalTokens >= 0
                && file.LatestDayTokens >= 0
                && file.AccountingVersion is >= 0 and <= CodexTokenUsageIndex.CurrentAccountingVersion
                && file.InputTokens is null or >= 0
                && file.CachedInputTokens is null or >= 0
                && file.LastInputTokens is null or >= 0
                && file.LastCachedInputTokens is null or >= 0
                && file.LatestDayInputTokens is null or >= 0
                && file.LatestDayCachedInputTokens is null or >= 0
                && file.SpendAccountingVersion is >= 0 and <= CodexTokenUsageIndex.CurrentSpendAccountingVersion
                && file.SpendLastTotalTokens is null or >= 0
                && file.SpendLastInputTokens is null or >= 0
                && file.SpendLastCachedInputTokens is null or >= 0
                && file.SpendLastOutputTokens is null or >= 0
                && file.SpendLastCacheWriteInputTokens is null or >= 0
                && file.SpendScannedLength is null or >= 0
                && (file.SpendScannedLength is null || file.SpendScannedLength <= file.Length)
                && (file.InputTokens is null
                    || file.CachedInputTokens is null
                    || file.CachedInputTokens <= file.InputTokens)
                && (file.LastInputTokens is null
                    || file.LastCachedInputTokens is null
                    || file.LastCachedInputTokens <= file.LastInputTokens)
                && (file.LatestDayInputTokens is null
                    || file.LatestDayCachedInputTokens is null
                    || file.LatestDayCachedInputTokens <= file.LatestDayInputTokens)
                && (file.SpendLastInputTokens is null
                    || file.SpendLastCachedInputTokens is null
                    || file.SpendLastCacheWriteInputTokens is null
                    || file.SpendLastCacheWriteInputTokens <= file.SpendLastInputTokens
                        && file.SpendLastCachedInputTokens
                            <= file.SpendLastInputTokens - file.SpendLastCacheWriteInputTokens)
                && (file.DailyModelUsage is null
                    || file.DailyModelUsage.All(IsValidDailyUsage)))
            .GroupBy(file => file.Key, StringComparer.Ordinal)
            .ToDictionary(group => group.Key, group => group.Last(), StringComparer.Ordinal);
    }

    public CodexTokenUsageSummary? Snapshot(DateTimeOffset now)
    {
        var summary = BuildSummary(
            now,
            activeFiles: null,
            capturedAt: LatestIndexedWriteAt(now));
        return summary is null ? null : summary with { ConversationHistory = _conversationHistory };
    }

    public CodexTokenUsageReadResult Refresh(
        DateTimeOffset now,
        CancellationToken cancellationToken = default) =>
        Refresh([CodexQuotaService.CodexHome(), .. InteractiveCodexHomes.Read(InteractiveCodexHomes.RegistryPath),
            .. CockpitCodexInstanceActivity.ReadTokenUsageHomes()], now, cancellationToken);

    internal CodexTokenUsageReadResult Refresh(
        string codexHome,
        DateTimeOffset now,
        CancellationToken cancellationToken = default) =>
        Refresh([codexHome], now, cancellationToken);

    internal CodexTokenUsageReadResult Refresh(
        IReadOnlyList<string> codexHomes,
        DateTimeOffset now,
        CancellationToken cancellationToken = default)
    {
        var candidates = _sessionFiles.Collect(codexHomes);
        var forkBaselines = ResolveForkBaselines(candidates, now, cancellationToken);
        var next = new Dictionary<string, CodexTokenUsageFileIndex>(_files, StringComparer.Ordinal);
        var changed = false;
        foreach (var file in _files.Values.Where(file =>
            file.AccountingVersion != CodexTokenUsageIndex.CurrentAccountingVersion
            && file.LegacyLifetimeOnly is null))
        {
            next[file.Key] = file with { LegacyLifetimeOnly = !candidates.ContainsKey(file.Key) };
            changed = true;
        }
        foreach (var pair in candidates)
        {
            cancellationToken.ThrowIfCancellationRequested();
            _files.TryGetValue(pair.Key, out var previous);
            try
            {
                forkBaselines.TryGetValue(pair.Key, out var forkBaseline);
                var current = RefreshFile(
                    pair.Value,
                    pair.Key,
                    previous,
                    forkBaseline,
                    now,
                    cancellationToken);
                if (_historicalBaselineAt is { } cutoff
                    && current.BaselineTokens is null
                    && current.AccountingVersion == CodexTokenUsageIndex.CurrentAccountingVersion)
                {
                    var state = new SpendScanState { TokenCutoff = cutoff };
                    if (forkBaseline?.InheritedUsage is { } inherited)
                    {
                        state.LastTotalTokens = inherited.TotalTokens;
                        state.AwaitingForkBaseline = true;
                    }
                    ScanSpendRange(pair.Value.FullName, 0, pair.Value.Length, state, [], now, cancellationToken);
                    current = current with { BaselineTokens = Math.Max(0, current.TotalTokens - state.TokenDelta) };
                }
                next[pair.Key] = current;
                if (previous != current) changed = true;
            }
            catch (OperationCanceledException)
            {
                throw;
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException or JsonException)
            {
                if (previous is not null) next[pair.Key] = previous;
            }
        }

        _files.Clear();
        foreach (var pair in next) _files[pair.Key] = pair.Value;

        var summary = BuildSummary(now, candidates, now);
        if (summary is not null)
            summary = summary with { ConversationHistory = _conversationHistory };
        return new CodexTokenUsageReadResult(
            summary,
            new CodexTokenUsageIndex
            {
                Files = _files.Values.OrderBy(file => file.Key, StringComparer.Ordinal).ToList(),
                ConversationHistory = _conversationHistory.ToList(),
                HistoricalBaselineTokens = _historicalBaselineTokens,
                HistoricalBaselineAt = _historicalBaselineAt,
            },
            changed)
        {
            RecentSessionPaths = candidates.Values
                .OrderByDescending(file => file.LastWriteTimeUtc)
                .Select(file => file.FullName).ToArray(),
        };
    }

    private CodexTokenUsageSummary? BuildSummary(
        DateTimeOffset now,
        IReadOnlyDictionary<string, FileInfo>? activeFiles,
        DateTimeOffset capturedAt)
    {
        var spendWindowDates = SpendWindowDates(now, TimeZoneInfo.Local);
        var today = spendWindowDates.Today;
        long localTokens = 0;
        long todayTokens = 0;
        long inputTokens = 0;
        long cachedInputTokens = 0;
        long todayInputTokens = 0;
        long todayCachedInputTokens = 0;
        var todayCacheStatsComplete = true;
        var cacheSessionCount = 0;
        var todayCacheSessionCount = 0;
        var sessionCount = 0;
        foreach (var file in _files.Values.Where(file => file.HasTokenData))
        {
            var isActive = activeFiles?.ContainsKey(file.Key) ?? true;
            if (file.AccountingVersion != CodexTokenUsageIndex.CurrentAccountingVersion)
            {
                if (file.LegacyLifetimeOnly == true
                    && (activeFiles is null || !isActive))
                {
                    localTokens = SaturatingAdd(localTokens, file.TotalTokens);
                    sessionCount++;
                }
                continue;
            }
            localTokens = SaturatingAdd(localTokens, file.TotalTokens);
            if (file.LatestLocalDate == today)
            {
                todayTokens = SaturatingAdd(todayTokens, file.LatestDayTokens);
            }
            if (isActive)
            {
                if (file.InputTokens is { } input && file.CachedInputTokens is { } cached)
                {
                    cacheSessionCount++;
                    inputTokens = SaturatingAdd(inputTokens, input);
                    cachedInputTokens = SaturatingAdd(cachedInputTokens, cached);
                }
                if (file.LatestLocalDate == today)
                {
                    todayCacheSessionCount++;
                    if (file.LatestDayInputTokens is { } todayInput
                        && file.LatestDayCachedInputTokens is { } todayCached)
                    {
                        todayInputTokens = SaturatingAdd(todayInputTokens, todayInput);
                        todayCachedInputTokens = SaturatingAdd(todayCachedInputTokens, todayCached);
                    }
                    else
                    {
                        todayCacheStatsComplete = false;
                    }
                }
            }
            sessionCount++;
        }

        var yesterday = spendWindowDates.Yesterday;
        if (_historicalBaselineTokens is { } historicalTokens)
        {
            localTokens = historicalTokens;
            foreach (var file in _files.Values.Where(file => file.HasTokenData && file.BaselineTokens is not null))
                localTokens = SaturatingAdd(localTokens, Math.Max(0, file.TotalTokens - file.BaselineTokens!.Value));
        }
        var last30DaysCutoff = spendWindowDates.Last30DaysCutoff;
        var spendBuckets = _files.Values
            .Where(file => file.SpendAccountingVersion
                == CodexTokenUsageIndex.CurrentSpendAccountingVersion)
            .SelectMany(file => file.DailyModelUsage ?? [])
            .ToArray();
        var todaySpend = SummarizeSpendPeriod(
            spendBuckets.Where(item => item.LocalDate == today));
        var yesterdaySpend = SummarizeSpendPeriod(
            spendBuckets.Where(item => item.LocalDate == yesterday));
        var last30DaysSpend = SummarizeSpendPeriod(
            spendBuckets.Where(item =>
                string.CompareOrdinal(item.LocalDate, last30DaysCutoff) >= 0
                && string.CompareOrdinal(item.LocalDate, today) <= 0));
        var spendHistory = BuildSpendHistory(
            spendBuckets.Where(item =>
                    string.CompareOrdinal(item.LocalDate, last30DaysCutoff) >= 0
                    && string.CompareOrdinal(item.LocalDate, today) <= 0)
                .ToArray(),
            LocalCalendarDate(now, TimeZoneInfo.Local));

        return sessionCount == 0 && _historicalBaselineTokens is null
            ? null
            : new CodexTokenUsageSummary(
                todayTokens,
                localTokens,
                sessionCount,
                capturedAt,
                cacheSessionCount > 0 ? inputTokens : null,
                cacheSessionCount > 0 ? cachedInputTokens : null,
                todayCacheStatsComplete && todayCacheSessionCount > 0 ? todayInputTokens : null,
                todayCacheStatsComplete && todayCacheSessionCount > 0 ? todayCachedInputTokens : null,
                todaySpend,
                yesterdaySpend,
                last30DaysSpend,
                spendHistory)
            {
                ActivityDays = BuildActivityDays(
                    spendBuckets,
                    LocalCalendarDate(now, TimeZoneInfo.Local),
                    TokenActivityView.DefaultWeekCount * 7),
            };
    }

    private DateTimeOffset LatestIndexedWriteAt(DateTimeOffset now)
    {
        var latestTicks = _files.Values
            .Where(file => file.HasTokenData
                && file.LastWriteTimeUtcTicks > DateTimeOffset.MinValue.UtcTicks
                && file.LastWriteTimeUtcTicks <= DateTimeOffset.MaxValue.UtcTicks)
            .Select(file => file.LastWriteTimeUtcTicks)
            .DefaultIfEmpty(now.UtcTicks)
            .Max();
        var indexedAt = new DateTimeOffset(latestTicks, TimeSpan.Zero);
        return indexedAt <= now.ToUniversalTime()
            ? indexedAt
            : now.ToUniversalTime();
    }

    internal static bool TryParseLine(string line, out CodexTokenUsageEvent? item)
    {
        item = null;
        try
        {
            using var document = JsonDocument.Parse(line);
            var root = document.RootElement;
            if (!root.TryGetProperty("timestamp", out var timestampElement)
                || timestampElement.ValueKind != JsonValueKind.String
                || !DateTimeOffset.TryParse(
                    timestampElement.GetString(),
                    CultureInfo.InvariantCulture,
                    DateTimeStyles.AssumeUniversal | DateTimeStyles.AdjustToUniversal,
                    out var capturedAt)
                || !root.TryGetProperty("type", out var outerType)
                || outerType.GetString() != "event_msg"
                || !root.TryGetProperty("payload", out var payload)
                || payload.ValueKind != JsonValueKind.Object
                || !payload.TryGetProperty("type", out var payloadType)
                || payloadType.GetString() != "token_count"
                || !payload.TryGetProperty("info", out var info)
                || info.ValueKind != JsonValueKind.Object
                || !info.TryGetProperty("total_token_usage", out var totalUsage)
                || totalUsage.ValueKind != JsonValueKind.Object
                || !totalUsage.TryGetProperty("total_tokens", out var totalTokensElement)
                || !totalTokensElement.TryGetInt64(out var totalTokens)
                || totalTokens < 0)
            {
                return false;
            }

            long? inputTokens = null;
            long? cachedInputTokens = null;
            long? cacheWriteInputTokens = null;
            long? outputTokens = null;
            if (TryReadNonNegativeInt64(totalUsage, "input_tokens", out var parsedInputTokens)
                && TryReadNonNegativeInt64(totalUsage, "cached_input_tokens", out var parsedCachedInputTokens)
                && parsedCachedInputTokens <= parsedInputTokens)
            {
                inputTokens = parsedInputTokens;
                cachedInputTokens = parsedCachedInputTokens;
                if (TryReadNonNegativeInt64(
                        totalUsage,
                        "cache_write_input_tokens",
                        out var parsedCacheWriteInputTokens)
                    && parsedCacheWriteInputTokens <= parsedInputTokens - parsedCachedInputTokens)
                {
                    cacheWriteInputTokens = parsedCacheWriteInputTokens;
                }
            }
            if (TryReadNonNegativeInt64(totalUsage, "output_tokens", out var parsedOutputTokens)
                && parsedOutputTokens <= totalTokens)
            {
                outputTokens = parsedOutputTokens;
            }

            long? lastTotalTokens = null;
            long? lastInputTokens = null;
            long? lastCachedInputTokens = null;
            long? lastCacheWriteInputTokens = null;
            long? lastOutputTokens = null;
            if (info.TryGetProperty("last_token_usage", out var lastUsage)
                && lastUsage.ValueKind == JsonValueKind.Object)
            {
                if (TryReadNonNegativeInt64(lastUsage, "total_tokens", out var parsedLastTotalTokens)
                    && parsedLastTotalTokens <= totalTokens)
                {
                    lastTotalTokens = parsedLastTotalTokens;
                }
                if (TryReadNonNegativeInt64(lastUsage, "input_tokens", out var parsedLastInputTokens)
                    && TryReadNonNegativeInt64(lastUsage, "cached_input_tokens", out var parsedLastCachedInputTokens)
                    && parsedLastCachedInputTokens <= parsedLastInputTokens
                    && inputTokens is { } cumulativeInput
                    && cachedInputTokens is { } cumulativeCached
                    && parsedLastInputTokens <= cumulativeInput
                    && parsedLastCachedInputTokens <= cumulativeCached)
                {
                    lastInputTokens = parsedLastInputTokens;
                    lastCachedInputTokens = parsedLastCachedInputTokens;
                    if (TryReadNonNegativeInt64(
                            lastUsage,
                            "cache_write_input_tokens",
                            out var parsedLastCacheWriteInputTokens)
                        && parsedLastCacheWriteInputTokens
                            <= parsedLastInputTokens - parsedLastCachedInputTokens
                        && cacheWriteInputTokens is { } cumulativeCacheWrite
                        && parsedLastCacheWriteInputTokens <= cumulativeCacheWrite)
                    {
                        lastCacheWriteInputTokens = parsedLastCacheWriteInputTokens;
                    }
                }
                if (TryReadNonNegativeInt64(lastUsage, "output_tokens", out var parsedLastOutputTokens)
                    && outputTokens is { } cumulativeOutput
                    && parsedLastOutputTokens <= cumulativeOutput)
                {
                    lastOutputTokens = parsedLastOutputTokens;
                }
            }

            item = new CodexTokenUsageEvent(
                capturedAt,
                totalTokens,
                inputTokens,
                cachedInputTokens,
                cacheWriteInputTokens,
                outputTokens,
                lastTotalTokens,
                lastInputTokens,
                lastCachedInputTokens,
                lastCacheWriteInputTokens,
                lastOutputTokens);
            return true;
        }
        catch (Exception exception) when (exception is JsonException or InvalidOperationException)
        {
            return false;
        }
    }
}
