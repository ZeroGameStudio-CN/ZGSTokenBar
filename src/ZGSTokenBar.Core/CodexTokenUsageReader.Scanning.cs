using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ZGSTokenBar.Core;

public sealed partial class CodexTokenUsageReader
{
    private static CodexTokenUsageFileIndex RefreshFile(
        FileInfo file,
        string key,
        CodexTokenUsageFileIndex? previous,
        CodexForkBaseline? forkBaseline,
        DateTimeOffset now,
        CancellationToken cancellationToken)
    {
        file.Refresh();
        var length = file.Length;
        var lastWriteTicks = file.LastWriteTimeUtc.Ticks;
        // An older restored copy must not replace the durable session ledger.
        if (previous is { AccountingVersion: CodexTokenUsageIndex.CurrentAccountingVersion }
            && length < previous.Length) return previous;
        if (previous is not null
            && previous.AccountingVersion == CodexTokenUsageIndex.CurrentAccountingVersion
            && previous.SpendAccountingVersion == CodexTokenUsageIndex.CurrentSpendAccountingVersion
            && previous.SpendScannedLength is >= 0
            && previous.SpendScannedLength <= previous.Length
            && SpendRetentionIsCurrent(previous, now)
            && previous.Length == length
            && previous.LastWriteTimeUtcTicks == lastWriteTicks)
        {
            return previous;
        }

        var canIncrement = previous is not null
            && previous.AccountingVersion == CodexTokenUsageIndex.CurrentAccountingVersion
            && length >= previous.Length;
        if (!canIncrement
            && forkBaseline is { IsFork: true, InheritedUsage: null })
        {
            return UnresolvedForkIndex(previous, key, length, lastWriteTicks);
        }
        var needsDayBaseline = !canIncrement
            || previous!.LatestLocalDate != LocalDate(now)
            || previous.LatestDayInputTokens is null
            || previous.LatestDayCachedInputTokens is null;
        var needsInitialBaseline = !canIncrement
            || !previous!.HasTokenData
            || previous.InputTokens is null
            || previous.CachedInputTokens is null
            || previous.LastInputTokens is null
            || previous.LastCachedInputTokens is null;
        var probe = ProbeFile(
            file.FullName,
            length,
            now,
            needsDayBaseline,
            needsInitialBaseline,
            cancellationToken);
        if (probe.Latest is null)
        {
            var tokenOnly = canIncrement
                ? previous! with { Length = length, LastWriteTimeUtcTicks = lastWriteTicks }
                : EmptyIndex(key, length, lastWriteTicks);
            return RefreshSpendIndex(
                file,
                tokenOnly,
                previous,
                forkBaseline,
                now,
                cancellationToken);
        }

        if (canIncrement)
        {
            var delta = previous!.HasTokenData
                ? PositiveDelta(previous.LastTotalTokens, probe.Latest.TotalTokens)
                : TokensSinceFileStart(probe.First, probe.Latest, forkBaseline?.InheritedUsage);
            var unresolvedFork = forkBaseline is { IsFork: true, InheritedUsage: null };
            var canIncrementCache = !unresolvedFork
                && previous.InputTokens.HasValue
                && previous.CachedInputTokens.HasValue
                && previous.LastInputTokens.HasValue
                && previous.LastCachedInputTokens.HasValue
                && probe.Latest.InputTokens.HasValue
                && probe.Latest.CachedInputTokens.HasValue;
            var appendedDate = LocalDate(probe.Latest.CapturedAt);
            var canIncrementTodayCache = canIncrementCache
                && previous.LatestLocalDate == appendedDate
                && previous.LatestDayInputTokens.HasValue
                && previous.LatestDayCachedInputTokens.HasValue;
            var todayCache = unresolvedFork
                ? (InputTokens: (long?)null, CachedInputTokens: (long?)null)
                : canIncrementTodayCache
                ? (
                    InputTokens: (long?)SaturatingAdd(
                        previous.LatestDayInputTokens!.Value,
                        PositiveDelta(
                            previous.LastInputTokens!.Value,
                            probe.Latest.InputTokens!.Value)),
                    CachedInputTokens: (long?)SaturatingAdd(
                        previous.LatestDayCachedInputTokens!.Value,
                        PositiveDelta(
                            previous.LastCachedInputTokens!.Value,
                            probe.Latest.CachedInputTokens!.Value)))
                : CacheTokensOnCurrentDay(
                    probe.Events,
                    probe.First,
                    probe.Latest,
                    forkBaseline?.InheritedUsage,
                    now);
            var current = previous with
            {
                Length = length,
                LastWriteTimeUtcTicks = lastWriteTicks,
                HasTokenData = true,
                TotalTokens = SaturatingAdd(previous.TotalTokens, delta),
                LastTotalTokens = probe.Latest.TotalTokens,
                LatestLocalDate = appendedDate,
                LatestDayTokens = previous.LatestLocalDate == appendedDate
                    ? SaturatingAdd(previous.LatestDayTokens, delta)
                    : TokensOnCurrentDay(
                        probe.Events,
                        probe.First,
                        probe.Latest,
                        forkBaseline?.InheritedUsage,
                        now),
                InputTokens = unresolvedFork || probe.Latest.InputTokens is null
                    ? null
                    : canIncrementCache
                        ? SaturatingAdd(
                            previous.InputTokens!.Value,
                            PositiveDelta(
                                previous.LastInputTokens!.Value,
                                probe.Latest.InputTokens.Value))
                        : CacheTokensSinceFileStart(
                            probe.First,
                            probe.Latest,
                            forkBaseline?.InheritedUsage).InputTokens,
                CachedInputTokens = unresolvedFork || probe.Latest.CachedInputTokens is null
                    ? null
                    : canIncrementCache
                        ? SaturatingAdd(
                            previous.CachedInputTokens!.Value,
                            PositiveDelta(
                                previous.LastCachedInputTokens!.Value,
                                probe.Latest.CachedInputTokens.Value))
                        : CacheTokensSinceFileStart(
                            probe.First,
                            probe.Latest,
                            forkBaseline?.InheritedUsage).CachedInputTokens,
                LastInputTokens = probe.Latest.InputTokens,
                LastCachedInputTokens = probe.Latest.CachedInputTokens,
                LatestDayInputTokens = todayCache.InputTokens,
                LatestDayCachedInputTokens = todayCache.CachedInputTokens,
            };
            return RefreshSpendIndex(
                file,
                current,
                previous,
                forkBaseline,
                now,
                cancellationToken);
        }

        var latestDate = LocalDate(probe.Latest.CapturedAt);
        var inheritedUsage = forkBaseline?.InheritedUsage;
        var initialCache = CacheTokensSinceFileStart(probe.First, probe.Latest, inheritedUsage);
        var initialTodayCache = CacheTokensOnCurrentDay(
            probe.Events,
            probe.First,
            probe.Latest,
            inheritedUsage,
            now);
        var rebuilt = new CodexTokenUsageFileIndex(
            key,
            length,
            lastWriteTicks,
            true,
            TokensSinceFileStart(probe.First, probe.Latest, inheritedUsage),
            probe.Latest.TotalTokens,
            latestDate,
            TokensOnCurrentDay(probe.Events, probe.First, probe.Latest, inheritedUsage, now),
            initialCache.InputTokens,
            initialCache.CachedInputTokens,
            probe.Latest.InputTokens,
            probe.Latest.CachedInputTokens,
            initialTodayCache.InputTokens,
            initialTodayCache.CachedInputTokens,
            CodexTokenUsageIndex.CurrentAccountingVersion);
        return RefreshSpendIndex(
            file,
            rebuilt,
            previous,
            forkBaseline,
            now,
            cancellationToken);
    }

