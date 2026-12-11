using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ZGSTokenBar.Core;

public sealed partial class CodexTokenUsageReader
{
    private static CodexTokenUsageFileIndex RefreshSpendIndex(
        FileInfo file,
        CodexTokenUsageFileIndex current,
        CodexTokenUsageFileIndex? previous,
        CodexForkBaseline? forkBaseline,
        DateTimeOffset now,
        CancellationToken cancellationToken)
    {
        if (forkBaseline is { IsFork: true, InheritedUsage: null })
        {
            return current with
            {
                DailyModelUsage = null,
                SpendCurrentModel = null,
                SpendCurrentServiceTier = null,
                SpendLastTotalTokens = null,
                SpendLastInputTokens = null,
                SpendLastCachedInputTokens = null,
                SpendLastCacheWriteInputTokens = null,
                SpendLastOutputTokens = null,
                SpendAccountingVersion = 0,
                SpendScannedLength = null,
            };
        }

        var canIncrement = previous is not null
            && previous.AccountingVersion == CodexTokenUsageIndex.CurrentAccountingVersion
            && previous.SpendAccountingVersion == CodexTokenUsageIndex.CurrentSpendAccountingVersion
            && previous.SpendScannedLength is >= 0
            && previous.SpendScannedLength <= previous.Length
            && file.Length >= previous.Length
            && (file.Length > previous.Length
                || file.LastWriteTimeUtc.Ticks == previous.LastWriteTimeUtcTicks);
        if (!canIncrement
            && ShouldPruneHistoricalSpend(
                current.LatestLocalDate,
                file.LastWriteTimeUtc,
                now,
                TimeZoneInfo.Local))
        {
            return current with
            {
                DailyModelUsage = [],
                SpendCurrentModel = null,
                SpendCurrentServiceTier = null,
                SpendLastTotalTokens = null,
                SpendLastInputTokens = null,
                SpendLastCachedInputTokens = null,
                SpendLastCacheWriteInputTokens = null,
                SpendLastOutputTokens = null,
                SpendAccountingVersion = CodexTokenUsageIndex.CurrentSpendAccountingVersion,
                SpendScannedLength = FindLastCompleteLineOffset(file.FullName, file.Length),
            };
        }
        var dailyUsage = canIncrement
            ? previous!.DailyModelUsage?.ToList() ?? []
            : [];
        SpendScanState state;
        long alreadyCountedTokens = 0;
        if (canIncrement)
        {
            var hasSpendProgress = previous!.SpendLastTotalTokens.HasValue
                || (previous.SpendScannedLength > 0 && previous.HasTokenData);
            if (!hasSpendProgress && forkBaseline?.InheritedUsage is { } forkInherited)
            {
                state = new SpendScanState
                {
                    Model = previous.SpendCurrentModel,
                    ServiceTier = previous.SpendCurrentServiceTier,
                    LastTotalTokens = forkInherited.TotalTokens,
                    LastInputTokens = forkInherited.InputTokens,
                    LastCachedInputTokens = forkInherited.CachedInputTokens,
                    LastCacheWriteInputTokens = forkInherited.CacheWriteInputTokens,
                    LastOutputTokens = forkInherited.OutputTokens,
                    AwaitingForkBaseline = true,
                };
            }
            else
            {
                state = new SpendScanState
                {
                    Model = previous.SpendCurrentModel,
                    ServiceTier = previous.SpendCurrentServiceTier,
                    LastTotalTokens = previous.SpendLastTotalTokens
                        ?? (previous.SpendScannedLength > 0 && previous.HasTokenData ? previous.LastTotalTokens : null),
                    LastInputTokens = previous.SpendLastInputTokens,
                    LastCachedInputTokens = previous.SpendLastCachedInputTokens,
                    LastCacheWriteInputTokens = previous.SpendLastCacheWriteInputTokens,
                    LastOutputTokens = previous.SpendLastOutputTokens,
                };
            }

            if (previous.HasTokenData && previous.SpendScannedLength < previous.Length)
            {
                if (previous.SpendLastTotalTokens is { } spendLast)
                {
                    if (spendLast != previous.LastTotalTokens)
                    {
                        alreadyCountedTokens = PositiveDelta(spendLast, previous.LastTotalTokens);
                    }
                }
                else if (previous.SpendScannedLength == 0)
                {
                    alreadyCountedTokens = previous.TotalTokens;
                }
            }
        }
        else if (forkBaseline?.InheritedUsage is { } inherited)
        {
            state = new SpendScanState
            {
                LastTotalTokens = inherited.TotalTokens,
                LastInputTokens = inherited.InputTokens,
                LastCachedInputTokens = inherited.CachedInputTokens,
                LastCacheWriteInputTokens = inherited.CacheWriteInputTokens,
                LastOutputTokens = inherited.OutputTokens,
                AwaitingForkBaseline = true,
            };
        }
        else
        {
            state = new SpendScanState();
        }

        var start = canIncrement ? previous!.SpendScannedLength!.Value : 0;
        var scannedLength = start;
        if (start < file.Length)
        {
            scannedLength = ScanSpendRange(
                file.FullName,
                start,
                file.Length,
                state,
                dailyUsage,
                now,
                cancellationToken);
        }
        dailyUsage = TrimAndCombineDailyUsage(dailyUsage, now);
        var incrementalTotalDelta = Math.Max(0, state.TokenDelta - alreadyCountedTokens);
        var remainingUnconsumedOverlap = Math.Max(0, alreadyCountedTokens - state.TokenDelta);
        var persistedSpendLastTotal = state.AwaitingForkBaseline ? null : state.LastTotalTokens;
        var persistedLastTotal = canIncrement
            ? SaturatingAdd(persistedSpendLastTotal ?? previous!.LastTotalTokens, remainingUnconsumedOverlap)
            : current.LastTotalTokens;
        return current with
        {
            TotalTokens = canIncrement
                ? SaturatingAdd(previous!.TotalTokens, incrementalTotalDelta)
                : current.TotalTokens,
            LastTotalTokens = persistedLastTotal,
            HasTokenData = canIncrement
                ? previous!.HasTokenData || persistedSpendLastTotal.HasValue
                : current.HasTokenData,
            LatestLocalDate = canIncrement ? state.TokenDay ?? previous!.LatestLocalDate : current.LatestLocalDate,
            LatestDayTokens = canIncrement
                ? state.TokenDay is null ? previous!.LatestDayTokens
                    : SaturatingAdd(
                        previous!.LatestLocalDate == state.TokenDay
                            ? Math.Max(0, previous.LatestDayTokens - alreadyCountedTokens)
                            : 0,
                        state.TokenDayDelta)
                : current.LatestDayTokens,
            DailyModelUsage = dailyUsage,
            SpendCurrentModel = state.Model,
            SpendCurrentServiceTier = state.ServiceTier,
            SpendLastTotalTokens = persistedSpendLastTotal,
            SpendLastInputTokens = state.AwaitingForkBaseline ? null : state.LastInputTokens,
            SpendLastCachedInputTokens = state.AwaitingForkBaseline ? null : state.LastCachedInputTokens,
            SpendLastCacheWriteInputTokens = state.AwaitingForkBaseline ? null : state.LastCacheWriteInputTokens,
            SpendLastOutputTokens = state.AwaitingForkBaseline ? null : state.LastOutputTokens,
            SpendAccountingVersion = CodexTokenUsageIndex.CurrentSpendAccountingVersion,
            SpendScannedLength = scannedLength,
        };
    }

