using System.Globalization;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Cli;

internal static partial class CliApplication
{
    private static readonly string[] CodexAccountHelp =
    [
        "codex-accounts list [--offset N]",
        "codex-accounts preview [--file <export.json> ...] [--offset N]",
        "codex-accounts sync (--id <id> [--id <id> ...] | --all)",
        "codex-accounts import --file <export.json> [--file <export.json> ...] (--id <id> [--id <id> ...] | --all)",
        "codex-accounts remove --id <id> [--id <id> ...]",
        "codex-accounts quota [--offset N]",
        "codex-accounts tiers [--set free,plus,pro,other | all | none] (desktop)",
        "codex-accounts open",
    ];

    private static async Task<int> CodexAccountsCommandAsync(string[] args, CliArguments options)
    {
        var action = args.Length == 0 ? "list" : args[0].ToLowerInvariant();
        var command = "codex-accounts";
        if (action is "help" or "--help" or "-h")
        {
            if (args.Length != 1) return CliOutput.Invalid(options.Json, command, "Unexpected help arguments.");
            return CliOutput.Result(options.Json, command, JsonSerializer.SerializeToElement(CodexAccountHelp, CliJsonContext.Default.StringArray),
                string.Join(Environment.NewLine, CodexAccountHelp) + Environment.NewLine +
                "Preview reads the local Cockpit accounts unless given export files. Sync follows the selected Cockpit accounts. " +
                "Use --json for structured results. Use --profile headless before the command to work with the local store offline. Open and tiers require the desktop.");
        }
        if (action == "tiers") return await CodexTiersAsync(args, options);
        if (action is not ("list" or "preview" or "sync" or "import" or "remove" or "quota" or "open"))
            return CliOutput.Invalid(options.Json, command, "Unknown account action. See codex-accounts help.");
        command += " " + action;
        if (action == "open") return args.Length == 1
            ? await UnaryAsync(command, "ui.codex.import.open", null, options)
            : CliOutput.Invalid(options.Json, command, "Open takes no arguments.");

        var files = new List<string>();
        var ids = new HashSet<string>(StringComparer.Ordinal);
        int? offset = null;
        var all = false;
        for (var index = 1; index < args.Length; index++)
        {
            var option = args[index];
            if (option == "--all" && !all) { all = true; continue; }
            if (option is not ("--file" or "--id" or "--offset") || index + 1 >= args.Length ||
                args[index + 1].StartsWith("--", StringComparison.Ordinal))
                return CliOutput.Invalid(options.Json, command, "Invalid option or missing value. See codex-accounts help.");
            var value = args[++index];
            if (option == "--file")
            {
                try { files.Add(Path.GetFullPath(value)); }
                catch (Exception e) when (e is ArgumentException or NotSupportedException or IOException)
                { return CliOutput.Invalid(options.Json, command, "Invalid local export path."); }
            }
            else if (option == "--id") ids.Add(value);
            else if (offset is null && int.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out var parsed)) offset = parsed;
            else return CliOutput.Invalid(options.Json, command, "Offset must be a nonnegative integer specified once.");
        }
        if (offset.HasValue && action is "sync" or "import" or "remove")
            return CliOutput.Invalid(options.Json, command, "Offset applies to list, preview and quota.");
        var request = new CodexAccountsRequest(action, files.ToArray(), ids.ToArray(), all, offset ?? 0);
        try
        {
            CodexAccountsCommands.Validate(request);
            if (options.Profile == "headless")
            {
                var store = new AppSettingsStore();
                var snapshot = action == "quota" ? store.LoadCache(DateTimeOffset.UtcNow) : null;
                var result = CodexAccountsCommands.Execute(store.DataDirectory, request, snapshot);
                return CliOutput.Result(options.Json, command, JsonSerializer.SerializeToElement(result, ApiJsonContext.Default.CodexAccountsResult));
            }
            var payload = JsonSerializer.SerializeToElement(request, ApiJsonContext.Default.CodexAccountsRequest);
            if (JsonSerializer.SerializeToUtf8Bytes(Request("codex.accounts.manage", payload), ApiJsonContext.Default.ApiRequestEnvelope).Length
                > ZgsHostApi.MaximumFrameBytes)
                return CliOutput.Invalid(options.Json, command, "Too many file paths for one desktop request. Split the batch.");
            return await UnaryAsync(command, "codex.accounts.manage", payload, options);
        }
        catch (CodexAccountsException e)
        {
            CliOutput.Write(options.Json, command, null, new(e.Code, e.Message));
            return AccountArgumentError(e.Code) ? 2 : 4;
        }
    }

    private static bool AccountArgumentError(string code) => code is "invalid_arguments" or "account_not_found" or "no_importable_accounts" or "ambiguous_account";

    private static Task<int> CodexTiersAsync(string[] args, CliArguments options)
    {
        const string command = "codex-accounts tiers";
        string[]? tiers = null;
        if (args.Length != 1)
        {
            if (args.Length != 3 || args[1] != "--set") return Task.FromResult(CliOutput.Invalid(options.Json, command, "Use tiers --set <comma-separated tiers|all|none>."));
            tiers = args[2].ToLowerInvariant() switch
            {
                "all" => CodexDockTierFilter.All.ToArray(), "none" => [],
                var text => text.Split(',', StringSplitOptions.TrimEntries),
            };
            if (CodexDockTierFilter.Normalize(tiers).Length != tiers.Length)
                return Task.FromResult(CliOutput.Invalid(options.Json, command, "Unknown or repeated Codex tier."));
        }
        var payload = JsonSerializer.SerializeToElement(new DockAccountDisplayRequest(tiers), ApiJsonContext.Default.DockAccountDisplayRequest);
        return UnaryAsync(command, "ui.dock.accountDisplay", payload, options);
    }
}