    private static long TokensOnCurrentDay(
        IReadOnlyList<CodexTokenUsageEvent> events,
        CodexTokenUsageEvent? first,
        CodexTokenUsageEvent latest,
        CodexTokenUsageEvent? inheritedUsage,
        DateTimeOffset now)
    {
        var today = LocalDate(now);
        if (LocalDate(latest.CapturedAt) != today) return 0;
        var baseline = events.LastOrDefault(item =>
            item.CapturedAt <= now.AddMinutes(5)
            && string.CompareOrdinal(LocalDate(item.CapturedAt), today) < 0);
        return baseline is null
            ? TokensSinceFileStart(first, latest, inheritedUsage)
            : PositiveDelta(baseline.TotalTokens, latest.TotalTokens);
    }

    private static (long? InputTokens, long? CachedInputTokens) CacheTokensOnCurrentDay(
        IReadOnlyList<CodexTokenUsageEvent> events,
        CodexTokenUsageEvent? first,
        CodexTokenUsageEvent latest,
        CodexTokenUsageEvent? inheritedUsage,
        DateTimeOffset now)
    {
        var today = LocalDate(now);
        if (LocalDate(latest.CapturedAt) != today) return (0, 0);
        if (latest.InputTokens is not { } latestInput
            || latest.CachedInputTokens is not { } latestCached)
        {
            return (null, null);
        }

        var baseline = events.LastOrDefault(item =>
            item.CapturedAt <= now.AddMinutes(5)
            && string.CompareOrdinal(LocalDate(item.CapturedAt), today) < 0);
        if (baseline is null) return CacheTokensSinceFileStart(first, latest, inheritedUsage);
        if (baseline.InputTokens is not { } baselineInput
            || baseline.CachedInputTokens is not { } baselineCached)
        {
            return (null, null);
        }

        return (
            PositiveDelta(baselineInput, latestInput),
            PositiveDelta(baselineCached, latestCached));
    }

