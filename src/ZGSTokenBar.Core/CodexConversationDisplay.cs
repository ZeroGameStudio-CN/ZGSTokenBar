namespace ZGSTokenBar.Core;

public sealed record ConversationModelBucket(
    string? Model,
    int SessionCount,
    double LiveMeasuredRate,
    double LiveEstimatedRate)
{
    public int RunningCount { get; init; }
    public long TotalTokens { get; init; }
    public long TotalInputTokens { get; init; }
    public long TotalCachedInputTokens { get; init; }
    public double? CacheHitPercent => TotalInputTokens > 0
        ? Math.Clamp(TotalCachedInputTokens * 100d / TotalInputTokens, 0d, 100d)
        : null;
    public IReadOnlyList<(string Label, int Count)> Efforts { get; init; } = [];
    public IReadOnlyList<(string ProviderId, int Count)> Providers { get; init; } = [];
}

public sealed record ConversationModelSummary(
    int TotalSessions,
    int KnownModelCount,
    IReadOnlyList<ConversationModelBucket> Models)
{
    public static ConversationModelSummary Empty { get; } = new(0, 0, []);
}

public static class CodexConversationDisplay
{
    private sealed class ModelBucketAccumulator(string? displayModel)
    {
        public string? DisplayModel { get; } = displayModel;
        public int Count;
        public int RunningCount;
        public double Measured;
        public double Estimated;
        public long TotalTokens;
        public long TotalInputTokens;
        public long TotalCachedInputTokens;
        public Dictionary<string, (string Display, int Count)> Efforts { get; } = new(StringComparer.OrdinalIgnoreCase);
        public Dictionary<string, int> Providers { get; } = new(StringComparer.Ordinal);
    }

    public static bool IsActive(CodexConversationTurn turn) =>
        turn.LiveRate is { Total: > 0 } || turn.State == "running";

    public static bool MatchesModel(CodexConversationTurn turn, string? modelFilter) =>
        modelFilter is null
            ? string.IsNullOrWhiteSpace(turn.Model)
            : !string.IsNullOrWhiteSpace(turn.Model)
                && string.Equals(turn.Model.Trim(), modelFilter, StringComparison.OrdinalIgnoreCase);

