using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Core;

/// <summary>One live anchor and at most one pre-reset reading per account and quota window.</summary>
public sealed record CodexResetState(
    string? Plan, DateTimeOffset CapturedAt, double UsedPercent, DateTimeOffset? ResetsAt,
    CodexResetReading? PreviousReset)
{
    // A small correction is provisional. Only confirmed PreviousReset readings survive a restart.
    internal CodexFullRefill? RecentRefill { get; init; }
}

internal sealed record CodexFullRefill(string Account, string Window, long DurationTicks,
    DateTimeOffset FirstFullAt, CodexResetReading Before);

public static class CodexResetTracker
{
    private static readonly TimeSpan RefillMatchWindow = TimeSpan.FromMinutes(5);

    public static CodexResetReading? PreviousReset(this QuotaSnapshot snapshot, QuotaCard card, QuotaWindow window)
    {
        if (!Eligible(card, window)) return null;
        var state = snapshot.CodexResetHistory?.GetValueOrDefault(Key(card, window));
        return state?.PreviousReset is { RemainingPercent: >= 0 and <= 100 } reading
            && state.Plan == Plan(card) && reading.CapturedAt < state.CapturedAt
            && state.CapturedAt <= (card.CapturedAt ?? snapshot.CapturedAt)
                ? reading : null;
    }

    // Build a new candidate. The existing jump stabilizer can discard it without changing the last good anchor.
    internal static QuotaSnapshot Update(QuotaSnapshot? previous, QuotaSnapshot snapshot, DateTimeOffset now,
        IReadOnlyDictionary<string, string>? cockpitIds = null, int refreshMinutes = 5)
    {
        var history = previous?.CodexResetHistory
            ?.Where(pair => pair.Value is { UsedPercent: >= 0 and <= 100 } state
                && state.CapturedAt <= now && state.CapturedAt > now.AddDays(-31))
            .ToDictionary(StringComparer.Ordinal) ?? new Dictionary<string, CodexResetState>(StringComparer.Ordinal);
        if (!snapshot.Health.Any(h => h.Provider == ProviderKind.Codex && h.Connected
                && h.Code is ProviderHealthCode.Current or ProviderHealthCode.Unknown))
            return snapshot with { CodexResetHistory = history };

        var maxSampleGap = TimeSpan.FromMinutes(Math.Clamp(refreshMinutes, 1, 60) + 1);
        var observedRefill = false;
        foreach (var card in snapshot.Cards)
        {
            var capturedAt = card.CapturedAt ?? snapshot.CapturedAt;
            if (capturedAt > now || capturedAt < now.AddMinutes(-1)) continue;
            foreach (var window in card.Windows)
            {
                if (!Eligible(card, window) || window.ResetsAt <= capturedAt) continue;
                var key = Key(card, window);
                var last = history.GetValueOrDefault(key);
                if (last?.CapturedAt >= capturedAt) continue;
                var used = window.UsedPercent!.Value;
                var plan = Plan(card);
                CodexResetReading? reading = null;
                CodexFullRefill? refill = null;
                if (last is not null && last.Plan == plan && capturedAt - last.CapturedAt <= window.Duration)
                {
                    var reset = ResetObserved(last, used, capturedAt, window.ResetsAt);
                    reading = reset ? new CodexResetReading(100 - last.UsedPercent, last.CapturedAt) : last.PreviousReset;
                    if (used == 0 && last.UsedPercent > 0)
                    {
                        if (capturedAt - last.CapturedAt <= maxSampleGap)
                        {
                            refill = new(card.CodexAccountSelector!, QuotaPaceTracker.NormalizeWindowLabel(window),
                                window.Duration.Ticks, capturedAt, new(100 - last.UsedPercent, last.CapturedAt));
                            observedRefill = true;
                        }
                    }
                    else if (!reset && last.RecentRefill is { } recent && now - recent.FirstFullAt <= RefillMatchWindow)
                    {
                        // Keep the original transition even if an active account starts spending again.
                        refill = recent;
                    }
                }
                else if (last is null && cockpitIds?.TryGetValue(card.CodexAccountSelector!, out var id) == true)
                {
                    reading = CockpitResetHistory.Read(CockpitCodexQuotaReader.DefaultHome(), id, window, capturedAt);
                }
                history[key] = new(plan, capturedAt, used, window.ResetsAt, reading) { RecentRefill = refill };
            }
        }
        if (observedRefill) MatchRefills(history, now);
        return snapshot with { CodexResetHistory = history };
    }

    // Active and idle accounts can be polled separately. The reset must be possible in both
    // intervals (last non-full sample, first full sample], for distinct accounts in the same window.
    private static void MatchRefills(Dictionary<string, CodexResetState> history, DateTimeOffset now)
    {
        var recent = history.Where(pair => pair.Value.RecentRefill is { } refill
            && now - refill.FirstFullAt <= RefillMatchWindow).ToArray();
        foreach (var (key, state) in recent)
        {
            var fill = state.RecentRefill!;
            if (state.PreviousReset == fill.Before) continue;
            if (recent.Any(pair => pair.Value.RecentRefill is { } other
                    && other.Account != fill.Account && other.Window == fill.Window && other.DurationTicks == fill.DurationTicks
                    && other.Before.CapturedAt < fill.FirstFullAt && fill.Before.CapturedAt < other.FirstFullAt))
                history[key] = state with { PreviousReset = fill.Before };
        }
    }

    private static bool Eligible(QuotaCard card, QuotaWindow window) =>
        card is { Provider: ProviderKind.Codex, IsService: false, HasAccountIdentity: true, CodexAccountSelector.Length: > 0 }
        && window.Duration > TimeSpan.Zero && window.UsedPercent is >= 0 and <= 100;

    private static string Key(QuotaCard card, QuotaWindow window) =>
        QuotaPaceTracker.SeriesKey(card.CodexAccountSelector!, window);

    private static string? Plan(QuotaCard card) =>
        CodexPlanNormalization.Normalize(card.Badge) ?? card.Badge?.Trim().ToLowerInvariant();

    private static bool ResetObserved(CodexResetState last, double used, DateTimeOffset capturedAt, DateTimeOffset? reset)
    {
        // An idle 100% window often slides forward with every poll. A clock adjustment alone isn't a refill.
        if (last.UsedPercent == 0) return false;
        var advanced = reset - last.ResetsAt > QuotaPaceTracker.ResetTolerance;
        if (advanced && last.ResetsAt <= capturedAt) return true;
        var drop = last.UsedPercent - used;
        return drop > 0 && (advanced || drop >= QuotaSnapshotStabilizer.JumpThreshold
            || used == 0 && drop > QuotaPaceTracker.ResetDropThreshold);
    }
}