    private static long TokensSinceFileStart(
        CodexTokenUsageEvent? first,
        CodexTokenUsageEvent latest,
        CodexTokenUsageEvent? inheritedUsage)
    {
        if (inheritedUsage is not null)
        {
            return PositiveDelta(inheritedUsage.TotalTokens, latest.TotalTokens);
        }
        if (first is null) return latest.TotalTokens;
        var inheritedBaseline = first.LastTotalTokens is { } firstRequest
            ? first.TotalTokens - firstRequest
            : 0;
        return PositiveDelta(inheritedBaseline, latest.TotalTokens);
    }

    private static (long? InputTokens, long? CachedInputTokens) CacheTokensSinceFileStart(
        CodexTokenUsageEvent? first,
        CodexTokenUsageEvent latest,
        CodexTokenUsageEvent? inheritedUsage)
    {
        if (latest.InputTokens is not { } latestInput
            || latest.CachedInputTokens is not { } latestCached)
        {
            return (null, null);
        }
        if (inheritedUsage is not null)
        {
            if (inheritedUsage.InputTokens is not { } inheritedInput
                || inheritedUsage.CachedInputTokens is not { } inheritedCached)
            {
                return (null, null);
            }
            var inheritedInputDelta = PositiveDelta(inheritedInput, latestInput);
            var inheritedCachedDelta = PositiveDelta(inheritedCached, latestCached);
            return inheritedCachedDelta <= inheritedInputDelta
                ? (inheritedInputDelta, inheritedCachedDelta)
                : (null, null);
        }
        if (first?.InputTokens is not { } firstInput
            || first.CachedInputTokens is not { } firstCached
            || first.LastInputTokens is not { } firstRequestInput
            || first.LastCachedInputTokens is not { } firstRequestCached)
        {
            return (latestInput, latestCached);
        }

        var input = PositiveDelta(firstInput - firstRequestInput, latestInput);
        var cached = PositiveDelta(firstCached - firstRequestCached, latestCached);
        return cached <= input ? (input, cached) : (null, null);
    }

    private static TokenProbe ProbeFile(
        string path,
        long length,
        DateTimeOffset now,
        bool needTodayBaseline,
        bool needInitialBaseline,
        CancellationToken cancellationToken)
    {
        var today = LocalDate(now);
        var first = needInitialBaseline
            ? TryReadFirstTokenEvent(path, now.AddMinutes(5), cancellationToken)
            : null;
        var startedToday = needTodayBaseline
            && TryReadFirstTimestamp(path, cancellationToken) is { } startedAt
            && LocalDate(startedAt) == today;
        var probeBytes = Math.Min(length, InitialTailBytes);
        while (probeBytes > 0)
        {
            var start = Math.Max(0, length - probeBytes);
            var events = ScanRange(path, start, length, start > 0, cancellationToken);
            var latest = events.LastOrDefault(item => item.CapturedAt <= now.AddMinutes(5));
            var complete = latest is not null
                && (!needTodayBaseline
                    || LocalDate(latest.CapturedAt) != today
                    || startedToday
                    || events.Any(item => string.CompareOrdinal(LocalDate(item.CapturedAt), today) < 0)
                    || start == 0);
            if (complete) return new TokenProbe(first, latest, events);
            if (start == 0) return new TokenProbe(first, latest, events);
            if (probeBytes >= MaximumTailProbeBytes)
            {
                events = ScanRange(path, 0, length, false, cancellationToken);
                latest = events.LastOrDefault(item => item.CapturedAt <= now.AddMinutes(5));
                return new TokenProbe(first, latest, events);
            }
            probeBytes = Math.Min(length, Math.Min(MaximumTailProbeBytes, probeBytes * 2));
        }
        return new TokenProbe(first, null, []);
    }

    private static IReadOnlyList<CodexTokenUsageEvent> ScanRange(
        string path,
        long start,
        long end,
        bool discardPartialLine,
        CancellationToken cancellationToken)
    {
        var events = new List<CodexTokenUsageEvent>();
        CodexJsonlReader.ReadRange(path, start, end, discardPartialLine, includeFinal: true, line =>
        {
            if (ParseTokenLine(line) is { } item) events.Add(item);
            return true;
        }, cancellationToken);
        return events;
    }

