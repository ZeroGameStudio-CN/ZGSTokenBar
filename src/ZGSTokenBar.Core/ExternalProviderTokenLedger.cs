using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ZGSTokenBar.Core;

public enum TokenBreakdownPeriod
{
    Today,
    Week,
    ThirtyDays,
    AllTime,
}

public readonly record struct TokenCacheCounters(
    long InputTokens,
    long CachedReadTokens,
    long CacheWriteTokens = 0)
{
    public bool HasInput => InputTokens > 0;

    public double? CacheHitPercent =>
        InputTokens > 0 && CachedReadTokens >= 0 && CachedReadTokens <= InputTokens
            ? CachedReadTokens * 100d / InputTokens
            : null;

    public TokenCacheCounters Add(TokenCacheCounters other) => new(
        TokenActivityView.SaturatingAdd(InputTokens, other.InputTokens),
        TokenActivityView.SaturatingAdd(CachedReadTokens, other.CachedReadTokens),
        TokenActivityView.SaturatingAdd(CacheWriteTokens, other.CacheWriteTokens));
}

public sealed record TokenCacheSummary(
    long? TodayInput,
    long? TodayRead,
    long? TodayWrite,
    double? TodayHitPercent,
    long? TotalInput,
    long? TotalRead,
    long? TotalWrite,
    double? TotalHitPercent)
{
    public double? EffectiveHitPercent => TodayHitPercent ?? TotalHitPercent;

    public static TokenCacheSummary? FromCounters(TokenCacheCounters today, TokenCacheCounters total)
    {
        if (!today.HasInput && !total.HasInput) return null;
        return new TokenCacheSummary(
            today.HasInput ? today.InputTokens : null,
            today.HasInput ? today.CachedReadTokens : null,
            today.HasInput && today.CacheWriteTokens > 0 ? today.CacheWriteTokens : null,
            today.CacheHitPercent,
            total.HasInput ? total.InputTokens : null,
            total.HasInput ? total.CachedReadTokens : null,
            total.HasInput && total.CacheWriteTokens > 0 ? total.CacheWriteTokens : null,
            total.CacheHitPercent);
    }
}

public sealed record ProviderTokenShare(
    string ProviderId,
    string DisplayName,
    long Tokens,
    double SharePercent)
{
    public double? CacheHitPercent { get; init; }
    public long? InputTokens { get; init; }
    public long? CacheReadTokens { get; init; }
    public long? CacheWriteTokens { get; init; }
}

public sealed record ProviderTokenBreakdown(
    IReadOnlyDictionary<TokenBreakdownPeriod, IReadOnlyList<ProviderTokenShare>> Periods)
{
    public IReadOnlyList<ProviderTokenShare> For(TokenBreakdownPeriod period) =>
        Periods.TryGetValue(period, out var shares) ? shares : [];

    public bool HasAnyTokens => Periods.Values.Any(shares => shares.Count > 0);
}

public sealed record ExternalProviderTokenSummary(
    IReadOnlyDictionary<string, IReadOnlyDictionary<DateOnly, long>> ByProviderDay,
    IReadOnlyDictionary<string, long> ByProviderTotal,
    DateTimeOffset UpdatedAt)
{
    public IReadOnlyDictionary<string, IReadOnlyDictionary<DateOnly, TokenCacheCounters>> ByProviderDayCache { get; init; } =
        new Dictionary<string, IReadOnlyDictionary<DateOnly, TokenCacheCounters>>(StringComparer.Ordinal);

    public IReadOnlyDictionary<string, TokenCacheCounters> ByProviderCacheTotal { get; init; } =
        new Dictionary<string, TokenCacheCounters>(StringComparer.Ordinal);

    public long TotalTokens
    {
        get
        {
            long sum = 0;
            foreach (var tokens in ByProviderTotal.Values)
            {
                if (tokens > 0) sum = TokenActivityView.SaturatingAdd(sum, tokens);
            }
            return sum;
        }
    }
}

public sealed record ProviderTokenActivitySnapshot(
    string ProviderId,
    string DisplayName,
    TokenActivityView Activity,
    TokenCacheSummary? Cache);

public sealed record AggregatedTokenUsage(
    TokenActivityView Activity,
    long TodayTokens,
    long AllTimeTotal,
    ProviderTokenBreakdown Breakdown)
{
    public TokenCacheSummary? AllCache { get; init; }
    public IReadOnlyDictionary<string, ProviderTokenActivitySnapshot> ByProvider { get; init; } =
        new Dictionary<string, ProviderTokenActivitySnapshot>(StringComparer.Ordinal);
    public IReadOnlyDictionary<DateOnly, IReadOnlyList<ProviderTokenShare>> DailyProviderShares { get; init; } =
        new Dictionary<DateOnly, IReadOnlyList<ProviderTokenShare>>();
    public IReadOnlyList<(string ProviderId, string DisplayName)> ActiveProviders { get; init; } = [];
}

internal sealed record ExternalProviderDayCache(
    [property: JsonPropertyName("i")] long InputTokens,
    [property: JsonPropertyName("r")] long CachedReadTokens,
    [property: JsonPropertyName("w")] long CacheWriteTokens = 0);

internal sealed record ExternalProviderTokenFileEntry(
    string Provider,
    long Length,
    long LastWriteUtcTicks,
    Dictionary<string, long> ByDay,
    Dictionary<string, ExternalProviderDayCache>? ByDayCache = null);

internal sealed record ExternalProviderTokenState(
    int SchemaVersion,
    DateTimeOffset UpdatedAt,
    Dictionary<string, ExternalProviderTokenFileEntry> Files);

[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase)]
[JsonSerializable(typeof(ExternalProviderTokenState))]
internal partial class ExternalProviderTokenJsonContext : JsonSerializerContext;

/// <summary>
/// Incremental, stat-cached local token ledger for non-Codex tools (AGY, Grok, Claude Code).
/// Stored separately in <c>provider-token-ledger-v1.json</c> so <c>codex-token-usage-index.json</c>
/// and Codex's 1-second live tok/s loop remain completely untouched.
/// </summary>
public sealed class ExternalProviderTokenLedger
{
    public const string FileName = "provider-token-ledger-v1.json";
    public const string CodexProviderId = "codex";
    public const string AntigravityProviderId = "agy";
    public const string GrokProviderId = "grok";
    public const string ClaudeProviderId = "claude";

    private const int CurrentSchemaVersion = 2;
    private const long MaxSingleJsonFileBytes = 16L * 1024 * 1024;
    private const int StreamBufferBytes = 64 * 1024;

    private readonly string _path;
    private readonly UsagePaths _paths;
    private readonly IUsageEnvironment _environment;
    private readonly object _sync = new();
    private ExternalProviderTokenState? _state;
    private volatile ExternalProviderTokenSummary? _cachedSummary;
    private volatile bool _stateLoaded;
    private bool _stateWriteProtected;
    private bool _dirty;

    public ExternalProviderTokenLedger(string dataDirectory)
        : this(dataDirectory, UsagePaths.Current(), ProcessUsageEnvironment.Instance)
    {
    }

    public ExternalProviderTokenLedger(string dataDirectory, UsagePaths paths, IUsageEnvironment environment)
    {
        _path = Path.Combine(dataDirectory, FileName);
        _paths = paths;
        _environment = environment;
    }

