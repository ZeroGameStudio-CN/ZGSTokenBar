using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Core;

/// <summary>One live anchor and at most one pre-reset reading per account and quota window.</summary>
public sealed record CodexResetState(
    string? Plan, DateTimeOffset CapturedAt, double UsedPercent, DateTimeOffset? ResetsAt,
    CodexResetReading? PreviousReset);

public static class CodexResetTracker
{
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
        IReadOnlyDictionary<string, string>? cockpitIds = null)
    {
        var history = previous?.CodexResetHistory
            ?.Where(pair => pair.Value is { UsedPercent: >= 0 and <= 100 } state
                && state.CapturedAt <= now && state.CapturedAt > now.AddDays(-31))
            .ToDictionary(StringComparer.Ordinal) ?? new Dictionary<string, CodexResetState>(StringComparer.Ordinal);
        if (!snapshot.Health.Any(h => h.Provider == ProviderKind.Codex && h.Connected
                && h.Code is ProviderHealthCode.Current or ProviderHealthCode.Unknown))
            return snapshot with { CodexResetHistory = history };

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
                if (last is not null && last.Plan == plan && capturedAt - last.CapturedAt <= window.Duration)
                {
                    reading = ResetObserved(last, used, capturedAt, window.ResetsAt)
                        ? new CodexResetReading(100 - last.UsedPercent, last.CapturedAt)
                        : last.PreviousReset;
                }
                else if (last is null && cockpitIds?.TryGetValue(card.CodexAccountSelector!, out var id) == true)
                {
                    reading = CockpitResetHistory.Read(CockpitCodexQuotaReader.DefaultHome(), id, window, capturedAt);
                }
                history[key] = new(plan, capturedAt, used, window.ResetsAt, reading);
            }
        }
        return snapshot with { CodexResetHistory = history };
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