    private static CodexTokenUsageEvent? TryReadFirstTokenEvent(
        string path,
        DateTimeOffset latestAllowed,
        CancellationToken cancellationToken)
    {
        using var stream = CodexJsonlReader.Open(path);
        CodexTokenUsageEvent? first = null;
        CodexJsonlReader.Read(stream, long.MaxValue, discardFirst: false, includeFinal: true, line =>
        {
            if (ParseTokenLine(line) is not { } item || item.CapturedAt > latestAllowed) return true;
            first = item;
            return false;
        }, cancellationToken);
        return first;
    }

    private static CodexTokenUsageEvent? ParseTokenLine(ReadOnlySpan<byte> line)
    {
        if (line.IndexOf("\"token_count\""u8) < 0) return null;
        return TryParseLine(Encoding.UTF8.GetString(line), out var item) ? item : null;
    }

    private static DateTimeOffset? TryReadFirstTimestamp(string path, CancellationToken cancellationToken)
    {
        try
        {
            using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            using var buffer = new MemoryStream(Math.Min(MaximumLineBytes, 64 * 1024));
            while (buffer.Length < MaximumLineBytes)
            {
                cancellationToken.ThrowIfCancellationRequested();
                var value = stream.ReadByte();
                if (value < 0 || value == '\n') break;
                buffer.WriteByte((byte)value);
            }
            if (buffer.Length == 0 || buffer.Length >= MaximumLineBytes) return null;
            using var document = JsonDocument.Parse(buffer.GetBuffer().AsMemory(0, (int)buffer.Length));
            var timestamp = document.RootElement.GetProperty("timestamp").GetString();
            return DateTimeOffset.TryParse(
                timestamp,
                CultureInfo.InvariantCulture,
                DateTimeStyles.AssumeUniversal | DateTimeStyles.AdjustToUniversal,
                out var parsed)
                ? parsed
                : null;
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException or JsonException or KeyNotFoundException)
        {
            return null;
        }
    }

    private static CodexTokenUsageFileIndex EmptyIndex(string key, long length, long lastWriteTicks) =>
        new(
            key,
            length,
            lastWriteTicks,
            false,
            0,
            0,
            null,
            0,
            AccountingVersion: CodexTokenUsageIndex.CurrentAccountingVersion);

    private static CodexTokenUsageFileIndex UnresolvedForkIndex(
        CodexTokenUsageFileIndex? previous,
        string key,
        long length,
        long lastWriteTicks) =>
        previous is null
            ? new CodexTokenUsageFileIndex(
                key,
                length,
                lastWriteTicks,
                false,
                0,
                0,
                null,
                0,
                LegacyLifetimeOnly: false)
            : previous with
            {
                Length = length,
                LastWriteTimeUtcTicks = lastWriteTicks,
                AccountingVersion = 0,
                LegacyLifetimeOnly = false,
            };

    private static string FileKey(string fileName) => SessionFileKey(fileName);

    internal static DateOnly LocalCalendarDate(DateTimeOffset value, TimeZoneInfo timeZone)
    {
        ArgumentNullException.ThrowIfNull(timeZone);
        return DateOnly.FromDateTime(TimeZoneInfo.ConvertTime(value, timeZone).DateTime);
    }

    private static string LocalDate(DateTimeOffset value) =>
        FormatLocalDate(LocalCalendarDate(value, TimeZoneInfo.Local));

    private static string FormatLocalDate(DateOnly value) =>
        value.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);

    private static long PositiveDelta(long previous, long current) =>
        current >= previous ? current - previous : current;

    private static bool TryReadNonNegativeInt64(
        JsonElement owner,
        string propertyName,
        out long value)
    {
        value = 0;
        return owner.TryGetProperty(propertyName, out var element)
            && element.ValueKind == JsonValueKind.Number
            && element.TryGetInt64(out value)
            && value >= 0;
    }

    private static long SaturatingAdd(long left, long right) =>
        right > long.MaxValue - left ? long.MaxValue : left + right;

    private sealed record TokenProbe(
        CodexTokenUsageEvent? First,
        CodexTokenUsageEvent? Latest,
        IReadOnlyList<CodexTokenUsageEvent> Events);

    private sealed class SpendScanState
    {
        public long TokenDelta { get; set; }
        public DateTimeOffset? TokenCutoff { get; set; }
        public string? TokenDay { get; set; }
        public long TokenDayDelta { get; set; }
        public string? Model { get; set; }
        public string? ServiceTier { get; set; }
        public long? LastTotalTokens { get; set; }
        public long? LastInputTokens { get; set; }
        public long? LastCachedInputTokens { get; set; }
        public long? LastCacheWriteInputTokens { get; set; }
        public long? LastOutputTokens { get; set; }
        public bool AwaitingForkBaseline { get; set; }
    }
}