    public ExternalProviderTokenSummary? Snapshot()
    {
        if (_stateLoaded) return _cachedSummary;
        lock (_sync)
        {
            var state = EnsureStateLoaded();
            var summary = Summarize(state);
            _cachedSummary = summary;
            _stateLoaded = true;
            return summary;
        }
    }

    public ExternalProviderTokenSummary? Refresh(DateTimeOffset now, CancellationToken cancellationToken = default)
    {
        lock (_sync)
        {
            var state = EnsureStateLoaded();
            var files = new Dictionary<string, ExternalProviderTokenFileEntry>(state.Files, StringComparer.OrdinalIgnoreCase);
            var changed = false;

            var discovered = DiscoverSourceFiles(cancellationToken);
            foreach (var source in discovered.Sources)
            {
                cancellationToken.ThrowIfCancellationRequested();
                FileInfo info;
                try
                {
                    info = new FileInfo(source.Path);
                    if (!info.Exists || info.Length <= 0)
                    {
                        if (source.FallbackSource is { } fallbackEmpty)
                        {
                            changed |= RefreshSingleSource(fallbackEmpty, files, cancellationToken);
                            if (files.ContainsKey(fallbackEmpty.Path) && files.Remove(source.Path))
                                changed = true;
                        }
                        continue;
                    }
                }
                catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
                {
                    continue;
                }

                var length = info.Length;
                var ticks = info.LastWriteTimeUtc.Ticks;
                if (files.TryGetValue(source.Path, out var cached)
                    && string.Equals(cached.Provider, source.Provider, StringComparison.Ordinal)
                    && cached.Length == length
                    && cached.LastWriteUtcTicks == ticks)
                {
                    if (source.SupersedesPath is { } supersededCached && files.Remove(supersededCached))
                        changed = true;
                    continue;
                }

                files.TryGetValue(source.Path, out var previousEntry);
                if (!TryParseSourceFile(source, info, previousEntry, out var byDay, out var byDayCache))
                {
                    if (source.FallbackSource is { } fallbackBroken)
                    {
                        changed |= RefreshSingleSource(fallbackBroken, files, cancellationToken);
                        if (files.ContainsKey(fallbackBroken.Path) && files.Remove(source.Path))
                            changed = true;
                    }
                    continue;
                }

                StoreParsedSource(source, length, ticks, byDay, byDayCache, files);
                if (source.SupersedesPath is { } supersededPath)
                    files.Remove(supersededPath);
                changed = true;
            }

            if (changed)
            {
                var nextState = new ExternalProviderTokenState(CurrentSchemaVersion, now, files);
                _state = nextState;
                _dirty = true;
                state = nextState;
            }

            if (_dirty)
            {
                if (TryPersistState(state))
                    _dirty = false;
            }

            var summary = Summarize(state);
            _cachedSummary = summary;
            _stateLoaded = true;
            return summary;
        }
    }

    private static bool RefreshSingleSource(
        SourceFile source,
        Dictionary<string, ExternalProviderTokenFileEntry> files,
        CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        FileInfo info;
        try
        {
            info = new FileInfo(source.Path);
            if (!info.Exists || info.Length <= 0) return false;
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            return false;
        }

        var length = info.Length;
        var ticks = info.LastWriteTimeUtc.Ticks;
        if (files.TryGetValue(source.Path, out var cached)
            && string.Equals(cached.Provider, source.Provider, StringComparison.Ordinal)
            && cached.Length == length
            && cached.LastWriteUtcTicks == ticks)
        {
            return false;
        }

        files.TryGetValue(source.Path, out var previousEntry);
        if (!TryParseSourceFile(source, info, previousEntry, out var byDay, out var byDayCache))
            return false;

        StoreParsedSource(source, length, ticks, byDay, byDayCache, files);
        return true;
    }

    private static void StoreParsedSource(
        SourceFile source,
        long length,
        long ticks,
        Dictionary<DateOnly, long> byDay,
        Dictionary<DateOnly, TokenCacheCounters> byDayCache,
        Dictionary<string, ExternalProviderTokenFileEntry> files)
    {
        var dayStrings = new Dictionary<string, long>(byDay.Count, StringComparer.Ordinal);
        foreach (var pair in byDay)
        {
            if (pair.Value <= 0) continue;
            dayStrings[pair.Key.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture)] = pair.Value;
        }

