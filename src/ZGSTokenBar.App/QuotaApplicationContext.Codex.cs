using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

/// <summary>Codex local data: token usage, conversations and quota-token observations.</summary>
internal sealed partial class QuotaApplicationContext
{
    private async Task RefreshCodexTokenUsageAsync(DateTimeOffset observedAt)
    {
        if (!await _codexTokenUsageGate.WaitAsync(0)) return;
        try
        {
            var summary = await Task.Run(
                () => BackgroundWork.BelowNormal(() => _codexTokenUsageLedger.Refresh(observedAt, _shutdown.Token)),
                _shutdown.Token);
            _cachedCodexTokenUsage = summary;
            if (!_shutdown.IsCancellationRequested
                && !_bar.IsDisposed
                && _activeProviders.Contains(ProviderKind.Codex))
            {
                if (summary is not null)
                {
                    var rate = _observedOutput.Observe(summary.LiveRateFeed, DateTimeOffset.UtcNow);
                    summary = summary with { LiveOutputRate = rate };
                    _cachedCodexTokenUsage = summary;
                }
                _bar.SetCodexTokenUsage(summary);
                PublishCombinedLiveOutputRate(DateTimeOffset.UtcNow);
            }
        }
        catch (OperationCanceledException) when (_shutdown.IsCancellationRequested)
        {
            // Normal application shutdown.
        }
        catch (Exception error)
        {
            // Local token aggregation is best-effort and never blocks live quota.
            AppDiagnostics.Record("codex-token-usage", error);
        }
        finally
        {
            _codexTokenUsageGate.Release();
        }
    }

