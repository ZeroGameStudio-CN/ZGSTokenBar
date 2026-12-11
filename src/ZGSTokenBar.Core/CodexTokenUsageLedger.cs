namespace ZGSTokenBar.Core;

public sealed class CodexTokenUsageLedger
{
    private readonly AppSettingsStore _store;
    private readonly Func<IReadOnlyList<string>> _homes;
    private readonly TimeSpan _conversationPersistInterval;
    private readonly object _sync = new();
    private CodexTokenUsageIndex? _pending;
    private CodexTokenUsageSummary? _summary;
    private readonly CodexConversationUsageReader _conversations;
    private readonly CodexConversationTitleReader _titles = new();
    private readonly Dictionary<string, CodexConversationTurn> _deferredConversationTurns = new(StringComparer.Ordinal);
    private DateTimeOffset _lastConversationPersistAt;
    private bool _conversationHistoryDirty;
    private IReadOnlyList<string> _recentSessionPaths = [];
    private readonly Dictionary<string, SessionDirectory> _sessionDirectories = new(StringComparer.OrdinalIgnoreCase);
    private long _fullDiscoveryAt;
    private string[] _orderedConversationPaths = [];
    private HashSet<string> _orderedConversationSource = new(StringComparer.OrdinalIgnoreCase);
    private const long FullDiscoveryIntervalMs = 30_000;
    private static readonly TimeSpan HotDirectoryAge = TimeSpan.FromDays(2);

    public CodexTokenUsageLedger(AppSettingsStore store, TimeSpan conversationPersistInterval = default)
        : this(store, CachedHomes(), conversationPersistInterval)
    {
    }

    /// <summary>
    /// Codex homes only change when Cockpit rewrites its instance registry, so the registry is
    /// parsed again only when that file's size or write time changes.
    /// </summary>
    private static Func<IReadOnlyList<string>> CachedHomes()
    {
        var sync = new object();
        (long Length, long Ticks, long BridgeLength, long BridgeTicks, string Home)? stamp = null;
        IReadOnlyList<string> homes = [];
        return () =>
        {
            var registry = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".antigravity_cockpit", "codex_instances.json");
            (long, long, long, long, string) current;
            try
            {
                var file = new FileInfo(registry);
                var bridge = new FileInfo(InteractiveCodexHomes.RegistryPath);
                current = (file.Exists ? file.Length : -1, file.Exists ? file.LastWriteTimeUtc.Ticks : 0,
                    bridge.Exists ? bridge.Length : -1, bridge.Exists ? bridge.LastWriteTimeUtc.Ticks : 0, CodexQuotaService.CodexHome());
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
            {
                return DiscoverHomes();
            }
            lock (sync)
            {
                if (stamp != current)
                {
                    homes = DiscoverHomes();
                    stamp = current;
                }
                return homes;
            }
        };
        static IReadOnlyList<string> DiscoverHomes() => new[] { CodexQuotaService.CodexHome() }
            .Concat(InteractiveCodexHomes.Read(InteractiveCodexHomes.RegistryPath))
            .Concat(CockpitCodexInstanceActivity.ReadTokenUsageHomes()).Distinct(StringComparer.OrdinalIgnoreCase).ToArray();
    }

    internal CodexTokenUsageLedger(
        AppSettingsStore store,
        Func<IReadOnlyList<string>> homes,
        TimeSpan conversationPersistInterval = default)
    {
        _store = store;
        _homes = homes;
        _conversationPersistInterval = conversationPersistInterval > TimeSpan.Zero
            ? conversationPersistInterval
            : TimeSpan.Zero;
        _conversations = new(store.CodexConversationCheckpointDirectory);
    }

    public CodexTokenUsageSummary? Snapshot(DateTimeOffset now)
    {
        lock (_sync)
        {
            if (_pending is null && _store.TryLoadCodexTokenUsageIndex(out var index))
                _summary = new CodexTokenUsageReader(index).Snapshot(now);
            if (_summary is null) return null;
            var effective = _deferredConversationTurns.Count > 0
                ? _summary with
                {
                    ConversationHistory = MergeConversationHistory(
                        _summary.ConversationHistory,
                        _deferredConversationTurns.Values.ToArray(),
                        now),
                }
                : _summary;
            return _titles.Apply(effective, _homes(), default, _recentSessionPaths);
        }
    }