        Dictionary<string, ExternalProviderDayCache>? cacheStrings = null;
        if (byDayCache.Count > 0)
        {
            cacheStrings = new Dictionary<string, ExternalProviderDayCache>(byDayCache.Count, StringComparer.Ordinal);
            foreach (var pair in byDayCache)
            {
                if (!pair.Value.HasInput) continue;
                cacheStrings[pair.Key.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture)] =
                    new ExternalProviderDayCache(pair.Value.InputTokens, pair.Value.CachedReadTokens, pair.Value.CacheWriteTokens);
            }
            if (cacheStrings.Count == 0) cacheStrings = null;
        }

        files[source.Path] = new ExternalProviderTokenFileEntry(source.Provider, length, ticks, dayStrings, cacheStrings);
    }

    private ExternalProviderTokenState EnsureStateLoaded()
    {
        if (_state is not null && !_stateWriteProtected) return _state;
        _state = LoadState(_path, out var writeProtected);
        _stateWriteProtected = writeProtected;
        return _state;
    }

    private static ExternalProviderTokenState LoadState(string path, out bool writeProtected)
    {
        writeProtected = false;
        try
        {
            if (!File.Exists(path))
                return EmptyState();
            using var stream = new FileStream(
                path,
                FileMode.Open,
                FileAccess.Read,
                FileShare.ReadWrite | FileShare.Delete,
                StreamBufferBytes,
                FileOptions.SequentialScan);
            var parsed = JsonSerializer.Deserialize(stream, ExternalProviderTokenJsonContext.Default.ExternalProviderTokenState);
            if (parsed is null || parsed.Files is null)
            {
                PreserveCorruptStateFile(path);
                writeProtected = true;
                return EmptyState();
            }
            if (parsed.SchemaVersion != CurrentSchemaVersion)
            {
                if (parsed.SchemaVersion > CurrentSchemaVersion)
                {
                    PreserveCorruptStateFile(path);
                    writeProtected = true;
                }
                return EmptyState();
            }
            var normalized = new Dictionary<string, ExternalProviderTokenFileEntry>(parsed.Files.Count, StringComparer.OrdinalIgnoreCase);
            foreach (var pair in parsed.Files)
            {
                if (string.IsNullOrWhiteSpace(pair.Key) || pair.Value is null || pair.Value.ByDay is null)
                    continue;
                normalized[Path.GetFullPath(pair.Key)] = pair.Value;
            }
            return new ExternalProviderTokenState(CurrentSchemaVersion, parsed.UpdatedAt, normalized);
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            writeProtected = true;
            return EmptyState();
        }
        catch (Exception exception) when (exception is JsonException or NotSupportedException or ArgumentException)
        {
            PreserveCorruptStateFile(path);
            writeProtected = true;
            return EmptyState();
        }
    }

    private static void PreserveCorruptStateFile(string path)
    {
        try
        {
            if (!File.Exists(path)) return;
            var backup = path + ".corrupt.bak";
            if (!File.Exists(backup)) File.Copy(path, backup, false);
        }
        catch
        {
        }
    }

    private bool TryPersistState(ExternalProviderTokenState state)
    {
        if (_stateWriteProtected) return false;
        try
        {
            using var writeLock = CredentialSupport.AcquireWriteLockFor(_path);
            if (writeLock is null) return false;
            CredentialSupport.AtomicWriteLockedStream(_path, stream =>
                JsonSerializer.Serialize(stream, state, ExternalProviderTokenJsonContext.Default.ExternalProviderTokenState));
            return true;
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            // Keep dirty flag set so the next refresh retries persistence even if file stats are unchanged.
            return false;
        }
    }

    private static ExternalProviderTokenState EmptyState() =>
        new(CurrentSchemaVersion, DateTimeOffset.MinValue, new Dictionary<string, ExternalProviderTokenFileEntry>(StringComparer.OrdinalIgnoreCase));

    private static ExternalProviderTokenSummary? Summarize(ExternalProviderTokenState state)
    {
        if (state.Files.Count == 0) return null;

        var byProviderDay = new Dictionary<string, IReadOnlyDictionary<DateOnly, long>>(StringComparer.Ordinal);
        var mutableByProviderDay = new Dictionary<string, Dictionary<DateOnly, long>>(StringComparer.Ordinal);
        var byProviderTotal = new Dictionary<string, long>(StringComparer.Ordinal);
        var mutableByProviderDayCache = new Dictionary<string, Dictionary<DateOnly, TokenCacheCounters>>(StringComparer.Ordinal);
        var byProviderCacheTotal = new Dictionary<string, TokenCacheCounters>(StringComparer.Ordinal);

        foreach (var entry in state.Files.Values)
        {
            if (string.IsNullOrWhiteSpace(entry.Provider) || entry.ByDay.Count == 0) continue;
            if (!mutableByProviderDay.TryGetValue(entry.Provider, out var providerDays))
            {
                providerDays = new Dictionary<DateOnly, long>();
                mutableByProviderDay[entry.Provider] = providerDays;
            }

            long fileTotal = 0;
            foreach (var pair in entry.ByDay)
            {
                if (pair.Value <= 0) continue;
                if (!DateOnly.TryParseExact(pair.Key, "yyyy-MM-dd", CultureInfo.InvariantCulture, DateTimeStyles.None, out var day))
                    continue;
                providerDays[day] = providerDays.TryGetValue(day, out var existing)
                    ? TokenActivityView.SaturatingAdd(existing, pair.Value)
                    : pair.Value;
                fileTotal = TokenActivityView.SaturatingAdd(fileTotal, pair.Value);
            }

            if (fileTotal > 0)
            {
                byProviderTotal[entry.Provider] = byProviderTotal.TryGetValue(entry.Provider, out var prevTotal)
                    ? TokenActivityView.SaturatingAdd(prevTotal, fileTotal)
                    : fileTotal;
            }

            if (entry.ByDayCache is { Count: > 0 } cacheByDay)
            {
                if (!mutableByProviderDayCache.TryGetValue(entry.Provider, out var providerDayCache))
                {
                    providerDayCache = new Dictionary<DateOnly, TokenCacheCounters>();
                    mutableByProviderDayCache[entry.Provider] = providerDayCache;
                }

                TokenCacheCounters fileCacheTotal = default;
                foreach (var pair in cacheByDay)
                {
                    if (pair.Value is null || pair.Value.InputTokens <= 0) continue;
                    if (!DateOnly.TryParseExact(pair.Key, "yyyy-MM-dd", CultureInfo.InvariantCulture, DateTimeStyles.None, out var day))
                        continue;
                    var counters = NormalizeCacheCounters(pair.Value.InputTokens, pair.Value.CachedReadTokens, pair.Value.CacheWriteTokens);
                    if (!counters.HasInput) continue;
                    providerDayCache[day] = providerDayCache.TryGetValue(day, out var existingCache)
                        ? existingCache.Add(counters)
                        : counters;
                    fileCacheTotal = fileCacheTotal.Add(counters);
                }

                if (fileCacheTotal.HasInput)
                {
                    byProviderCacheTotal[entry.Provider] = byProviderCacheTotal.TryGetValue(entry.Provider, out var prevCache)
                        ? prevCache.Add(fileCacheTotal)
                        : fileCacheTotal;
                }
            }
        }

        foreach (var pair in mutableByProviderDay)
            byProviderDay[pair.Key] = pair.Value;

        var byProviderDayCache = new Dictionary<string, IReadOnlyDictionary<DateOnly, TokenCacheCounters>>(mutableByProviderDayCache.Count, StringComparer.Ordinal);
        foreach (var pair in mutableByProviderDayCache)
            byProviderDayCache[pair.Key] = pair.Value;

        if (byProviderTotal.Count == 0) return null;
        return new ExternalProviderTokenSummary(byProviderDay, byProviderTotal, state.UpdatedAt)
        {
            ByProviderDayCache = byProviderDayCache,
            ByProviderCacheTotal = byProviderCacheTotal,
        };
    }

    private sealed record SourceFile(
        string Provider,
        string Path,
        SourceKind Kind,
        string? SupersedesPath = null,
        SourceFile? FallbackSource = null);

    private enum SourceKind
    {
        AgyTranscript,
        GrokUsageJson,
        GrokUpdatesJsonl,
        ClaudeJsonl,
    }

    private sealed record DiscoveryResult(List<SourceFile> Sources);

    private DiscoveryResult DiscoverSourceFiles(CancellationToken cancellationToken)
    {
        var sources = new List<SourceFile>();

        // 1. Antigravity: <agyRoot>/brain/<conv>/.system_generated/logs/transcript.jsonl (never transcript_full.jsonl).
        var agyRoot = NonEmpty(_environment.Get("ANTIGRAVITY_DATA_DIR"))
            ?? (string.IsNullOrWhiteSpace(_paths.Home) ? null : Path.Combine(_paths.Home, ".gemini", "antigravity"));
        if (!string.IsNullOrWhiteSpace(agyRoot))
        {
            var brainDir = Path.Combine(agyRoot, "brain");
            if (Directory.Exists(brainDir))
            {
                try
                {
                    foreach (var convDir in Directory.EnumerateDirectories(brainDir))
                    {
                        cancellationToken.ThrowIfCancellationRequested();
                        var transcriptPath = Path.Combine(convDir, ".system_generated", "logs", "transcript.jsonl");
                        if (File.Exists(transcriptPath))
                            sources.Add(new SourceFile(AntigravityProviderId, Path.GetFullPath(transcriptPath), SourceKind.AgyTranscript));
                    }
                }
                catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
                {
                }
            }
        }

        // 2. Grok CLI: <grokRoot>/sessions/**/usage.json (preferred) else updates.jsonl (never both in one session dir).
        // Eviction happens atomically only after the active sibling parses cleanly, symmetrically in both directions.
        var grokRoot = NonEmpty(_environment.Get("GROK_HOME"))
            ?? (string.IsNullOrWhiteSpace(_paths.Home) ? null : Path.Combine(_paths.Home, ".grok"));
        if (!string.IsNullOrWhiteSpace(grokRoot))
        {
            var sessionsDir = Path.Combine(grokRoot, "sessions");
            foreach (var dir in EnumerateDirectoriesSafe(sessionsDir, cancellationToken))
            {
                var usagePath = Path.Combine(dir, "usage.json");
                var updatesPath = Path.Combine(dir, "updates.jsonl");
                var hasUsage = SafeFileExists(usagePath);
                var hasUpdates = SafeFileExists(updatesPath);
                if (hasUsage)
                {
                    var fullUsage = Path.GetFullPath(usagePath);
                    var fullUpdates = Path.GetFullPath(updatesPath);
                    var fallback = hasUpdates
                        ? new SourceFile(GrokProviderId, fullUpdates, SourceKind.GrokUpdatesJsonl)
                        : null;
                    sources.Add(new SourceFile(GrokProviderId, fullUsage, SourceKind.GrokUsageJson, fullUpdates, fallback));
                }
                else if (hasUpdates)
                {
                    sources.Add(new SourceFile(
                        GrokProviderId,
                        Path.GetFullPath(updatesPath),
                        SourceKind.GrokUpdatesJsonl,
                        Path.GetFullPath(usagePath)));
                }
            }
        }

        // 3. Claude Code: <claudeRoot>/projects/**/*.jsonl
        var claudeRoot = NonEmpty(_environment.Get("CLAUDE_CONFIG_DIR"))
            ?? (string.IsNullOrWhiteSpace(_paths.Home) ? null : Path.Combine(_paths.Home, ".claude"));
        if (!string.IsNullOrWhiteSpace(claudeRoot))
        {
            var projectsDir = Path.Combine(claudeRoot, "projects");
            foreach (var dir in EnumerateDirectoriesSafe(projectsDir, cancellationToken))
            {
                try
                {
                    foreach (var file in Directory.EnumerateFiles(dir, "*.jsonl"))
                    {
                        cancellationToken.ThrowIfCancellationRequested();
                        sources.Add(new SourceFile(ClaudeProviderId, Path.GetFullPath(file), SourceKind.ClaudeJsonl));
                    }
                }
                catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
                {
                }
            }
        }

        return new DiscoveryResult(sources);
    }

    private static IEnumerable<string> EnumerateDirectoriesSafe(string root, CancellationToken cancellationToken)
    {
        if (!Directory.Exists(root)) yield break;
        var visited = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var stack = new Stack<string>();
        stack.Push(Path.GetFullPath(root));
        while (stack.Count > 0)
        {
            cancellationToken.ThrowIfCancellationRequested();
            var current = stack.Pop();
            if (!visited.Add(current)) continue;
            yield return current;

            IEnumerable<string> children;
            try
            {
                children = Directory.EnumerateDirectories(current);
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
            {
                continue;
            }

            foreach (var child in children)
            {
                try
                {
                    var attrs = File.GetAttributes(child);
                    if ((attrs & FileAttributes.ReparsePoint) != 0) continue;
                    stack.Push(Path.GetFullPath(child));
                }
                catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
                {
                }
            }
        }
    }

    private static bool TryParseSourceFile(
        SourceFile source,
        FileInfo info,
        ExternalProviderTokenFileEntry? previousEntry,
        out Dictionary<DateOnly, long> byDay,
        out Dictionary<DateOnly, TokenCacheCounters> byDayCache)
    {
        byDay = new Dictionary<DateOnly, long>();
        byDayCache = new Dictionary<DateOnly, TokenCacheCounters>();
        try
        {
            var fallbackDay = DateOnly.FromDateTime(info.LastWriteTime);
            return source.Kind switch
            {
                SourceKind.AgyTranscript => ParseAgyTranscript(source.Path, fallbackDay, byDay, byDayCache),
                SourceKind.GrokUsageJson => ParseGrokUsageJson(source.Path, info.Length, fallbackDay, previousEntry, byDay, byDayCache),
                SourceKind.GrokUpdatesJsonl => ParseGrokUpdatesJsonl(source.Path, fallbackDay, byDay, byDayCache),
                SourceKind.ClaudeJsonl => ParseClaudeJsonl(source.Path, fallbackDay, byDay, byDayCache),
                _ => false,
            };
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException or JsonException)
        {
            byDay.Clear();
            byDayCache.Clear();
            return false;
        }
    }

    private static bool ParseAgyTranscript(
        string path,
        DateOnly fallbackDay,
        Dictionary<DateOnly, long> byDay,
        Dictionary<DateOnly, TokenCacheCounters> byDayCache)
    {
        using var stream = OpenReadShared(path);
        using var reader = new StreamReader(stream, Encoding.UTF8, detectEncodingFromByteOrderMarks: true, StreamBufferBytes);
        while (reader.ReadLine() is { } line)
        {
            if (line.Length == 0 || !line.Contains("\"output_tokens\"", StringComparison.Ordinal))
                continue;
            try
            {
                using var doc = JsonDocument.Parse(line);
                var root = doc.RootElement;
                if (root.ValueKind != JsonValueKind.Object) continue;
                if (!TryReadNonNegativeInt64(root, "output_tokens", out var output))
                    continue;
                TryReadNonNegativeInt64(root, "input_tokens", out var input);
                TryReadNonNegativeInt64(root, "cache_read_tokens", out var cacheRead);
                TryReadNonNegativeInt64(root, "cache_creation_tokens", out var cacheCreate);
                var totalInput = SaturatingSum(input, cacheRead, cacheCreate, 0);
                var total = TokenActivityView.SaturatingAdd(totalInput, output);
                if (total <= 0) continue;

                var day = ParseLocalDate(root, "created_at", fallbackDay);
                AddDay(byDay, day, total);
                if (totalInput > 0)
                    AddDayCache(byDayCache, day, NormalizeCacheCounters(totalInput, cacheRead, cacheCreate));
            }
            catch (JsonException)
            {
                // Ignore truncated line currently being written.
            }
        }
        return true;
    }

    private static bool ParseGrokUsageJson(
        string path,
        long length,
        DateOnly fallbackDay,
        ExternalProviderTokenFileEntry? previousEntry,
        Dictionary<DateOnly, long> byDay,
        Dictionary<DateOnly, TokenCacheCounters> byDayCache)
    {
        if (length > MaxSingleJsonFileBytes) return false;
        using var stream = OpenReadShared(path);
        using var doc = JsonDocument.Parse(stream);
        var root = doc.RootElement;
        if (root.ValueKind != JsonValueKind.Object) return false;

        var updatedDay = ParseLocalDate(root, "updatedAt", fallbackDay);
        long turnsSum = 0;
        TokenCacheCounters turnsCache = default;
        var hasDatedTurns = false;

        if (root.TryGetProperty("turns", out var turns) && turns.ValueKind == JsonValueKind.Array)
        {
            foreach (var turn in turns.EnumerateArray())
            {
                if (turn.ValueKind != JsonValueKind.Object) continue;
                ReadGrokUsageObject(turn, out var turnTokens, out var turnCache);
                if (turnTokens <= 0) continue;
                hasDatedTurns = true;
                var day = ParseLocalDate(turn, "endedAt", ParseLocalDate(turn, "startedAt", updatedDay));
                AddDay(byDay, day, turnTokens);
                turnsSum = TokenActivityView.SaturatingAdd(turnsSum, turnTokens);
                if (turnCache.HasInput)
                {
                    AddDayCache(byDayCache, day, turnCache);
                    turnsCache = turnsCache.Add(turnCache);
                }
            }
        }

        if (root.TryGetProperty("session", out var session) && session.ValueKind == JsonValueKind.Object)
        {
            ReadGrokUsageObject(session, out var sessionTotal, out var sessionCache);
            if (sessionTotal > turnsSum)
            {
                var residual = sessionTotal - turnsSum;
                long preservedEarlier = 0;
                if (!hasDatedTurns && previousEntry?.ByDay is { Count: > 0 } prevDays)
                {
                    var earlierBuckets = new List<(DateOnly Day, long Tokens)>();
                    foreach (var pair in prevDays)
                    {
                        if (pair.Value <= 0) continue;
                        if (!DateOnly.TryParseExact(pair.Key, "yyyy-MM-dd", CultureInfo.InvariantCulture, DateTimeStyles.None, out var prevDay))
                            continue;
                        if (prevDay < updatedDay)
                        {
                            earlierBuckets.Add((prevDay, pair.Value));
                            preservedEarlier = TokenActivityView.SaturatingAdd(preservedEarlier, pair.Value);
                        }
                    }
                    if (preservedEarlier > 0 && preservedEarlier <= residual)
                    {
                        foreach (var (prevDay, prevTokens) in earlierBuckets)
                            AddDay(byDay, prevDay, prevTokens);
                        residual -= preservedEarlier;
                    }
                }
                if (residual > 0)
                    AddDay(byDay, updatedDay, residual);
            }

            if (sessionCache.HasInput)
            {
                if (sessionCache.InputTokens > turnsCache.InputTokens)
                {
                    var deltaIn = sessionCache.InputTokens - turnsCache.InputTokens;
                    var deltaRead = Math.Min(deltaIn, Math.Max(0, sessionCache.CachedReadTokens - turnsCache.CachedReadTokens));
                    var deltaWrite = Math.Min(deltaIn, Math.Max(0, sessionCache.CacheWriteTokens - turnsCache.CacheWriteTokens));
                    if (!hasDatedTurns && previousEntry?.ByDayCache is { Count: > 0 } prevCacheDays)
                    {
                        TokenCacheCounters earlierCacheSum = default;
                        var earlierCacheBuckets = new List<(DateOnly Day, TokenCacheCounters Cache)>();
                        foreach (var pair in prevCacheDays)
                        {
                            if (pair.Value is null || pair.Value.InputTokens <= 0) continue;
                            if (!DateOnly.TryParseExact(pair.Key, "yyyy-MM-dd", CultureInfo.InvariantCulture, DateTimeStyles.None, out var prevDay))
                                continue;
                            if (prevDay < updatedDay)
                            {
                                var norm = NormalizeCacheCounters(pair.Value.InputTokens, pair.Value.CachedReadTokens, pair.Value.CacheWriteTokens);
                                if (!norm.HasInput) continue;
                                earlierCacheBuckets.Add((prevDay, norm));
                                earlierCacheSum = earlierCacheSum.Add(norm);
                            }
                        }
                        if (earlierCacheSum.HasInput && earlierCacheSum.InputTokens <= deltaIn)
                        {
                            foreach (var (prevDay, prevCache) in earlierCacheBuckets)
                                AddDayCache(byDayCache, prevDay, prevCache);
                            deltaIn -= earlierCacheSum.InputTokens;
                            deltaRead = Math.Min(deltaIn, Math.Max(0, deltaRead - earlierCacheSum.CachedReadTokens));
                            deltaWrite = Math.Min(deltaIn, Math.Max(0, deltaWrite - earlierCacheSum.CacheWriteTokens));
                        }
                    }
                    if (deltaIn > 0)
                        AddDayCache(byDayCache, updatedDay, NormalizeCacheCounters(deltaIn, deltaRead, deltaWrite));
                }
                else if (sessionCache.InputTokens == turnsCache.InputTokens
                    && (sessionCache.CachedReadTokens > turnsCache.CachedReadTokens
                        || sessionCache.CacheWriteTokens > turnsCache.CacheWriteTokens)
                    && byDayCache.Count > 0)
                {
                    // Session summary carries fuller cache read/write counts than per-turn entries;
                    // distribute the missing cache delta onto recorded day buckets without exceeding each day's input.
                    var extraRead = Math.Max(0L, sessionCache.CachedReadTokens - turnsCache.CachedReadTokens);
                    var extraWrite = Math.Max(0L, sessionCache.CacheWriteTokens - turnsCache.CacheWriteTokens);
                    foreach (var day in byDayCache.Keys.OrderByDescending(d => d).ToArray())
                    {
                        if (extraRead == 0 && extraWrite == 0) break;
                        var current = byDayCache[day];
                        var addRead = Math.Min(extraRead, Math.Max(0L, current.InputTokens - current.CachedReadTokens));
                        var addWrite = Math.Min(extraWrite, Math.Max(0L, current.InputTokens - current.CacheWriteTokens));
                        if (addRead > 0 || addWrite > 0)
                        {
                            byDayCache[day] = NormalizeCacheCounters(
                                current.InputTokens,
                                TokenActivityView.SaturatingAdd(current.CachedReadTokens, addRead),
                                TokenActivityView.SaturatingAdd(current.CacheWriteTokens, addWrite));
                            extraRead -= addRead;
                            extraWrite -= addWrite;
                        }
                    }
                }
            }
        }

        return true;
    }

    private static bool ParseGrokUpdatesJsonl(
        string path,
        DateOnly fallbackDay,
        Dictionary<DateOnly, long> byDay,
        Dictionary<DateOnly, TokenCacheCounters> byDayCache)
    {
        using var stream = OpenReadShared(path);
        using var reader = new StreamReader(stream, Encoding.UTF8, detectEncodingFromByteOrderMarks: true, StreamBufferBytes);
        while (reader.ReadLine() is { } line)
        {
            if (line.Length == 0 || !line.Contains("\"turn_completed\"", StringComparison.Ordinal))
                continue;
            try
            {
                using var doc = JsonDocument.Parse(line);
                var root = doc.RootElement;
                if (root.ValueKind != JsonValueKind.Object) continue;
                if (!root.TryGetProperty("params", out var @params) || @params.ValueKind != JsonValueKind.Object) continue;
                if (!@params.TryGetProperty("update", out var update) || update.ValueKind != JsonValueKind.Object) continue;
                if (!update.TryGetProperty("sessionUpdate", out var sessionUpdate)
                    || sessionUpdate.ValueKind != JsonValueKind.String
                    || !string.Equals(sessionUpdate.GetString(), "turn_completed", StringComparison.Ordinal))
                    continue;
                if (!update.TryGetProperty("usage", out var usage) || usage.ValueKind != JsonValueKind.Object) continue;

                ReadGrokUsageObject(usage, out var tokens, out var cache);
                if (tokens <= 0) continue;

                var day = ParseUnixLocalDate(root, "timestamp", fallbackDay);
                if (day == fallbackDay
                    && root.TryGetProperty("_meta", out var meta)
                    && meta.ValueKind == JsonValueKind.Object)
                {
                    day = ParseUnixLocalDate(meta, "agentTimestampMs", fallbackDay);
                }
                AddDay(byDay, day, tokens);
                if (cache.HasInput)
                    AddDayCache(byDayCache, day, cache);
            }
            catch (JsonException)
            {
            }
        }
        return true;
    }

    private static bool ParseClaudeJsonl(
        string path,
        DateOnly fallbackDay,
        Dictionary<DateOnly, long> byDay,
        Dictionary<DateOnly, TokenCacheCounters> byDayCache)
    {
        // Claude streaming logs emit multiple lines sharing the same message.id; keep the max total per key.
        var keyed = new Dictionary<string, (DateOnly Day, long Tokens, TokenCacheCounters Cache)>(StringComparer.Ordinal);
        using var stream = OpenReadShared(path);
        using var reader = new StreamReader(stream, Encoding.UTF8, detectEncodingFromByteOrderMarks: true, StreamBufferBytes);
        while (reader.ReadLine() is { } line)
        {
            if (line.Length == 0 || !line.Contains("\"output_tokens\"", StringComparison.Ordinal))
                continue;
            try
            {
                using var doc = JsonDocument.Parse(line);
                var root = doc.RootElement;
                if (root.ValueKind != JsonValueKind.Object) continue;
                if (!root.TryGetProperty("message", out var message) || message.ValueKind != JsonValueKind.Object) continue;
                if (!message.TryGetProperty("usage", out var usage) || usage.ValueKind != JsonValueKind.Object) continue;

                TryReadNonNegativeInt64(usage, "input_tokens", out var input);
                TryReadNonNegativeInt64(usage, "cache_creation_input_tokens", out var cacheCreate);
                TryReadNonNegativeInt64(usage, "cache_read_input_tokens", out var cacheRead);
                TryReadNonNegativeInt64(usage, "output_tokens", out var output);
                var totalInput = SaturatingSum(input, cacheCreate, cacheRead, 0);
                var total = TokenActivityView.SaturatingAdd(totalInput, output);
                if (total <= 0) continue;

                var cache = totalInput > 0 ? NormalizeCacheCounters(totalInput, cacheRead, cacheCreate) : default;
                var day = ParseLocalDate(root, "timestamp", fallbackDay);
                var key = NonEmpty(ReadString(message, "id")) ?? NonEmpty(ReadString(root, "requestId"));
                if (key is null)
                {
                    AddDay(byDay, day, total);
                    if (cache.HasInput) AddDayCache(byDayCache, day, cache);
                }
                else if (!keyed.TryGetValue(key, out var existing) || total >= existing.Tokens)
                {
                    keyed[key] = (day, total, cache);
                }
            }
            catch (JsonException)
            {
            }
        }

        foreach (var entry in keyed.Values)
        {
            AddDay(byDay, entry.Day, entry.Tokens);
            if (entry.Cache.HasInput) AddDayCache(byDayCache, entry.Day, entry.Cache);
        }
        return true;
    }

    private static void ReadGrokUsageObject(JsonElement obj, out long total, out TokenCacheCounters cache)
    {
        var hasInput = TryReadNonNegativeInt64(obj, "inputTokens", out var input);
        TryReadNonNegativeInt64(obj, "outputTokens", out var output);
        TryReadNonNegativeInt64(obj, "cachedReadTokens", out var cacheRead);
        TryReadNonNegativeInt64(obj, "cacheCreationTokens", out var cacheWrite);
        if (!TryReadNonNegativeInt64(obj, "totalTokens", out total))
            total = TokenActivityView.SaturatingAdd(input, output);
        // Only record cache counters when inputTokens was actually reported; a totalTokens-only
        // record lacks input/cache fields and must not fabricate a measured 0% cache hit rate.
        cache = hasInput && input > 0 && cacheRead <= input
            ? NormalizeCacheCounters(input, cacheRead, cacheWrite <= input ? cacheWrite : 0)
            : default;
    }

    private static TokenCacheCounters NormalizeCacheCounters(long input, long cacheRead, long cacheWrite)
    {
        if (input <= 0) return default;
        var safeRead = Math.Clamp(cacheRead, 0, input);
        var safeWrite = Math.Clamp(cacheWrite, 0, input);
        return new TokenCacheCounters(input, safeRead, safeWrite);
    }

    private static void AddDayCache(Dictionary<DateOnly, TokenCacheCounters> byDayCache, DateOnly day, TokenCacheCounters counters)
    {
        if (!counters.HasInput) return;
        byDayCache[day] = byDayCache.TryGetValue(day, out var existing)
            ? existing.Add(counters)
            : counters;
    }

    private static FileStream OpenReadShared(string path) =>
        new(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, StreamBufferBytes, FileOptions.SequentialScan);

    private static bool SafeFileExists(string path)
    {
        try { return File.Exists(path); }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException) { return false; }
    }

    private static string? NonEmpty(string? value) =>
        string.IsNullOrWhiteSpace(value) ? null : value.Trim();

    private static string? ReadString(JsonElement obj, string property) =>
        obj.TryGetProperty(property, out var value) && value.ValueKind == JsonValueKind.String
            ? value.GetString()
            : null;

    private static bool TryReadNonNegativeInt64(JsonElement obj, string property, out long value)
    {
        value = 0;
        if (!obj.TryGetProperty(property, out var element) || element.ValueKind != JsonValueKind.Number)
            return false;
        if (element.TryGetInt64(out var parsed))
        {
            value = Math.Max(0, parsed);
            return true;
        }
        if (element.TryGetDouble(out var dbl) && double.IsFinite(dbl) && dbl >= 0 && dbl <= long.MaxValue)
        {
            value = (long)Math.Round(dbl);
            return true;
        }
        return false;
    }

    private static DateOnly ParseLocalDate(JsonElement obj, string property, DateOnly fallback)
    {
        if (!obj.TryGetProperty(property, out var element)) return fallback;
        if (element.ValueKind == JsonValueKind.String)
        {
            var raw = element.GetString();
            if (!string.IsNullOrWhiteSpace(raw)
                && DateTimeOffset.TryParse(raw, CultureInfo.InvariantCulture, DateTimeStyles.RoundtripKind, out var dto))
            {
                return DateOnly.FromDateTime(dto.ToLocalTime().Date);
            }
        }
        else if (element.ValueKind == JsonValueKind.Number)
        {
            return ParseUnixLocalDate(obj, property, fallback);
        }
        return fallback;
    }

    private static DateOnly ParseUnixLocalDate(JsonElement obj, string property, DateOnly fallback)
    {
        if (!obj.TryGetProperty(property, out var element) || element.ValueKind != JsonValueKind.Number)
            return fallback;
        if (!element.TryGetDouble(out var raw) || !double.IsFinite(raw) || raw <= 0)
            return fallback;
        try
        {
            var dto = raw < 1_000_000_000_000d
                ? DateTimeOffset.FromUnixTimeSeconds((long)raw)
                : DateTimeOffset.FromUnixTimeMilliseconds((long)raw);
            return DateOnly.FromDateTime(dto.ToLocalTime().Date);
        }
        catch (ArgumentOutOfRangeException)
        {
            return fallback;
        }
    }

    private static void AddDay(Dictionary<DateOnly, long> byDay, DateOnly day, long tokens)
    {
        if (tokens <= 0) return;
        byDay[day] = byDay.TryGetValue(day, out var existing)
            ? TokenActivityView.SaturatingAdd(existing, tokens)
            : tokens;
    }

    private static long SaturatingSum(long a, long b, long c, long d) =>
        TokenActivityView.SaturatingAdd(
            TokenActivityView.SaturatingAdd(a, b),
            TokenActivityView.SaturatingAdd(c, d));
}