    private static long ScanSpendRange(
        string path,
        long start,
        long end,
        SpendScanState state,
        ICollection<CodexDailyModelUsage> dailyUsage,
        DateTimeOffset now,
        CancellationToken cancellationToken)
    {
        var scan = CodexJsonlReader.ReadRange(path, start, end, discardFirst: false, includeFinal: false, line =>
        {
            if (line.IndexOf("\"token_count\""u8) >= 0
                || line.IndexOf("\"session_meta\""u8) >= 0
                || line.IndexOf("\"turn_context\""u8) >= 0)
            {
                ProcessSpendLine(Encoding.UTF8.GetString(line), state, dailyUsage, now);
            }
            return true;
        }, cancellationToken);
        return scan.LastCompleteOffset;
    }

    private static void ProcessSpendLine(
        string line,
        SpendScanState state,
        ICollection<CodexDailyModelUsage> dailyUsage,
        DateTimeOffset now)
    {
        try
        {
            using var document = JsonDocument.Parse(line);
            var root = document.RootElement;
            if (!root.TryGetProperty("type", out var typeElement)
                || typeElement.ValueKind != JsonValueKind.String
                || !root.TryGetProperty("payload", out var payload)
                || payload.ValueKind != JsonValueKind.Object)
            {
                return;
            }

            var outerType = typeElement.GetString();
            var payloadType = TryReadString(payload, "type");
            if (outerType is "session_meta" or "turn_context"
                || payloadType is "session_meta" or "turn_context")
            {
                if (TryReadString(payload, "model") is { } model
                    && !string.IsNullOrWhiteSpace(model))
                {
                    state.Model = NormalizeModel(model);
                }
                else if (TryReadString(payload, "model_slug") is { } modelSlug
                    && !string.IsNullOrWhiteSpace(modelSlug))
                {
                    state.Model = NormalizeModel(modelSlug);
                }
                if (payload.TryGetProperty("service_tier", out var serviceTier))
                {
                    state.ServiceTier = serviceTier.ValueKind == JsonValueKind.String
                        ? NormalizeServiceTier(serviceTier.GetString())
                        : StandardPricingTier;
                }
            }

            if (outerType != "event_msg"
                || payloadType != "token_count"
                || !TryParseLine(line, out var item)
                || item is null
                || item.CapturedAt > now.AddMinutes(5))
            {
                return;
            }
            ProcessSpendEvent(item, state, dailyUsage, now);
        }
        catch (Exception exception) when (exception is JsonException or InvalidOperationException)
        {
            // Malformed or partially-written JSONL records are ignored locally.
        }
    }

