namespace ZGSTokenBar.Core;

public readonly record struct QuotaWindowSelection(
    QuotaWindow? Primary,
    QuotaWindow? Secondary,
    bool WeeklyBlocked);

public readonly record struct UsageWindowSelection(
    UsageWindow? Primary,
    UsageWindow? Secondary,
    bool WeeklyBlocked);

/// <summary>
/// Resolves which quota window (5h, 7d, or tightest auto) drives a taskbar ring's primary outer arc
/// and which complementary window drives its concentric inner arc.
/// </summary>
public static class DockRingWindowPolicy
{
    public const string Auto = "auto";
    public const string FiveHour = "5h";
    public const string SevenDay = "7d";
    public const string Default = SevenDay;

    public static readonly string[] AllModes = [SevenDay, Auto, FiveHour];

    public static string NormalizeMode(string? value)
    {
        if (string.IsNullOrWhiteSpace(value)) return Default;
        return value.Trim().ToLowerInvariant() switch
        {
            "auto" => Auto,
            "5h" or "5hr" or "5hour" or "session" or "primary" => FiveHour,
            "7d" or "1w" or "week" or "weekly" => SevenDay,
            _ => Default,
        };
    }

    public static string NextMode(string? current) => NormalizeMode(current) switch
    {
        Auto => FiveHour,
        FiveHour => SevenDay,
        _ => Auto,
    };

    /// <summary>
    /// Advances the ring window mode from the popover chip so that clicking while in Auto immediately
    /// switches away from the window currently displayed (5h ↔ 7d) instead of appearing to stay put.
    /// </summary>
    public static string NextModeForDisplayed(string? effectiveMode, string? displayedWindowKind)
    {
        var normalized = NormalizeMode(effectiveMode);
        if (normalized == Auto)
        {
            return displayedWindowKind == FiveHour ? SevenDay
                : displayedWindowKind == SevenDay ? FiveHour
                : FiveHour;
        }
        return NextMode(normalized);
    }

    public static string NormalizeProviderId(string? providerId) =>
        string.IsNullOrWhiteSpace(providerId) ? string.Empty : providerId.Trim().ToLowerInvariant();

    public static Dictionary<string, string> NormalizeOverrides(IReadOnlyDictionary<string, string>? overrides)
    {
        var result = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        if (overrides is null) return result;
        foreach (var entry in overrides)
        {
            var key = NormalizeProviderId(entry.Key);
            if (key.Length == 0 || key.Length > 128) continue;
            var mode = NormalizeMode(entry.Value);
            result[key] = mode;
        }
        return result;
    }

    public static (string EffectiveMode, bool IsOverride) Resolve(
        string? globalMode,
        IReadOnlyDictionary<string, string>? overrides,
        string? providerId)
    {
        var key = NormalizeProviderId(providerId);
        if (key.Length > 0 && overrides is not null && overrides.TryGetValue(key, out var specific))
            return (NormalizeMode(specific), true);
        return (NormalizeMode(globalMode), false);
    }

    public static string? Classify(QuotaWindow window) =>
        window.WindowKind ?? Classify(window.Label, window.Duration) ?? Classify(window.SeriesId, TimeSpan.Zero);

    public static string? Classify(UsageWindow window) =>
        Classify(string.IsNullOrWhiteSpace(window.Label) ? window.Id : window.Label, window.Duration ?? TimeSpan.Zero)
        ?? Classify(window.Id, TimeSpan.Zero);

    public static string? Classify(string? label, TimeSpan duration)
    {
        if (duration > TimeSpan.Zero)
        {
            if (duration >= TimeSpan.FromHours(4) && duration <= TimeSpan.FromHours(6)) return FiveHour;
            if (duration >= TimeSpan.FromDays(6) && duration <= TimeSpan.FromDays(8)) return SevenDay;
        }
        if (string.IsNullOrWhiteSpace(label)) return null;
        var text = label.Trim().TrimStart('★').Trim().ToLowerInvariant();
        if (text is "5h" or "5hr" or "5hour" or "5 hours" or "5小时"
            || text.EndsWith(" · 5h", StringComparison.Ordinal)
            || text.EndsWith("-5h", StringComparison.Ordinal)
            || text.Contains("five hour", StringComparison.Ordinal))
        {
            return FiveHour;
        }
        if (text is "7d" or "1w" or "week" or "weekly" or "7 days" or "7天" or "周"
            || text.EndsWith(" · 7d", StringComparison.Ordinal)
            || text.EndsWith("-7d", StringComparison.Ordinal)
            || text.Contains("weekly", StringComparison.Ordinal))
        {
            return SevenDay;
        }
        return null;
    }