public static class MultiProviderTokenAggregator
{
    private static readonly (string Id, string DisplayName)[] CanonicalProviders =
    [
        (ExternalProviderTokenLedger.CodexProviderId, "Codex"),
        (ExternalProviderTokenLedger.AntigravityProviderId, "AGY"),
        (ExternalProviderTokenLedger.GrokProviderId, "Grok"),
        (ExternalProviderTokenLedger.ClaudeProviderId, "Claude"),
    ];

    public static long? CombinedTotal(CodexTokenUsageSummary? codex, ExternalProviderTokenSummary? external)
    {
        var codexTokens = codex?.LocalTokens;
        var externalTokens = external?.TotalTokens;
        if (codexTokens is null && externalTokens is not > 0) return null;
        return TokenActivityView.SaturatingAdd(Math.Max(0, codexTokens ?? 0), Math.Max(0, externalTokens ?? 0));
    }

    public static AggregatedTokenUsage? Build(
        CodexTokenUsageSummary? codex,
        ExternalProviderTokenSummary? external,
        DateOnly today,
        int weekCount = TokenActivityView.DefaultWeekCount,
        TokenActivityGrain grain = TokenActivityGrain.Daily)
    {
        var externalTotal = external?.TotalTokens ?? 0;
        if (codex is null && externalTotal <= 0) return null;

        var codexByDay = new Dictionary<DateOnly, long>();
        var codexCacheByDay = new Dictionary<DateOnly, TokenCacheCounters>();
        if (codex is not null)
        {
            foreach (var day in codex.ActivityDays)
            {
                if (!DateOnly.TryParse(day.LocalDate, CultureInfo.InvariantCulture, DateTimeStyles.None, out var date))
                    continue;
                var total = Math.Max(0, day.Spend.TotalTokens);
                if (total > 0)
                {
                    codexByDay[date] = codexByDay.TryGetValue(date, out var existing)
                        ? TokenActivityView.SaturatingAdd(existing, total)
                        : total;
                }
                if (day.Spend.InputTokens > 0 && day.Spend.CachedInputTokens >= 0 && day.Spend.CachedInputTokens <= day.Spend.InputTokens)
                {
                    var counters = new TokenCacheCounters(
                        day.Spend.InputTokens,
                        day.Spend.CachedInputTokens,
                        Math.Max(0, day.Spend.CacheWriteInputTokens));
                    codexCacheByDay[date] = codexCacheByDay.TryGetValue(date, out var existingCache)
                        ? existingCache.Add(counters)
                        : counters;
                }
            }

            var codexTodayFresh = codex.CapturedAt == DateTimeOffset.MinValue
                || DateOnly.FromDateTime(codex.CapturedAt.ToLocalTime().Date) >= today;
            var codexToday = codexTodayFresh ? Math.Max(0, codex.TodayTokens) : 0;
            if (codexToday > codexByDay.GetValueOrDefault(today))
                codexByDay[today] = codexToday;
        }

        var mergedByDay = new Dictionary<DateOnly, long>(codexByDay);
        if (external is not null)
        {
            foreach (var providerDays in external.ByProviderDay.Values)
            {
                foreach (var pair in providerDays)
                {
                    if (pair.Value <= 0) continue;
                    mergedByDay[pair.Key] = mergedByDay.TryGetValue(pair.Key, out var existing)
                        ? TokenActivityView.SaturatingAdd(existing, pair.Value)
                        : pair.Value;
                }
            }
        }

        var codexAllTime = Math.Max(0, codex?.LocalTokens ?? 0);
        var allTimeTotal = TokenActivityView.SaturatingAdd(codexAllTime, externalTotal);
        var activity = TokenActivityCalendar.FromDailyTotals(mergedByDay, today, allTimeTotal, weekCount, grain);

        var weekStart = TokenActivityCalendar.StartMonday(today, 1);
        var thirtyDaysStart = today.AddDays(-29);
        var codexCapturedTodayOrLater = codex is not null
            && (codex.CapturedAt == DateTimeOffset.MinValue
                || DateOnly.FromDateTime(codex.CapturedAt.ToLocalTime().Date) >= today);

        TokenCacheCounters CodexTodayCache()
        {
            var activityToday = codexCacheByDay.GetValueOrDefault(today);
            if (codexCapturedTodayOrLater
                && codex?.TodayInputTokens is > 0
                && codex.TodayCachedInputTokens is >= 0
                && codex.TodayCachedInputTokens <= codex.TodayInputTokens)
            {
                return new TokenCacheCounters(
                    codex.TodayInputTokens.Value,
                    codex.TodayCachedInputTokens.Value,
                    activityToday.CacheWriteTokens);
            }
            return activityToday;
        }

        TokenCacheCounters CodexAllTimeCache()
        {
            if (codex?.InputTokens is > 0
                && codex.CachedInputTokens is >= 0
                && codex.CachedInputTokens <= codex.InputTokens)
            {
                long writes = 0;
                foreach (var item in codexCacheByDay.Values)
                    writes = TokenActivityView.SaturatingAdd(writes, item.CacheWriteTokens);
                return new TokenCacheCounters(codex.InputTokens.Value, codex.CachedInputTokens.Value, writes);
            }
            return SumCacheRange(codexCacheByDay, DateOnly.MinValue, DateOnly.MaxValue);
        }

        var codexThirtyDayFresh = codex is not null
            && (codex.CapturedAt == DateTimeOffset.MinValue
                || DateOnly.FromDateTime(codex.CapturedAt.ToLocalTime().Date) >= thirtyDaysStart);

        long ProviderWindowTokens(string providerId, DateOnly start, DateOnly end)
        {
            if (string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal))
            {
                var windowSum = SumRange(codexByDay, start, end);
                if (start == thirtyDaysStart && end == today && codexThirtyDayFresh)
                    windowSum = Math.Max(windowSum, Math.Max(0, codex?.Last30DaysSpend?.TotalTokens ?? 0));
                return windowSum;
            }

            if (external is not null && external.ByProviderDay.TryGetValue(providerId, out var days))
                return SumRange(days, start, end);
            return 0;
        }