    private static void ProcessSpendEvent(
        CodexTokenUsageEvent item,
        SpendScanState state,
        ICollection<CodexDailyModelUsage> dailyUsage,
        DateTimeOffset now)
    {
        if (state.LastTotalTokens is null)
        {
            state.LastTotalTokens = item.LastTotalTokens is { } lastRequestTotal
                ? item.TotalTokens - lastRequestTotal
                : 0;
            state.LastInputTokens = InitialCounterBaseline(item.InputTokens, item.LastInputTokens);
            state.LastCachedInputTokens = InitialCounterBaseline(
                item.CachedInputTokens,
                item.LastCachedInputTokens);
            state.LastCacheWriteInputTokens = InitialKnownCounterBaseline(
                item.CacheWriteInputTokens,
                item.LastCacheWriteInputTokens);
            state.LastOutputTokens = InitialCounterBaseline(item.OutputTokens, item.LastOutputTokens);
        }

        if (state.AwaitingForkBaseline)
        {
            if (item.TotalTokens < state.LastTotalTokens)
            {
                return;
            }
            state.AwaitingForkBaseline = false;
        }

        var totalDelta = PositiveDelta(state.LastTotalTokens.Value, item.TotalTokens);
        if (state.TokenCutoff is null || item.CapturedAt > state.TokenCutoff)
            state.TokenDelta = SaturatingAdd(state.TokenDelta, totalDelta);
        var tokenDay = LocalDate(item.CapturedAt);
        if (state.TokenDay != tokenDay) state.TokenDayDelta = 0;
        state.TokenDay = tokenDay;
        state.TokenDayDelta = SaturatingAdd(state.TokenDayDelta, totalDelta);
        var inputDelta = CounterDelta(state.LastInputTokens, item.InputTokens);
        var cachedDelta = CounterDelta(state.LastCachedInputTokens, item.CachedInputTokens);
        var cacheWriteDelta = CounterDelta(
            state.LastCacheWriteInputTokens,
            item.CacheWriteInputTokens);
        var outputDelta = CounterDelta(state.LastOutputTokens, item.OutputTokens);
        state.LastTotalTokens = item.TotalTokens;
        state.LastInputTokens = item.InputTokens;
        state.LastCachedInputTokens = item.CachedInputTokens;
        state.LastCacheWriteInputTokens = item.CacheWriteInputTokens;
        state.LastOutputTokens = item.OutputTokens;
        if (totalDelta <= 0) return;

        var localDate = LocalDate(item.CapturedAt);
        if (!IsRetainedSpendDate(localDate, now)) return;
        var model = NormalizeModel(state.Model);
        var pricingTier = NormalizeServiceTier(state.ServiceTier);
        if (inputDelta is not { } input
            || cachedDelta is not { } cached
            || cacheWriteDelta is not { } cacheWrite
            || outputDelta is not { } output
            || cacheWrite > input
            || cached > input - cacheWrite
            || input > totalDelta
            || output > totalDelta - input)
        {
            AddDailyUsage(
                dailyUsage,
                new CodexDailyModelUsage(
                    localDate,
                    model,
                    pricingTier,
                    false,
                    0,
                    0,
                    0,
                    totalDelta));
            return;
        }

        AddDailyUsage(
            dailyUsage,
            new CodexDailyModelUsage(
                localDate,
                model,
                pricingTier,
                input > CodexPricingCatalog.LongContextInputTokenThreshold,
                input,
                cached,
                output,
                totalDelta - input - output,
                cacheWrite));
    }