    public static ConversationModelSummary SummarizeModels(IReadOnlyList<CodexConversationTurn> turns)
    {
        if (turns.Count == 0) return ConversationModelSummary.Empty;
        var grouped = new Dictionary<string, ModelBucketAccumulator>(StringComparer.OrdinalIgnoreCase);
        foreach (var turn in turns)
        {
            var model = string.IsNullOrWhiteSpace(turn.Model) ? null : turn.Model.Trim();
            var key = model ?? string.Empty;
            if (!grouped.TryGetValue(key, out var acc))
            {
                acc = new ModelBucketAccumulator(model);
                grouped[key] = acc;
            }
            acc.Count++;
            if (turn.State == "running") acc.RunningCount++;
            if (turn.LiveRate is { Measured: > 0 } live && double.IsFinite(live.Measured))
                acc.Measured += live.Measured;
            if (turn.LiveRate is { Estimated: > 0 } est && double.IsFinite(est.Estimated))
                acc.Estimated += est.Estimated;
            if (turn.InputTokens is not null || turn.OutputTokens > 0)
            {
                var turnTotal = Math.Max(0L, turn.OutputTokens) + Math.Max(0L, turn.InputTokens ?? 0L);
                acc.TotalTokens = long.MaxValue - acc.TotalTokens < turnTotal ? long.MaxValue : acc.TotalTokens + turnTotal;
            }
            if (turn.InputTokens is > 0 and var input && turn.CachedInputTokens is >= 0 and var cached)
            {
                var clampedCached = Math.Min(input, cached);
                acc.TotalInputTokens = long.MaxValue - acc.TotalInputTokens < input ? long.MaxValue : acc.TotalInputTokens + input;
                acc.TotalCachedInputTokens = long.MaxValue - acc.TotalCachedInputTokens < clampedCached ? long.MaxValue : acc.TotalCachedInputTokens + clampedCached;
            }
            if (!string.IsNullOrWhiteSpace(turn.Effort))
            {
                var effort = turn.Effort.Trim();
                acc.Efforts[effort] = acc.Efforts.TryGetValue(effort, out var existingEffort)
                    ? (existingEffort.Display, existingEffort.Count + 1)
                    : (effort, 1);
            }
            var providerId = ObservedOutputRate.NormalizeProviderId(turn.ProviderId);
            if (!string.IsNullOrWhiteSpace(providerId))
            {
                acc.Providers[providerId] = acc.Providers.TryGetValue(providerId, out var existingProvider)
                    ? existingProvider + 1
                    : 1;
            }
        }
        var buckets = grouped.Values
            .Select(acc => new ConversationModelBucket(acc.DisplayModel, acc.Count, acc.Measured, acc.Estimated)
            {
                RunningCount = acc.RunningCount,
                TotalTokens = acc.TotalTokens,
                TotalInputTokens = acc.TotalInputTokens,
                TotalCachedInputTokens = acc.TotalCachedInputTokens,
                Efforts = acc.Efforts.Values
                    .OrderByDescending(e => e.Count)
                    .ThenBy(e => e.Display, StringComparer.OrdinalIgnoreCase)
                    .Select(e => (e.Display, e.Count))
                    .ToArray(),
                Providers = acc.Providers
                    .OrderByDescending(p => p.Value)
                    .ThenBy(p => p.Key, StringComparer.Ordinal)
                    .Select(p => (p.Key, p.Value))
                    .ToArray(),
            })
            .OrderBy(bucket => bucket.Model is null ? 1 : 0)
            .ThenByDescending(bucket => bucket.SessionCount)
            .ThenByDescending(bucket => bucket.LiveMeasuredRate + bucket.LiveEstimatedRate)
            .ThenBy(bucket => bucket.Model, StringComparer.OrdinalIgnoreCase)
            .ToArray();
        var knownCount = buckets.Count(bucket => bucket.Model is not null);
        return new ConversationModelSummary(turns.Count, knownCount, buckets);
    }

    public static IReadOnlyList<CodexConversationTurn> Select(CodexTokenUsageSummary? usage, DateTimeOffset? now = null)
    {
        if (usage is null) return [];
        return Select(usage.ConversationTurns, usage.LiveOutputRate, now ?? DateTimeOffset.UtcNow);
    }

    public static IReadOnlyList<CodexConversationTurn> Select(IReadOnlyList<CodexConversationTurn> turns,
        LiveOutputRate? liveRate, DateTimeOffset now, QuotaSnapshot? quotaSnapshot = null,
        string codexRingWindowMode = DockRingWindowPolicy.Default)
    {
        var rates = liveRate is { } live && now >= live.CapturedAt
            && now - live.CapturedAt <= TimeSpan.FromSeconds(15)
                ? live.Conversations.GroupBy(rate => (rate.SessionId, rate.TurnId))
                    .ToDictionary(group => group.Key, group => group.First())
                : null;
        var selected = turns.Select(turn =>
            {
                var rate = rates?.GetValueOrDefault((turn.SessionId, (string?)turn.TurnId));
                return ReferenceEquals(turn.LiveRate, rate) ? turn : turn with { LiveRate = rate };
            }).Where(HasMetrics).ToArray();
        return quotaSnapshot is null ? selected : AttachInstances(selected, quotaSnapshot, codexRingWindowMode: codexRingWindowMode);
    }