    public CodexTokenUsageSummary? Refresh(DateTimeOffset now, CancellationToken cancellationToken = default)
    {
        lock (_sync)
        {
            CodexTokenUsageReadResult? observed = null;
            try
            {
                // Reload and scan while holding the ledger's cross-process write lock.
                // An older desktop/CLI reader must never replace a newer durable index.
                var committed = _store.UpdateCodexTokenUsageIndex(current =>
                {
                    cancellationToken.ThrowIfCancellationRequested();
                    var retrying = _pending is not null;
                    var baselineChanged = _pending is not null
                        && (current.HistoricalBaselineTokens != _pending.HistoricalBaselineTokens
                            || current.HistoricalBaselineAt != _pending.HistoricalBaselineAt);
                    if (baselineChanged)
                    {
                        _pending = null;
                        retrying = false;
                    }
                    var reader = new CodexTokenUsageReader(MergePending(current, _pending));
                    observed = reader.Refresh(_homes(), now, cancellationToken);
                    if (retrying) observed = observed with { Changed = true };
                    if (observed.Changed) _pending = observed.Index;
                    return observed;
                });
                _pending = null;
                _summary = committed.Summary is null
                    ? null
                    : committed.Summary with { ConversationHistory = committed.Index.ConversationHistory };
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
            {
                // Keep both the useful observation and its uncommitted sessions. A later
                // refresh retries the save even if no source file changes or still exists.
                if (observed is not null) _summary = observed.Summary;
            }
            if (_summary is not null && observed is not null)
            {
                _recentSessionPaths = ConversationPaths(observed.RecentSessionPaths, cancellationToken, out _, fullDiscovery: true);
                _summary = _summary with
                {
                    RecentTurns = _conversations.Refresh(_recentSessionPaths, now, cancellationToken, fullVerify: true),
                    PendingConversationCount = _conversations.PendingSessions,
                    ConversationCheckpointRestoredCount = _conversations.RestoredSessions,
                    ConversationRestoredBytes = _conversations.RestoredBytes,
                    ConversationScannedBytes = _conversations.ScannedBytes,
                    ConversationCheckpointFailures = _conversations.CheckpointFailures,
                    LiveRateFeed = _conversations.LiveRateFeed,
                };
                _summary = PersistConversationHistory(_summary, now, forcePersist: true);
                if (_lastConversationPersistAt == default) _lastConversationPersistAt = now;
            }
            return _summary is null ? null : _titles.Apply(_summary, _homes(), cancellationToken, _recentSessionPaths);
        }
    }

    public CodexTokenUsageSummary? RefreshConversations(DateTimeOffset now, CancellationToken cancellationToken = default)
    {
        lock (_sync)
        {
            if (_summary is null) return null;
            _recentSessionPaths = ConversationPaths(_recentSessionPaths, cancellationToken, out var fullVerify);
            _summary = _summary with
            {
                RecentTurns = _conversations.Refresh(_recentSessionPaths, now, cancellationToken, fullVerify || _conversations.PendingSessions > 0),
                PendingConversationCount = _conversations.PendingSessions,
                ConversationCheckpointRestoredCount = _conversations.RestoredSessions,
                ConversationRestoredBytes = _conversations.RestoredBytes,
                ConversationScannedBytes = _conversations.ScannedBytes,
                ConversationCheckpointFailures = _conversations.CheckpointFailures,
                LiveRateFeed = _conversations.LiveRateFeed,
            };
            _summary = PersistConversationHistory(_summary, now, forcePersist: false);
            return _titles.Apply(_summary, _homes(), cancellationToken, _recentSessionPaths);
        }
    }

    public void FlushConversationHistory(DateTimeOffset now)
    {
        lock (_sync)
        {
            if (_summary is null || !_conversationHistoryDirty) return;
            _summary = PersistConversationHistory(_summary, now, forcePersist: true);
        }
    }

    private string[] ConversationPaths(IReadOnlyList<string> known, CancellationToken cancellationToken,
        out bool fullVerify, bool fullDiscovery = false)
    {
        var paths = new HashSet<string>(known, StringComparer.OrdinalIgnoreCase);
        // Resumed turns keep their original date folder. Live discovery has no session-count cap
        // and is independent of the token ledger's bounded historical accounting discovery.
        // Session trees hold thousands of entries, so directories are listed again only when their
        // own write time changes; long-idle date folders are re-checked on a slower full pass.
        var now = Environment.TickCount64;
        var full = fullDiscovery || now - _fullDiscoveryAt >= FullDiscoveryIntervalMs;
        if (full) _fullDiscoveryAt = now;
        var visited = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var hotSince = DateTime.UtcNow - HotDirectoryAge;
        foreach (var codexHome in _homes().Distinct(StringComparer.OrdinalIgnoreCase))
            VisitSessionDirectory(Path.Combine(codexHome, "sessions"), full, hotSince.Ticks, paths, visited, cancellationToken);
        foreach (var stale in _sessionDirectories.Keys.Where(key => !visited.Contains(key)).ToArray())
            _sessionDirectories.Remove(stale);
        // Ordering and copy de-duplication need a stat of every file; redo it only when the
        // discovered set changes or on the periodic full pass.
        if (!full && paths.SetEquals(_orderedConversationSource))
        {
            fullVerify = false;
            return _orderedConversationPaths;
        }
        fullVerify = true;
        _orderedConversationSource = paths;
        return _orderedConversationPaths = paths.Select(path => new FileInfo(path))
            .Where(file => file.Exists)
            .GroupBy(file => file.Name, StringComparer.Ordinal)
            .Select(group => group.OrderByDescending(file => file.Length).ThenByDescending(file => file.LastWriteTimeUtc).First())
            .OrderByDescending(file => file.LastWriteTimeUtc)
            .Select(file => file.FullName).ToArray();
    }

    private void VisitSessionDirectory(string directory, bool full, long hotSinceTicks,
        HashSet<string> paths, HashSet<string> visited, CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        if (!visited.Add(directory)) return;
        try
        {
            var info = new DirectoryInfo(directory);
            if (!info.Exists) return;
            var ticks = info.LastWriteTimeUtc.Ticks;
            if (!_sessionDirectories.TryGetValue(directory, out var entry) || entry.WriteTicks != ticks)
            {
                entry = new SessionDirectory(
                    ticks,
                    Directory.EnumerateFiles(directory, "*.jsonl", SearchOption.TopDirectoryOnly).ToArray(),
                    Directory.EnumerateDirectories(directory, "*", SearchOption.TopDirectoryOnly).ToArray());
                _sessionDirectories[directory] = entry;
            }
            paths.UnionWith(entry.Files);
            foreach (var child in entry.Children)
            {
                if (!full && _sessionDirectories.TryGetValue(child, out var leaf)
                    && leaf.Children.Length == 0 && leaf.WriteTicks < hotSinceTicks)
                {
                    // Old leaf folders only change when a session is created there, which the
                    // periodic full pass still picks up; known files in them are tracked directly.
                    visited.Add(child);
                    paths.UnionWith(leaf.Files);
                    continue;
                }
                VisitSessionDirectory(child, full, hotSinceTicks, paths, visited, cancellationToken);
            }
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException) { }
    }

    private sealed record SessionDirectory(long WriteTicks, string[] Files, string[] Children);

    private static CodexTokenUsageIndex MergePending(
        CodexTokenUsageIndex current,
        CodexTokenUsageIndex? pending)
    {
        if (pending is null) return current;
        if (current.HistoricalBaselineTokens != pending.HistoricalBaselineTokens
            || current.HistoricalBaselineAt != pending.HistoricalBaselineAt)
            throw new IOException("The Token baseline changed while a save was pending.");

        var files = current.Files.GroupBy(file => file.Key, StringComparer.Ordinal)
            .ToDictionary(group => group.Key, group => group.Last(), StringComparer.Ordinal);
        foreach (var file in pending.Files)
        {
            if (!files.TryGetValue(file.Key, out var saved) || IsNewer(file, saved))
                files[file.Key] = file;
        }
        return new CodexTokenUsageIndex
        {
            HistoricalBaselineTokens = current.HistoricalBaselineTokens,
            HistoricalBaselineAt = current.HistoricalBaselineAt,
            ConversationHistory = current.ConversationHistory,
            Files = files.Values.OrderBy(file => file.Key, StringComparer.Ordinal).ToList(),
        };
    }

    private CodexTokenUsageSummary PersistConversationHistory(
        CodexTokenUsageSummary summary,
        DateTimeOffset now,
        bool forcePersist)
    {
        var completed = summary.RecentTurns.Where(turn => turn.IsTerminal && turn.HasRecordedUsage).ToArray();
        if (completed.Length == 0 && !_conversationHistoryDirty) return summary;

        // Unchanged local history needs no full-ledger transaction. New turns,
        // pending saves and due retention still merge the latest index under lock.
        // This runs every second; the cheap check avoids rebuilding the 500-turn history.
        if (!_conversationHistoryDirty && HistoryAlreadyHolds(summary.ConversationHistory, completed, now)) return summary;
        var localUpdates = _deferredConversationTurns.Count > 0
            ? _deferredConversationTurns.Values.Concat(completed).ToArray()
            : completed;
        var mergedLocal = MergeConversationHistory(summary.ConversationHistory, localUpdates, now);
        if (!_conversationHistoryDirty && HistoryEquals(summary.ConversationHistory, mergedLocal))
            return summary;

        foreach (var turn in completed)
            _deferredConversationTurns[TurnKey(turn)] = turn;

        var elapsed = now - _lastConversationPersistAt;
        if (!forcePersist
            && _conversationPersistInterval > TimeSpan.Zero
            && _lastConversationPersistAt != default
            && elapsed >= TimeSpan.Zero
            && elapsed < _conversationPersistInterval)
        {
            _conversationHistoryDirty = true;
            return summary with { ConversationHistory = mergedLocal };
        }

        var pendingTurns = _deferredConversationTurns.Values.ToArray();
        try
        {
            var persisted = _store.UpdateCodexTokenUsageIndex(current =>
            {
                var history = MergeConversationHistory(current.ConversationHistory, pendingTurns, now);
                if (HistoryEquals(current.ConversationHistory, history))
                    return new CodexTokenUsageReadResult(summary, current, false);

                current.ConversationHistory = history;
                return new CodexTokenUsageReadResult(
                    summary with { ConversationHistory = history },
                    current,
                    true);
            });
            _lastConversationPersistAt = now;
            _conversationHistoryDirty = false;
            _deferredConversationTurns.Clear();
            return summary with { ConversationHistory = persisted.Index.ConversationHistory };
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            _conversationHistoryDirty = true;
            return summary with { ConversationHistory = mergedLocal };
        }
    }

    private static List<CodexConversationTurn> MergeConversationHistory(
        IReadOnlyList<CodexConversationTurn>? existing,
        IReadOnlyList<CodexConversationTurn> updates,
        DateTimeOffset now)
    {
        var turns = (existing ?? [])
            .Where(turn => turn.IsTerminal)
            .ToDictionary(TurnKey, StringComparer.Ordinal);
        foreach (var turn in updates)
            turns[TurnKey(turn)] = turn with { Stale = false };

        var cutoff = now.AddDays(-CodexTokenUsageIndex.ConversationHistoryRetentionDays);
        return turns.Values
            .Where(turn => turn.ObservedAt >= cutoff)
            .OrderByDescending(turn => turn.ObservedAt)
            .Take(CodexTokenUsageIndex.ConversationHistoryLimit)
            .ToList();
    }

    private IReadOnlyList<CodexConversationTurn>? _heldHistory;
    private Dictionary<string, CodexConversationTurn>? _heldHistoryByKey;
    private DateTimeOffset _heldHistoryOldest;

    /// <summary>
    /// True when merging <paramref name="completed"/> into <paramref name="history"/> would
    /// return the same list: the history is already canonical (terminal, unique, newest first,
    /// within the limit), nothing has aged out, and every completed turn is present unchanged.
    /// </summary>
    private bool HistoryAlreadyHolds(
        IReadOnlyList<CodexConversationTurn>? history,
        IReadOnlyList<CodexConversationTurn> completed,
        DateTimeOffset now)
    {
        if (history is null || history.Count == 0) return false;
        if (!ReferenceEquals(history, _heldHistory))
        {
            _heldHistory = history;
            _heldHistoryByKey = null;
            if (history.Count > CodexTokenUsageIndex.ConversationHistoryLimit) return false;
            var byKey = new Dictionary<string, CodexConversationTurn>(history.Count, StringComparer.Ordinal);
            for (var index = 0; index < history.Count; index++)
            {
                var turn = history[index];
                if (!turn.IsTerminal || turn.Stale) return false;
                if (index > 0 && history[index - 1].ObservedAt < turn.ObservedAt) return false;
                if (!byKey.TryAdd(TurnKey(turn), turn)) return false;
            }
            _heldHistoryByKey = byKey;
            _heldHistoryOldest = history[^1].ObservedAt;
        }
        if (_heldHistoryByKey is null) return false;
        if (_heldHistoryOldest < now.AddDays(-CodexTokenUsageIndex.ConversationHistoryRetentionDays)) return false;
        foreach (var turn in completed)
        {
            if (!_heldHistoryByKey.TryGetValue(TurnKey(turn), out var held)) return false;
            if (held != (turn.Stale ? turn with { Stale = false } : turn)) return false;
        }
        return true;
    }

    private static bool HistoryEquals(
        IReadOnlyList<CodexConversationTurn>? left,
        IReadOnlyList<CodexConversationTurn> right) =>
        (left ?? []).SequenceEqual(right);

    private static string TurnKey(CodexConversationTurn turn) =>
        $"{turn.SessionId}\u001f{turn.TurnId}";

    private static bool IsNewer(CodexTokenUsageFileIndex pending, CodexTokenUsageFileIndex saved)
    {
        if (pending.AccountingVersion != saved.AccountingVersion)
            return pending.AccountingVersion > saved.AccountingVersion;
        if (pending.Length != saved.Length) return pending.Length > saved.Length;
        if (pending.LastWriteTimeUtcTicks != saved.LastWriteTimeUtcTicks)
            return pending.LastWriteTimeUtcTicks > saved.LastWriteTimeUtcTicks;
        if (pending.SpendAccountingVersion != saved.SpendAccountingVersion)
            return pending.SpendAccountingVersion > saved.SpendAccountingVersion;
        if (pending.SpendScannedLength != saved.SpendScannedLength)
            return pending.SpendScannedLength.GetValueOrDefault() > saved.SpendScannedLength.GetValueOrDefault();
        return pending.BaselineTokens is not null && saved.BaselineTokens is null;
    }
}
