using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ZGSTokenBar.Core;

public sealed record CodexTokenUsageSummary(
    long TodayTokens,
    long LocalTokens,
    int SessionCount,
    DateTimeOffset CapturedAt,
    long? InputTokens = null,
    long? CachedInputTokens = null,
    long? TodayInputTokens = null,
    long? TodayCachedInputTokens = null,
    CodexSpendPeriod? TodaySpend = null,
    CodexSpendPeriod? YesterdaySpend = null,
    CodexSpendPeriod? Last30DaysSpend = null,
    CodexSpendHistory? SpendHistory = null)
{
    /// <summary>Per-day spend totals covering the compact activity window (older than SpendHistory).</summary>
    public IReadOnlyList<CodexSpendDay> ActivityDays { get; init; } = [];
    public IReadOnlyList<CodexConversationTurn> RecentTurns { get; init; } = [];
    public IReadOnlyList<CodexConversationTurn> ConversationHistory { get; init; } = [];
    public int PendingConversationCount { get; init; }
    public int ConversationCheckpointRestoredCount { get; init; }
    public long ConversationRestoredBytes { get; init; }
    public long ConversationScannedBytes { get; init; }
    public int ConversationCheckpointFailures { get; init; }
    [JsonIgnore]
    public CodexLiveRateFeed? LiveRateFeed { get; init; }
    [JsonIgnore]
    public LiveOutputRate? LiveOutputRate { get; init; }
    public IReadOnlyList<CodexConversationTurn> ConversationTurns =>
        ConversationHistory
            .Concat(RecentTurns)
            .GroupBy(turn => $"{turn.SessionId}\u001f{turn.TurnId}", StringComparer.Ordinal)
            .Select(group => group.OrderByDescending(turn => turn.ObservedAt).First())
            .OrderByDescending(turn => turn.ObservedAt)
            .ToArray();
    public static CodexTokenUsageSummary? ApplyCumulativeFloor(
        CodexTokenUsageSummary? summary,
        long? cumulativeFloor,
        DateTimeOffset capturedAt)
    {
        if (cumulativeFloor is not >= 0) return summary;
        if (summary is null)
        {
            return new CodexTokenUsageSummary(0, cumulativeFloor.Value, 0, capturedAt);
        }
        return cumulativeFloor > summary.LocalTokens
            ? summary with { LocalTokens = cumulativeFloor.Value }
            : summary;
    }

    public double? TodayCacheHitPercent => CacheHitPercent(TodayInputTokens, TodayCachedInputTokens);
    public double? TotalCacheHitPercent => CacheHitPercent(InputTokens, CachedInputTokens);

    private static double? CacheHitPercent(long? inputTokens, long? cachedInputTokens) =>
        inputTokens is > 0
        && cachedInputTokens is >= 0
        && cachedInputTokens <= inputTokens
            ? cachedInputTokens.Value * 100d / inputTokens.Value
            : null;
}

public sealed record CodexSpendDay(
    string LocalDate,
    CodexSpendPeriod Spend);

public sealed record CodexSpendModel(
    string Model,
    CodexSpendPeriod Spend);

public sealed record CodexSpendHistory(
    IReadOnlyList<CodexSpendDay> Days,
    IReadOnlyList<CodexSpendModel> Models,
    CodexSpendPeriod Last7DaysSpend);

public sealed class CodexTokenUsageIndex
{
    public const int CurrentSchemaVersion = 9;
    public const int CurrentAccountingVersion = 2;
    public const int CurrentSpendAccountingVersion = 3;
    public const int ConversationHistoryLimit = 500;
    public const int ConversationHistoryRetentionDays = 90;

    [JsonConverter(typeof(CodexTokenIndexSchemaConverter))]
    public int SchemaVersion { get; set; } = CurrentSchemaVersion;
    public List<CodexTokenUsageFileIndex> Files { get; set; } = [];
    public List<CodexConversationTurn> ConversationHistory { get; set; } = [];
    public long? HistoricalBaselineTokens { get; set; }
    public DateTimeOffset? HistoricalBaselineAt { get; set; }

    public CodexTokenUsageIndex WithHistoricalBaseline(long tokens, DateTimeOffset at)
    {
        if (tokens < 0 || HistoricalBaselineTokens is not null) throw new InvalidOperationException("A non-negative historical baseline can only be established once.");
        return new CodexTokenUsageIndex
        {
            HistoricalBaselineTokens = tokens,
            HistoricalBaselineAt = at,
            ConversationHistory = ConversationHistory,
            Files = Files.Select(file => file with
            {
                BaselineTokens = file.AccountingVersion == CurrentAccountingVersion ? file.TotalTokens : null,
            }).ToList(),
        };
    }
}

internal sealed class CodexTokenIndexSchemaConverter : JsonConverter<int>
{
    public override int Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)
    {
        if (reader.TokenType != JsonTokenType.Number || !reader.TryGetInt32(out var version)
            || version is < 1 or > CodexTokenUsageIndex.CurrentSchemaVersion)
            throw new JsonException("Unsupported Codex token usage index schema.");
        return version;
    }
    public override void Write(Utf8JsonWriter writer, int value, JsonSerializerOptions options) => writer.WriteNumberValue(value);
}

public sealed record CodexDailyModelUsage(
    string LocalDate,
    string? Model,
    string PricingTier,
    bool IsLongContext,
    long InputTokens,
    long CachedInputTokens,
    long OutputTokens,
    long UnattributedTokens = 0,
    long CacheWriteInputTokens = 0);

public sealed record CodexTokenUsageFileIndex(
    string Key,
    long Length,
    long LastWriteTimeUtcTicks,
    bool HasTokenData,
    long TotalTokens,
    long LastTotalTokens,
    string? LatestLocalDate,
    long LatestDayTokens,
    long? InputTokens = null,
    long? CachedInputTokens = null,
    long? LastInputTokens = null,
    long? LastCachedInputTokens = null,
    long? LatestDayInputTokens = null,
    long? LatestDayCachedInputTokens = null,
    int AccountingVersion = 0,
    bool? LegacyLifetimeOnly = null,
    List<CodexDailyModelUsage>? DailyModelUsage = null,
    string? SpendCurrentModel = null,
    string? SpendCurrentServiceTier = null,
    long? SpendLastTotalTokens = null,
    long? SpendLastInputTokens = null,
    long? SpendLastCachedInputTokens = null,
    long? SpendLastOutputTokens = null,
    int SpendAccountingVersion = 0,
    long? SpendLastCacheWriteInputTokens = null,
    long? SpendScannedLength = null,
    long? BaselineTokens = null);

public sealed record CodexTokenUsageReadResult(
    CodexTokenUsageSummary? Summary,
    CodexTokenUsageIndex Index,
    bool Changed)
{
    internal IReadOnlyList<string> RecentSessionPaths { get; init; } = [];
}

internal sealed record CodexTokenUsageEvent(
    DateTimeOffset CapturedAt,
    long TotalTokens,
    long? InputTokens,
    long? CachedInputTokens,
    long? CacheWriteInputTokens,
    long? OutputTokens,
    long? LastTotalTokens,
    long? LastInputTokens,
    long? LastCachedInputTokens,
    long? LastCacheWriteInputTokens,
    long? LastOutputTokens);

internal sealed record CodexForkMetadata(
    string ParentThreadId,
    DateTimeOffset ForkedAt);

internal sealed record CodexForkBaseline(
    bool IsFork,
    CodexTokenUsageEvent? InheritedUsage);

internal sealed record CodexForkBaselineRequest(
    string Key,
    DateTimeOffset ForkedAt);