    private static long? InitialCounterBaseline(long? cumulative, long? lastRequest) =>
        cumulative is not { } total
            ? null
            : lastRequest is { } last && last <= total
                ? total - last
                : 0;

    private static long? InitialKnownCounterBaseline(long? cumulative, long? lastRequest) =>
        cumulative is { } total && lastRequest is { } last && last <= total
            ? total - last
            : null;

    private static long? CounterDelta(long? previous, long? current) =>
        previous is { } before && current is { } after
            ? PositiveDelta(before, after)
            : null;

    private static void AddDailyUsage(
        ICollection<CodexDailyModelUsage> dailyUsage,
        CodexDailyModelUsage item)
    {
        if (!IsValidDailyUsage(item)) return;
        if (dailyUsage is List<CodexDailyModelUsage> list)
        {
            var existingIndex = list.FindIndex(existing =>
                existing.LocalDate == item.LocalDate
                && string.Equals(existing.Model, item.Model, StringComparison.Ordinal)
                && existing.PricingTier == item.PricingTier
                && existing.IsLongContext == item.IsLongContext);
            if (existingIndex >= 0)
            {
                var existing = list[existingIndex];
                list[existingIndex] = existing with
                {
                    InputTokens = SaturatingAdd(existing.InputTokens, item.InputTokens),
                    CachedInputTokens = SaturatingAdd(
                        existing.CachedInputTokens,
                        item.CachedInputTokens),
                    CacheWriteInputTokens = SaturatingAdd(
                        existing.CacheWriteInputTokens,
                        item.CacheWriteInputTokens),
                    OutputTokens = SaturatingAdd(existing.OutputTokens, item.OutputTokens),
                    UnattributedTokens = SaturatingAdd(
                        existing.UnattributedTokens,
                        item.UnattributedTokens),
                };
                return;
            }
        }
        dailyUsage.Add(item);
    }

    private static List<CodexDailyModelUsage> TrimAndCombineDailyUsage(
        IEnumerable<CodexDailyModelUsage> dailyUsage,
        DateTimeOffset now)
    {
        var combined = new List<CodexDailyModelUsage>();
        foreach (var item in dailyUsage.Where(IsValidDailyUsage))
        {
            if (IsRetainedSpendDate(item.LocalDate, now)) AddDailyUsage(combined, item);
        }
        return combined
            .OrderBy(item => item.LocalDate, StringComparer.Ordinal)
            .ThenBy(item => item.Model, StringComparer.Ordinal)
            .ThenBy(item => item.PricingTier, StringComparer.Ordinal)
            .ThenBy(item => item.IsLongContext)
            .ToList();
    }

