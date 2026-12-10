using System.Text.Json;

namespace ZGSTokenBar.Core;

public static partial class UsageParsers
{
    internal static string? CockpitUsageProvider(string platform) => platform switch
    {
        "antigravity" or "antigravity_ide" => UsageProviderIds.Antigravity,
        "github-copilot" => UsageProviderIds.Copilot,
        "grok" => UsageProviderIds.Grok,
        "cursor" => UsageProviderIds.Cursor,
        _ => null,
    };

    internal static DateTimeOffset? CockpitQuotaTimestamp(JsonElement quota) => Time(quota, "updatedAt");

    internal static UsageParseResult? ParseCockpitUsage(string platform, JsonElement data) => platform switch
    {
        "antigravity" or "antigravity_ide" => ParseCockpitAntigravity(data),
        "github-copilot" => ParseCockpitCopilot(data),
        "grok" => ParseCockpitGrok(data),
        "cursor" => ParseCockpitCursor(data),
        _ => null,
    };

    private static UsageParseResult? ParseCockpitAntigravity(JsonElement data)
    {
        if (data.ArrayProperty("models") is not { } models
            || data.TryGetProperty("summaryStale", out var stale) && stale.ValueKind == JsonValueKind.True) return null;
        var summaryWindows = new List<UsageWindow>();
        var modelWindows = new List<UsageWindow>();
        foreach (var model in models.EnumerateArray())
        {
            if (model.StringProperty("name") is not { Length: <= 120 } name || name.Any(char.IsControl)
                || model.NumberProperty("percentage") is not { } remaining || remaining is < 0 or > 100) continue;
            var summary = name switch
            {
                "gemini-weekly" => ("Gemini · 7d", (TimeSpan?)TimeSpan.FromDays(7)),
                "gemini-5h" => ("Gemini · 5h", (TimeSpan?)TimeSpan.FromHours(5)),
                "3p-weekly" => ("Claude/GPT · 7d", (TimeSpan?)TimeSpan.FromDays(7)),
                "3p-5h" => ("Claude/GPT · 5h", (TimeSpan?)TimeSpan.FromHours(5)),
                _ => ((string?)null, (TimeSpan?)null),
            };
            if (summary.Item1 is { } summaryLabel)
            {
                summaryWindows.Add(new UsageWindow(summaryLabel, summaryLabel, 100 - remaining, Time(model, "reset_time"), summary.Item2));
            }
            else
            {
                var label = AntigravityGroup(CockpitModelLabel(model, name));
                modelWindows.Add(new UsageWindow(label, label, 100 - remaining, Time(model, "reset_time"), null));
            }
        }
        // Prefer canonical pool summary buckets when Cockpit provides them alongside per-model rows,
        // so high-remaining individual models cannot crowd out weekly/5h pool limits under the 8-window cap.
        var selected = summaryWindows.Count > 0 ? summaryWindows : modelWindows;
        return selected.Count == 0 ? null : new(OrderAntigravity(selected).Take(8).ToArray(), null, [], null, null);
    }

    private static string CockpitModelLabel(JsonElement model, string name) =>
        model.StringProperty("display_name") is { Length: <= 120 } display && !display.Any(char.IsControl)
            ? display : name;

    private static UsageParseResult? ParseCockpitCopilot(JsonElement data)
    {
        if (data.ObjectProperty("windows") is not { } quotas) return null;
        var reset = Time(data, "resetDate");
        var windows = new List<UsageWindow>();
        foreach (var name in new[] { "premium_interactions", "chat", "completions" })
        {
            if (quotas.ObjectProperty(name) is not { } quota) continue;
            var unlimited = quota.TryGetProperty("unlimited", out var flag) && flag.ValueKind == JsonValueKind.True;
            var remaining = quota.NumberProperty("remainingPercent");
            if (!unlimited && remaining is not (>= 0 and <= 100)) continue;
            windows.Add(new(name, CopilotLabel(name), unlimited ? null : 100 - remaining, reset, TimeSpan.FromDays(30), unlimited));
        }
        return windows.Count == 0 ? null : new(windows, null, [], null, null);
    }

    private static UsageParseResult? ParseCockpitGrok(JsonElement data)
    {
        var used = data.NumberProperty("weeklyLimitPercent");
        if (used is not (>= 0 and <= 100)) return null;
        var reset = Time(data, "periodEnd");
        var start = Time(data, "periodStart");
        TimeSpan? duration = reset > start ? reset - start : null;
        return new([new("credits", WindowLabel(duration), used, reset, duration)], null, [], null, null);
    }

    private static UsageParseResult? ParseCockpitCursor(JsonElement data)
    {
        if (data.ObjectProperty("plan") is not { } plan
            || plan.NumberProperty("usedPercent") is not { } used || used is < 0 or > 100) return null;
        var reset = Time(plan, "resetDate");
        return new([new("plan", "Plan", used, reset, null)], null, [], null, null);
    }
}