        TokenCacheCounters ProviderWindowCache(string providerId, DateOnly start, DateOnly end)
        {
            if (string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal))
            {
                if (start == today && end == today) return CodexTodayCache();
                var summed = SumCacheRange(codexCacheByDay, start, end);
                if (start == thirtyDaysStart && end == today
                    && codexThirtyDayFresh
                    && codex?.Last30DaysSpend is { InputTokens: > 0 } spend
                    && spend.CachedInputTokens >= 0
                    && spend.CachedInputTokens <= spend.InputTokens
                    && spend.InputTokens > summed.InputTokens)
                {
                    return new TokenCacheCounters(spend.InputTokens, spend.CachedInputTokens, Math.Max(0, spend.CacheWriteInputTokens));
                }
                return summed;
            }

            if (external is not null && external.ByProviderDayCache.TryGetValue(providerId, out var dayCaches))
                return SumCacheRange(dayCaches, start, end);
            return default;
        }

        long ProviderSingleDayTokens(string providerId, DateOnly date)
        {
            if (string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal))
                return codexByDay.GetValueOrDefault(date);
            return external is not null && external.ByProviderDay.TryGetValue(providerId, out var days)
                ? days.GetValueOrDefault(date)
                : 0;
        }

        TokenCacheCounters ProviderSingleDayCache(string providerId, DateOnly date)
        {
            if (string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal))
                return date == today ? CodexTodayCache() : codexCacheByDay.GetValueOrDefault(date);
            return external is not null && external.ByProviderDayCache.TryGetValue(providerId, out var dayCaches)
                ? dayCaches.GetValueOrDefault(date)
                : default;
        }

        long ProviderAllTimeTokens(string providerId)
        {
            if (string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal))
                return codexAllTime;
            return external is not null && external.ByProviderTotal.TryGetValue(providerId, out var total)
                ? Math.Max(0, total)
                : 0;
        }

        TokenCacheCounters ProviderAllTimeCache(string providerId)
        {
            if (string.Equals(providerId, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal))
                return CodexAllTimeCache();
            return external is not null && external.ByProviderCacheTotal.TryGetValue(providerId, out var total)
                ? total
                : default;
        }

        IReadOnlyList<ProviderTokenShare> BuildShares(
            Func<string, long> readTokens,
            Func<string, TokenCacheCounters> readCache)
        {
            var raw = new List<(int Order, string Id, string Name, long Tokens, TokenCacheCounters Cache)>(CanonicalProviders.Length);
            long periodTotal = 0;
            for (var i = 0; i < CanonicalProviders.Length; i++)
            {
                var (id, name) = CanonicalProviders[i];
                var tokens = readTokens(id);
                if (tokens <= 0) continue;
                raw.Add((i, id, name, tokens, readCache(id)));
                periodTotal = TokenActivityView.SaturatingAdd(periodTotal, tokens);
            }
            if (raw.Count == 0 || periodTotal <= 0) return [];

            raw.Sort((a, b) =>
            {
                var cmp = b.Tokens.CompareTo(a.Tokens);
                return cmp != 0 ? cmp : a.Order.CompareTo(b.Order);
            });

            var result = new ProviderTokenShare[raw.Count];
            for (var i = 0; i < raw.Count; i++)
            {
                var item = raw[i];
                var sharePercent = item.Tokens * 100.0 / periodTotal;
                result[i] = new ProviderTokenShare(item.Id, item.Name, item.Tokens, sharePercent)
                {
                    CacheHitPercent = item.Cache.CacheHitPercent,
                    InputTokens = item.Cache.HasInput ? item.Cache.InputTokens : null,
                    CacheReadTokens = item.Cache.HasInput ? item.Cache.CachedReadTokens : null,
                    CacheWriteTokens = item.Cache.HasInput && item.Cache.CacheWriteTokens > 0 ? item.Cache.CacheWriteTokens : null,
                };
            }
            return result;
        }

        var periods = new Dictionary<TokenBreakdownPeriod, IReadOnlyList<ProviderTokenShare>>
        {
            [TokenBreakdownPeriod.Today] = BuildShares(id => ProviderWindowTokens(id, today, today), id => ProviderWindowCache(id, today, today)),
            [TokenBreakdownPeriod.Week] = BuildShares(id => ProviderWindowTokens(id, weekStart, today), id => ProviderWindowCache(id, weekStart, today)),
            [TokenBreakdownPeriod.ThirtyDays] = BuildShares(id => ProviderWindowTokens(id, thirtyDaysStart, today), id => ProviderWindowCache(id, thirtyDaysStart, today)),
            [TokenBreakdownPeriod.AllTime] = BuildShares(ProviderAllTimeTokens, ProviderAllTimeCache),
        };

        var byProvider = new Dictionary<string, ProviderTokenActivitySnapshot>(StringComparer.Ordinal);
        var activeProviders = new List<(string ProviderId, string DisplayName)>(CanonicalProviders.Length);
        TokenCacheCounters allTodayCache = default;
        TokenCacheCounters allTotalCache = default;
        foreach (var (id, name) in CanonicalProviders)
        {
            var providerDays = string.Equals(id, ExternalProviderTokenLedger.CodexProviderId, StringComparison.Ordinal)
                ? (IReadOnlyDictionary<DateOnly, long>)codexByDay
                : (external is not null && external.ByProviderDay.TryGetValue(id, out var extDays)
                    ? extDays
                    : new Dictionary<DateOnly, long>());
            var providerAllTime = ProviderAllTimeTokens(id);
            var hasAny = providerAllTime > 0 || providerDays.Values.Any(v => v > 0);
            var todayCache = ProviderWindowCache(id, today, today);
            var totalCache = ProviderAllTimeCache(id);
            if (todayCache.HasInput) allTodayCache = allTodayCache.Add(todayCache);
            if (totalCache.HasInput) allTotalCache = allTotalCache.Add(totalCache);
            if (!hasAny) continue;

            var providerActivity = TokenActivityCalendar.FromDailyTotals(providerDays, today, providerAllTime, weekCount, grain);
            var providerCacheSummary = TokenCacheSummary.FromCounters(todayCache, totalCache);
            byProvider[id] = new ProviderTokenActivitySnapshot(id, name, providerActivity, providerCacheSummary);
            activeProviders.Add((id, name));
        }

        // Order active providers by all-time descending (tie-breaking by canonical order) for stable UI pill ordering.
        var canonicalOrder = new Dictionary<string, int>(StringComparer.Ordinal);
        for (var i = 0; i < CanonicalProviders.Length; i++) canonicalOrder[CanonicalProviders[i].Id] = i;
        activeProviders.Sort((a, b) =>
        {
            var cmp = ProviderAllTimeTokens(b.ProviderId).CompareTo(ProviderAllTimeTokens(a.ProviderId));
            return cmp != 0 ? cmp : canonicalOrder[a.ProviderId].CompareTo(canonicalOrder[b.ProviderId]);
        });

        var dailyProviderShares = new Dictionary<DateOnly, IReadOnlyList<ProviderTokenShare>>();
        for (var date = activity.StartMonday; date <= today; date = date.AddDays(1))
        {
            var shares = BuildShares(id => ProviderSingleDayTokens(id, date), id => ProviderSingleDayCache(id, date));
            if (shares.Count > 0) dailyProviderShares[date] = shares;
        }

        return new AggregatedTokenUsage(activity, activity.TodayTokens, allTimeTotal, new ProviderTokenBreakdown(periods))
        {
            AllCache = TokenCacheSummary.FromCounters(allTodayCache, allTotalCache),
            ByProvider = byProvider,
            DailyProviderShares = dailyProviderShares,
            ActiveProviders = activeProviders,
        };
    }

    private static long SumRange(IReadOnlyDictionary<DateOnly, long> byDay, DateOnly start, DateOnly end)
    {
        long sum = 0;
        foreach (var pair in byDay)
        {
            if (pair.Value <= 0 || pair.Key < start || pair.Key > end) continue;
            sum = TokenActivityView.SaturatingAdd(sum, pair.Value);
        }
        return sum;
    }

    private static TokenCacheCounters SumCacheRange(IReadOnlyDictionary<DateOnly, TokenCacheCounters> byDay, DateOnly start, DateOnly end)
    {
        TokenCacheCounters sum = default;
        foreach (var pair in byDay)
        {
            if (!pair.Value.HasInput || pair.Key < start || pair.Key > end) continue;
            sum = sum.Add(pair.Value);
        }
        return sum;
    }
}
