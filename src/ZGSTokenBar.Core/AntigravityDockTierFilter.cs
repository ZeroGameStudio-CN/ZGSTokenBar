namespace ZGSTokenBar.Core;

/// <summary>Antigravity subscription categories used by the dock display.</summary>
public static class AntigravityDockTierFilter
{
    public static IReadOnlyList<string> All { get; } = Array.AsReadOnly(new[] { "free", "pro", "ultra", "other" });

    public static string[] Normalize(IEnumerable<string>? selected) => DockTierSelection.Normalize(selected, All);

    public static string Category(string? plan) => plan?.Trim().ToLowerInvariant() switch
    {
        "free" or "free-tier" or "g1-free-tier" => "free",
        "pro" or "ai pro" or "google ai pro" or "g1-pro-tier" => "pro",
        "ultra" or "ai ultra" or "google ai ultra" or "g1-ultra-tier" => "ultra",
        _ => "other",
    };
}

internal static class DockTierSelection
{
    internal static string[] Normalize(IEnumerable<string>? selected, IReadOnlyList<string> all)
    {
        if (selected is null) return all.ToArray();
        var values = selected.Where(value => !string.IsNullOrWhiteSpace(value))
            .Select(value => value.Trim()).ToHashSet(StringComparer.OrdinalIgnoreCase);
        return all.Where(values.Contains).ToArray();
    }
}