    private static bool SpendRetentionIsCurrent(
        CodexTokenUsageFileIndex file,
        DateTimeOffset now) =>
        file.DailyModelUsage is not null
        && file.DailyModelUsage.All(item => IsRetainedSpendDate(item.LocalDate, now));

    private static bool IsRetainedSpendDate(string localDate, DateTimeOffset now)
    {
        if (!DateOnly.TryParseExact(
                localDate,
                "yyyy-MM-dd",
                CultureInfo.InvariantCulture,
                DateTimeStyles.None,
                out var date))
        {
            return false;
        }
        var today = LocalCalendarDate(now, TimeZoneInfo.Local);
        var cutoff = today.AddDays(-(SpendRetentionDays - 1));
        return date >= cutoff && date <= today;
    }

    internal static (
        string Today,
        string Yesterday,
        string Last30DaysCutoff) SpendWindowDates(
        DateTimeOffset now,
        TimeZoneInfo timeZone)
    {
        ArgumentNullException.ThrowIfNull(timeZone);
        var today = LocalCalendarDate(now, timeZone);
        return (
            FormatLocalDate(today),
            FormatLocalDate(today.AddDays(-1)),
            FormatLocalDate(today.AddDays(-29)));
    }

    internal static bool ShouldPruneHistoricalSpend(
        string? latestLocalDate,
        DateTimeOffset lastWriteTimeUtc,
        DateTimeOffset now,
        TimeZoneInfo timeZone)
    {
        ArgumentNullException.ThrowIfNull(timeZone);
        var cutoff = LocalCalendarDate(now, timeZone).AddDays(-(SpendRetentionDays - 1));
        if (LocalCalendarDate(lastWriteTimeUtc, timeZone) >= cutoff) return false;
        if (latestLocalDate is null) return true;
        return DateOnly.TryParseExact(
                latestLocalDate,
                "yyyy-MM-dd",
                CultureInfo.InvariantCulture,
                DateTimeStyles.None,
                out var latest)
            && latest < cutoff;
    }

    private static long FindLastCompleteLineOffset(string path, long expectedLength)
    {
        using var stream = new FileStream(
            path,
            FileMode.Open,
            FileAccess.Read,
            FileShare.ReadWrite | FileShare.Delete,
            64 * 1024,
            FileOptions.RandomAccess);
        var end = Math.Min(Math.Max(0, expectedLength), stream.Length);
        if (end == 0) return 0;
        var tailLength = (int)Math.Min(end, MaximumLineBytes + 1L);
        var start = end - tailLength;
        stream.Seek(start, SeekOrigin.Begin);
        var buffer = new byte[tailLength];
        var read = 0;
        while (read < buffer.Length)
        {
            var count = stream.Read(buffer, read, buffer.Length - read);
            if (count <= 0) break;
            read += count;
        }
        var lastNewline = buffer.AsSpan(0, read).LastIndexOf((byte)'\n');
        return lastNewline >= 0 ? start + lastNewline + 1 : 0;
    }

    /// <summary>
    /// Local-day spend totals for the compact activity grid (up to <paramref name="days"/> days,
    /// oldest first). SpendHistory stays a 30-day window for existing consumers.
    /// </summary>
    private static IReadOnlyList<CodexSpendDay> BuildActivityDays(
        IReadOnlyList<CodexDailyModelUsage> usage,
        DateOnly today,
        int days)
    {
        var cutoff = FormatLocalDate(today.AddDays(-(Math.Max(1, days) - 1)));
        var todayText = FormatLocalDate(today);
        return usage
            .Where(item => string.CompareOrdinal(item.LocalDate, cutoff) >= 0
                && string.CompareOrdinal(item.LocalDate, todayText) <= 0)
            .GroupBy(item => item.LocalDate, StringComparer.Ordinal)
            .Select(group => new CodexSpendDay(group.Key, SummarizeSpendPeriod(group)))
            .OrderBy(item => item.LocalDate, StringComparer.Ordinal)
            .ToArray();
    }

