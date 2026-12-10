using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Cli;

internal static partial class CliApplication
{
    private const string MiniTiersUsage = "mini tiers <codex|antigravity> [--set <tiers|all|none>]";

    private static Task<int> MiniTiersAsync(string[] args, CliArguments options)
    {
        const string command = "mini tiers";
        if (args is ["help" or "--help" or "-h"])
        {
            string[] help =
            [
                MiniTiersUsage,
                "Codex tiers: free,plus,pro,other. Antigravity tiers: free,pro,ultra,other.",
                "Use a comma-separated list. These settings apply to the taskbar and overflow. Use --json for structured results.",
            ];
            return Task.FromResult(CliOutput.Result(options.Json, command,
                JsonSerializer.SerializeToElement(help, CliJsonContext.Default.StringArray), string.Join(Environment.NewLine, help)));
        }

        var provider = args.FirstOrDefault()?.ToLowerInvariant();
        if (provider == "agy") provider = "antigravity";
        if (provider is not ("codex" or "antigravity"))
            return Task.FromResult(CliOutput.Invalid(options.Json, command, "Use " + MiniTiersUsage + "."));
        return DockTiersAsync(command + " " + provider, args[1..], options, provider);
    }

    private static Task<int> DockTiersAsync(string command, string[] args, CliArguments options, string? provider = null)
    {
        var antigravity = provider == "antigravity";
        string[]? tiers = null;
        if (args.Length != 0)
        {
            if (args.Length != 2 || args[0] != "--set")
                return Task.FromResult(CliOutput.Invalid(options.Json, command, "Use tiers --set <comma-separated tiers|all|none>."));
            tiers = args[1].ToLowerInvariant() switch
            {
                "all" => (antigravity ? AntigravityDockTierFilter.All : CodexDockTierFilter.All).ToArray(),
                "none" => [],
                var text => text.Split(',', StringSplitOptions.TrimEntries),
            };
            var normalized = antigravity ? AntigravityDockTierFilter.Normalize(tiers) : CodexDockTierFilter.Normalize(tiers);
            if (normalized.Length != tiers.Length)
                return Task.FromResult(CliOutput.Invalid(options.Json, command, "Unknown or repeated subscription tier."));
        }
        var payload = JsonSerializer.SerializeToElement(new DockAccountDisplayRequest(tiers) { Provider = provider },
            ApiJsonContext.Default.DockAccountDisplayRequest);
        return UnaryAsync(command, "ui.dock.accountDisplay", payload, options);
    }
}
