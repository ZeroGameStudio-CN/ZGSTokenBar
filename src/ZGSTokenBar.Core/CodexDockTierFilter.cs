namespace ZGSTokenBar.Core;

/// <summary>Display-only categories. This never changes account discovery or usage collection.</summary>
public static class CodexDockTierFilter
{
    public static IReadOnlyList<string> All { get; } = Array.AsReadOnly(new[] { "free", "plus", "pro", "other" });

    public static string[] Normalize(IEnumerable<string>? selected) => DockTierSelection.Normalize(selected, All);

    public static string Category(string? plan) => CodexPlanNormalization.Normalize(plan) switch
    {
        "free" => "free",
        "plus" => "plus",
        "pro" => "pro",
        _ => "other",
    };
}