    private async Task RefreshCodexConversationsAsync()
    {
        if (!await _codexTokenUsageGate.WaitAsync(0)) return;
        try
        {
            var summary = await Task.Run(
                () => BackgroundWork.BelowNormal(() => _codexTokenUsageLedger.RefreshConversations(DateTimeOffset.UtcNow, _shutdown.Token)),
                _shutdown.Token);
            if (_shutdown.IsCancellationRequested || _bar.IsDisposed || summary is null
                || !_activeProviders.Contains(ProviderKind.Codex)) return;
            var now = DateTimeOffset.UtcNow;
            var rate = _observedOutput.Observe(summary.LiveRateFeed, now);
            summary = summary with { LiveOutputRate = rate };
            _cachedCodexTokenUsage = summary;
            _bar.SetCodexTokenUsage(summary);
            PublishCombinedLiveOutputRate(now);
        }
        catch (OperationCanceledException) when (_shutdown.IsCancellationRequested) { }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException) { }
        finally { _codexTokenUsageGate.Release(); }
    }

    private async Task RefreshExternalProviderTokensAsync()
    {
        if (!await _externalTokenUsageGate.WaitAsync(0)) return;
        try
        {
            var summary = await Task.Run(
                () => BackgroundWork.BelowNormal(() => _externalProviderTokenLedger.Refresh(DateTimeOffset.UtcNow, _shutdown.Token)),
                _shutdown.Token);
            if (!_shutdown.IsCancellationRequested && !_bar.IsDisposed)
                _bar.SetExternalProviderTokens(summary);
        }
        catch (OperationCanceledException) when (_shutdown.IsCancellationRequested)
        {
            // Normal application shutdown.
        }
        catch (Exception error)
        {
            AppDiagnostics.Record("external-provider-tokens", error);
        }
        finally
        {
            _externalTokenUsageGate.Release();
        }
    }

    private async Task RefreshExternalConversationsAsync()
    {
        if (!await _externalConversationsGate.WaitAsync(0)) return;
        try
        {
            var snapshot = await Task.Run(
                () => BackgroundWork.BelowNormal(() => _externalConversationTracker.RefreshSnapshot(DateTimeOffset.UtcNow, _shutdown.Token)),
                _shutdown.Token);
            Volatile.Write(ref _lastExternalConversationsTick, Environment.TickCount64);
            if (!_shutdown.IsCancellationRequested && !_bar.IsDisposed)
            {
                _cachedExternalRateFeed = snapshot.LiveRateFeed;
                _bar.SetExternalConversations(snapshot.Turns);
                PublishCombinedLiveOutputRate(DateTimeOffset.UtcNow);
            }
        }
        catch (OperationCanceledException) when (_shutdown.IsCancellationRequested)
        {
        }
        catch (Exception error)
        {
            AppDiagnostics.Record("external-conversations", error);
        }
        finally
        {
            _externalConversationsGate.Release();
        }
    }

    private void PublishCombinedLiveOutputRate(DateTimeOffset now)
    {
        var codexFeed = _activeProviders.Contains(ProviderKind.Codex)
            ? _cachedCodexTokenUsage?.LiveRateFeed
            : null;
        var combinedFeed = ObservedOutputRate.CombineFeeds(codexFeed, _cachedExternalRateFeed, now);
        _bar.SetLiveOutputRate(_observedOutput.Observe(combinedFeed, now));
    }

    private IReadOnlyDictionary<string, CodexQuotaTokenSummary> CodexQuotaTokenSummaries(
        DateTimeOffset now)
    {
        var recentWeeklyByCard = _snapshot.CodexQuotaTokenCounters
            .Where(counter => counter.RecentWeeklyAverageTokens is not null)
            .GroupBy(counter => counter.CardKey, StringComparer.Ordinal)
            .ToDictionary(
                group => group.Key,
                group => group.First().RecentWeeklyAverageTokens,
                StringComparer.Ordinal);
        return _codexQuotaTokenTracker.ExportSummaries(now)
            .Select(summary => summary with
            {
                RecentWeeklyAverageTokens = recentWeeklyByCard.TryGetValue(
                    summary.CardKey,
                    out var recentWeeklyAverageTokens)
                        ? recentWeeklyAverageTokens
                        : null,
            })
            .ToDictionary(
                summary => new CodexQuotaTokenSeriesKey(
                    summary.CardKey,
                    summary.WindowLabel,
                    summary.DurationTicks).ToString(),
                summary => summary,
                StringComparer.Ordinal);
    }

    internal static IReadOnlyList<CodexQuotaTokenObservation> CodexQuotaTokenObservations(
        QuotaSnapshot snapshot,
        DateTimeOffset observedAt)
    {
        if (!snapshot.Health.Any(health =>
                health.Provider == ProviderKind.Codex
                && health.Connected
                && health.Code is ProviderHealthCode.Current or ProviderHealthCode.Unknown))
        {
            return [];
        }

        var cards = snapshot.Cards
            .Where(card => card.Provider == ProviderKind.Codex && !card.IsService)
            .ToDictionary(card => card.Key, StringComparer.Ordinal);
        var observations = new List<CodexQuotaTokenObservation>();
        foreach (var counter in snapshot.CodexQuotaTokenCounters)
        {
            if (counter.LifetimeTokens < 0
                || !QuotaPaceTracker.IsFreshCapture(counter.CapturedAt, snapshot.CapturedAt, observedAt)
                || !cards.TryGetValue(counter.CardKey, out var card)
                || card.CapturedAt is not { } cardCapturedAt
                || !QuotaPaceTracker.IsFreshCapture(cardCapturedAt, snapshot.CapturedAt, observedAt))
            {
                continue;
            }

            foreach (var window in card.Windows)
            {
                if (window.Duration != TimeSpan.FromHours(5)
                    && window.Duration != TimeSpan.FromDays(7))
                {
                    continue;
                }

                if (window.UsedPercent is not { } used
                    || !double.IsFinite(used)
                    || used is < 0 or > 100
                    || window.ResetsAt is not { } reset
                    || window.Duration <= TimeSpan.Zero)
                {
                    continue;
                }

                observations.Add(new CodexQuotaTokenObservation(
                    counter.CardKey,
                    window.Label,
                    window.Duration.Ticks,
                    counter.CapturedAt,
                    used,
                    reset,
                    CodexQuotaTokenTracker.ProfileLifetimeSourceKey,
                    counter.LifetimeTokens));
            }
        }

        return observations;
    }
}