    private static CodexSpendPeriod SummarizeSpendPeriod(
        IEnumerable<CodexDailyModelUsage> dailyUsage) =>
        CodexPricingCatalog.SummarizePeriod(dailyUsage.Select(item =>
            new CodexModelTokenUsage(
                item.Model,
                item.InputTokens,
                item.CachedInputTokens,
                item.OutputTokens,
                0,
                item.UnattributedTokens,
                item.IsLongContext,
                item.CacheWriteInputTokens,
                item.PricingTier)));

    private static CodexSpendHistory BuildSpendHistory(
        IReadOnlyList<CodexDailyModelUsage> last30DaysUsage,
        DateOnly today)
    {
        var usageByDay = last30DaysUsage
            .GroupBy(item => item.LocalDate, StringComparer.Ordinal)
            .ToDictionary(
                group => group.Key,
                group => (IReadOnlyList<CodexDailyModelUsage>)group.ToArray(),
                StringComparer.Ordinal);
        var days = Enumerable.Range(0, 30)
            .Select(index =>
            {
                var localDate = FormatLocalDate(today.AddDays(index - 29));
                return new CodexSpendDay(
                    localDate,
                    usageByDay.TryGetValue(localDate, out var usage)
                        ? SummarizeSpendPeriod(usage)
                        : CodexSpendPeriod.Empty);
            })
            .ToArray();

        var last7DaysCutoff = FormatLocalDate(today.AddDays(-6));
        var last7DaysSpend = SummarizeSpendPeriod(last30DaysUsage.Where(item =>
            string.CompareOrdinal(item.LocalDate, last7DaysCutoff) >= 0));
        var models = last30DaysUsage
            .GroupBy(item => SpendModelDisplay(item.Model), StringComparer.Ordinal)
            .Select(group => new CodexSpendModel(
                group.Key,
                SummarizeSpendPeriod(group)))
            .OrderByDescending(item => item.Spend.PricedApiEquivalentUsd)
            .ThenByDescending(item => item.Spend.TotalTokens)
            .ThenBy(item => item.Model, StringComparer.Ordinal)
            .ToArray();

        return new CodexSpendHistory(days, models, last7DaysSpend);
    }

    private static string SpendModelDisplay(string? model)
    {
        var normalized = NormalizeModel(model);
        if (CodexPricingCatalog.TryGetPricing(normalized, out var pricing))
        {
            normalized = pricing.CanonicalModel;
        }
        if (string.IsNullOrWhiteSpace(normalized)
            || normalized.Any(char.IsControl)
            || normalized.Contains('/')
            || normalized.Contains('\\')
            || Guid.TryParse(normalized, out _))
        {
            return UnknownSpendModel;
        }
        return normalized.Length <= MaximumSpendModelDisplayLength
            ? normalized
            : string.Concat(
                normalized.AsSpan(0, MaximumSpendModelDisplayLength - 1),
                "\u2026");
    }

    private static bool IsValidDailyUsage(CodexDailyModelUsage item) =>
        item is not null
        && DateOnly.TryParseExact(
            item.LocalDate,
            "yyyy-MM-dd",
            CultureInfo.InvariantCulture,
            DateTimeStyles.None,
            out _)
        && !string.IsNullOrWhiteSpace(item.PricingTier)
        && item.InputTokens >= 0
        && item.CachedInputTokens >= 0
        && item.CacheWriteInputTokens >= 0
        && item.CacheWriteInputTokens <= item.InputTokens
        && item.CachedInputTokens <= item.InputTokens - item.CacheWriteInputTokens
        && item.OutputTokens >= 0
        && item.UnattributedTokens >= 0;

    private static string? NormalizeModel(string? model) =>
        string.IsNullOrWhiteSpace(model) ? null : model.Trim().ToLowerInvariant();

    private static string NormalizeServiceTier(string? serviceTier)
    {
        if (string.IsNullOrWhiteSpace(serviceTier)) return StandardPricingTier;
        var normalized = serviceTier.Trim().ToLowerInvariant();
        return normalized is "default" or "auto" ? StandardPricingTier : normalized;
    }
}