    private static readonly object HomeAccountsGate = new();
    private static (long InstancesTicks, long AccountsTicks, long AuthTicks, long BridgeTicks, long RegisteredAuthTicks, string Home)? _homeAccountsStamp;
    private static IReadOnlyDictionary<string, string> _homeAccounts =
        new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);

    private static long FileStampTicks(string path)
    {
        var file = new FileInfo(path);
        return file.Exists ? file.LastWriteTimeUtc.Ticks : -1;
    }

    private static IReadOnlyDictionary<string, string> CachedHomeAccountIds()
    {
        var cockpitHome = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".antigravity_cockpit");
        var codexHome = CodexQuotaService.CodexHome();
        try
        {
            var current = (
                FileStampTicks(Path.Combine(cockpitHome, "codex_instances.json")),
                FileStampTicks(Path.Combine(cockpitHome, "codex_accounts.json")),
                FileStampTicks(Path.Combine(codexHome, "auth.json")),
                FileStampTicks(InteractiveCodexHomes.RegistryPath),
                InteractiveCodexHomes.Read(InteractiveCodexHomes.RegistryPath).Select(home => FileStampTicks(Path.Combine(home, "auth.json")))
                    .Aggregate(0L, (stamp, ticks) => unchecked(stamp * 31 + ticks)),
                codexHome);
            lock (HomeAccountsGate)
            {
                if (_homeAccountsStamp != current)
                {
                    var bindings = new Dictionary<string, string>(CockpitCodexInstanceActivity.ReadHomeAccountIds(), StringComparer.OrdinalIgnoreCase);
                    foreach (var binding in InteractiveCodexHomes.AccountIds(InteractiveCodexHomes.RegistryPath)) bindings[binding.Key] = binding.Value;
                    _homeAccounts = bindings;
                    _homeAccountsStamp = current;
                }
                return _homeAccounts;
            }
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            return _homeAccounts;
        }
    }

    public static IReadOnlyList<CodexConversationTurn> AttachInstances(
        IReadOnlyList<CodexConversationTurn> rows,
        QuotaSnapshot snapshot,
        IReadOnlyDictionary<string, string>? homeAccountIdsOverride = null,
        IReadOnlyList<string>? instanceHomesOverride = null,
        string codexRingWindowMode = DockRingWindowPolicy.Default)
    {
        if (rows.Count == 0) return rows;
        var codexCards = snapshot.Cards
            .Where(card => card.Provider == ProviderKind.Codex && !card.IsService)
            .ToArray();
        var homeAccounts = homeAccountIdsOverride ?? CachedHomeAccountIds();
        var instanceHomes = instanceHomesOverride ?? (homeAccountIdsOverride is null
            ? InteractiveCodexHomes.Read(InteractiveCodexHomes.RegistryPath) : []);
        var defaultHome = CockpitCodexInstanceActivity.NormalizeDirectory(CodexQuotaService.CodexHome());
        double? RemainingOf(IReadOnlyList<QuotaWindow> windows)
        {
            var selection = DockRingWindowPolicy.Select(windows, codexRingWindowMode);
            return DockRingWindowPolicy.RemainingOf(selection.Primary);
        }
        static int AccountOrdinal(QuotaCard card, QuotaCard[] cards)
        {
            if (cards.Length <= 1) return 0;
            var separator = card.Label.IndexOf('·');
            if (separator >= 0 && int.TryParse(card.Label.AsSpan(separator + 1).Trim(), out var number))
                return number;
            return Array.IndexOf(cards, card) + 1;
        }
        var result = new CodexConversationTurn[rows.Count];
        for (var i = 0; i < rows.Count; i++)
        {
            var turn = rows[i];
            if (!string.IsNullOrWhiteSpace(turn.InstanceLabel))
            {
                result[i] = turn;
                continue;
            }
            var normalizedHome = CockpitCodexInstanceActivity.NormalizeDirectory(turn.CodexHome);
            var instanceNumber = instanceHomes.Select((home, index) => (Home: CockpitCodexInstanceActivity.NormalizeDirectory(home), Number: index + 1))
                .FirstOrDefault(entry => string.Equals(entry.Home, normalizedHome, StringComparison.OrdinalIgnoreCase)).Number;
            var accountId = normalizedHome is not null && homeAccounts.TryGetValue(normalizedHome, out var bound) ? bound : null;
            var quotaIdentity = accountId is null ? null : CodexQuotaService.StableCardKey($"strategy:{accountId}");
            var accountQuota = accountId is null
                ? null
                : snapshot.CodexAccounts.FirstOrDefault(a =>
                    string.Equals(a.AccountId, accountId, StringComparison.Ordinal)
                    || string.Equals(a.QuotaIdentity, quotaIdentity, StringComparison.Ordinal));
            var cardKey = accountQuota?.CardKey
                ?? (accountId is not null ? CodexQuotaService.StableCardKey($"cockpit:{accountId}") : null);
            QuotaCard? card = null;
            if (cardKey is not null)
            {
                card = codexCards.FirstOrDefault(c => string.Equals(c.Key, cardKey, StringComparison.Ordinal));
            }
            if (card is null
                && accountId is null
                && normalizedHome is not null
                && string.Equals(normalizedHome, defaultHome, StringComparison.OrdinalIgnoreCase))
            {
                var nativeKey = CodexQuotaService.StableCardKey("active");
                card = codexCards.FirstOrDefault(c => string.Equals(c.Key, nativeKey, StringComparison.Ordinal));
            }
            if (card is not null)
            {
                var ordinal = AccountOrdinal(card, codexCards);
                var remaining = RemainingOf(card.Windows);
                var label = ordinal > 0 ? $"Codex · {ordinal}" : "Codex";
                result[i] = turn with { InstanceLabel = instanceNumber > 0 ? $"Codex · {instanceNumber}" : label,
                    InstanceNumber = instanceNumber > 0 ? instanceNumber : ordinal, InstanceAccountNumber = ordinal, InstanceRemainingPercent = remaining };
            }
            else if (accountQuota is not null)
            {
                result[i] = turn with { InstanceLabel = instanceNumber > 0 ? $"Codex · {instanceNumber}" : "Codex",
                    InstanceNumber = instanceNumber, InstanceRemainingPercent = RemainingOf(accountQuota.Windows) };
            }
            else
            {
                result[i] = turn with { InstanceLabel = instanceNumber > 0 ? $"Codex · {instanceNumber}" : "Codex", InstanceNumber = instanceNumber };
            }
        }
        return result;
    }

    public static IReadOnlyList<CodexConversationTurn> ActivityRows(
        IReadOnlyList<CodexConversationTurn> conversations,
        int maximumRows = 10)
    {
        if (conversations.Count == 0 || maximumRows <= 0) return [];
        var ranked = conversations
            .Where(IsActive)
            .OrderByDescending(turn => turn.State == "running")
            .ThenByDescending(ActivitySpeed)
            .ThenByDescending(turn => turn.ObservedAt)
            .ThenBy(turn => turn.SessionId, StringComparer.Ordinal)
            .ToArray();
        var selected = new List<CodexConversationTurn>(Math.Min(maximumRows, Math.Max(ranked.Length, 1)));
        var externalReps = new List<CodexConversationTurn>();
        var seenExternalProviders = new HashSet<string>(StringComparer.Ordinal);
        var hasCodex = false;
        foreach (var turn in ranked)
        {
            if (turn.ProviderId is { Length: > 0 } providerId
                && !string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal))
            {
                if (seenExternalProviders.Add(providerId)) externalReps.Add(turn);
            }
            else
            {
                hasCodex = true;
            }
        }

        var reservedExternal = Math.Min(externalReps.Count, Math.Max(0, maximumRows - (hasCodex ? 1 : 0)));
        var codexCap = Math.Max(0, maximumRows - reservedExternal);
        var seenInstances = new HashSet<int>();
        foreach (var turn in ranked)
        {
            if (selected.Count >= codexCap) break;
            if (turn.ProviderId is { Length: > 0 } providerId
                && !string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal))
            {
                continue;
            }
            if (turn.InstanceNumber > 0 && seenInstances.Add(turn.InstanceNumber)) selected.Add(turn);
        }

        for (var i = 0; i < reservedExternal && selected.Count < maximumRows; i++)
        {
            selected.Add(externalReps[i]);
        }

        if (selected.Count < maximumRows)
        {
            var chosen = new HashSet<CodexConversationTurn>(selected);
            foreach (var turn in ranked)
            {
                if (chosen.Add(turn)) selected.Add(turn);
                if (selected.Count == maximumRows) break;
            }
        }

        selected.Sort(CompareActivity);
        if (selected.Count < maximumRows)
        {
            var chosen = new HashSet<CodexConversationTurn>(selected);
            foreach (var turn in conversations.OrderByDescending(turn => turn.ObservedAt))
            {
                if (!chosen.Add(turn)) continue;
                selected.Add(turn);
                if (selected.Count == maximumRows) break;
            }
        }

        return selected;
    }

    /// <summary>
    /// Returns every active conversation sorted by live activity when active sessions exist
    /// (backfilling up to <paramref name="minimumRows"/> with recent completed turns when fewer are active),
    /// or up to <paramref name="maximumRecentRows"/> most recent turns when no session is currently active.
    /// </summary>
    public static IReadOnlyList<CodexConversationTurn> ScrollableActivityRows(
        IReadOnlyList<CodexConversationTurn> conversations,
        int minimumRows = 10,
        int maximumRecentRows = 30)
    {
        if (conversations.Count == 0) return [];
        var active = conversations.Where(IsActive).ToList();
        if (active.Count == 0)
        {
            var limit = Math.Max(1, maximumRecentRows);
            return conversations
                .OrderByDescending(turn => turn.ObservedAt)
                .ThenBy(turn => turn.SessionId, StringComparer.Ordinal)
                .Take(limit)
                .ToArray();
        }
        if (active.Count < Math.Max(1, minimumRows))
            return ActivityRows(conversations, Math.Max(1, minimumRows));

        active.Sort(CompareActivity);
        return active;
    }

    private static int CompareActivity(CodexConversationTurn left, CodexConversationTurn right)
    {
        var running = (right.State == "running").CompareTo(left.State == "running");
        if (running != 0) return running;
        var speed = ActivitySpeed(right).CompareTo(ActivitySpeed(left));
        if (speed != 0) return speed;
        var observed = right.ObservedAt.CompareTo(left.ObservedAt);
        if (observed != 0) return observed;
        return string.CompareOrdinal(left.SessionId, right.SessionId);
    }

    private static double ActivitySpeed(CodexConversationTurn turn) => turn.LiveRate?.Measured ?? 0;

    private static bool HasMetrics(CodexConversationTurn turn) => turn.LiveRate is not null || turn.NewInputTokens is not null
        || turn.UsageComplete || turn.OutputTokens > 0 || turn.CachedInputTokens is not null
        || turn.ApiEquivalentUsd is not null || turn.OutputTokensPerSecond is not null || turn.FirstTokenSeconds is not null;

    public static int ColumnMask(IReadOnlyList<CodexConversationTurn> rows)
    {
        var mask = 7; // Name, state and start time are always meaningful for retained rows.
        if (rows.Any(row => row.NewInputTokens is not null)) mask |= 1 << 3;
        if (rows.Any(row => row.UsageComplete || row.OutputTokens > 0)) mask |= 1 << 4;
        if (rows.Any(row => row.CachedInputTokens is not null)) mask |= 1 << 5;
        if (rows.Any(row => row.CacheHitPercent is not null)) mask |= 1 << 6;
        if (rows.Any(row => row.ApiEquivalentUsd is not null)) mask |= 1 << 7;
        if (rows.Any(row => row.OutputTokensPerSecond is { } rate && double.IsFinite(rate))) mask |= 1 << 8;
        if (rows.Any(row => row.FirstTokenSeconds is { } first && double.IsFinite(first))) mask |= 1 << 9;
        if (rows.Any(row => row.LiveRate is not null)) mask |= 1 << 10;
        return mask;
    }
}