    public static QuotaWindowSelection Select(IReadOnlyList<QuotaWindow> windows, string? mode)
    {
        if (windows.Count == 0) return default;
        var usable = windows.Where(w => w.UsedPercent is not null).ToArray();
        if (usable.Length == 0) return new QuotaWindowSelection(windows[0], null, false);

        var normalized = NormalizeMode(mode);
        var w5h = usable.Where(w => Classify(w) == FiveHour).OrderByDescending(w => w.UsedPercent).FirstOrDefault();
        var w7d = usable.Where(w => Classify(w) == SevenDay).OrderByDescending(w => w.UsedPercent).FirstOrDefault();
        var tightest = usable.OrderByDescending(w => w.UsedPercent).First();

        QuotaWindow primary;
        QuotaWindow? secondary;
        if (normalized == FiveHour && w5h is not null)
        {
            primary = w5h;
            secondary = w7d;
        }
        else if (normalized == SevenDay && w7d is not null)
        {
            primary = w7d;
            secondary = w5h;
        }
        else
        {
            primary = tightest;
            var primaryKind = Classify(primary);
            secondary = primaryKind == FiveHour
                ? w7d
                : primaryKind == SevenDay
                    ? w5h
                    : usable.FirstOrDefault(w => !ReferenceEquals(w, primary));
        }

        if (ReferenceEquals(secondary, primary)) secondary = null;
        var weeklyBlocked = Classify(primary) == FiveHour
            && w7d is { UsedPercent: >= 100 };
        return new QuotaWindowSelection(primary, secondary, weeklyBlocked);
    }

    public static UsageWindowSelection SelectUsage(
        IReadOnlyList<UsageWindow> windows,
        string? mode,
        bool scopeToHighlightedGroup = false)
    {
        if (windows.Count == 0) return default;
        var limited = windows.Where(w => w.UsedPercent is not null && !w.Unlimited).ToArray();
        if (limited.Length == 0)
            return new UsageWindowSelection(windows[0], null, false);

        UsageWindow[] candidates = limited;
        if (scopeToHighlightedGroup)
        {
            var highlighted = limited.Where(w => w.Highlighted).ToArray();
            if (highlighted.Length > 0)
            {
                candidates = highlighted;
            }
            else
            {
                var firstGroup = AntigravityGroups.GroupOf(limited[0]);
                if (!string.IsNullOrWhiteSpace(firstGroup))
                {
                    var grouped = limited.Where(w => string.Equals(AntigravityGroups.GroupOf(w), firstGroup, StringComparison.OrdinalIgnoreCase)).ToArray();
                    if (grouped.Length > 0) candidates = grouped;
                }
            }
        }

        var normalized = NormalizeMode(mode);
        var w5h = candidates.Where(w => Classify(w) == FiveHour).OrderByDescending(w => w.UsedPercent).FirstOrDefault();
        var w7d = candidates.Where(w => Classify(w) == SevenDay).OrderByDescending(w => w.UsedPercent).FirstOrDefault();
        var tightest = candidates.OrderByDescending(w => w.UsedPercent).First();

        UsageWindow primary;
        UsageWindow? secondary;
        if (normalized == FiveHour && w5h is not null)
        {
            primary = w5h;
            secondary = w7d;
        }
        else if (normalized == SevenDay && w7d is not null)
        {
            primary = w7d;
            secondary = w5h;
        }
        else
        {
            // Inside Auto mode, always pick the tightest window within the already-scoped candidate set.
            primary = tightest;
            var primaryKind = Classify(primary);
            secondary = primaryKind == FiveHour
                ? w7d
                : primaryKind == SevenDay
                    ? w5h
                    : candidates.FirstOrDefault(w => !ReferenceEquals(w, primary));
        }

        if (ReferenceEquals(secondary, primary)) secondary = null;
        var weeklyBlocked = Classify(primary) == FiveHour
            && w7d is { UsedPercent: >= 100 };
        return new UsageWindowSelection(primary, secondary, weeklyBlocked);
    }

    public static double? RemainingOf(QuotaWindow? window) =>
        window?.UsedPercent is { } used ? Math.Clamp(100 - used, 0, 100) : null;

    public static double? RemainingOf(UsageWindow? window) => UsageFormatting.Remaining(window);
}
