using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Cli;

internal static partial class CliApplication
{
    private static async Task<int> CockpitAccountsCommandAsync(string[] args, CliArguments options)
    {
        var action = args.Length == 0 ? "help" : args[0].ToLowerInvariant();
        var command = "cockpit-accounts " + (action is "--help" or "-h" ? "help" : action);
        if (action is "help" or "--help" or "-h")
        {
            if (args.Length > 1)
                return CliOutput.Invalid(options.Json, command, "Unexpected help arguments.");
            string[] commands = ["cockpit-accounts sync", "cockpit-accounts list [--platform <id>] [--offset <n>]"];
            return CliOutput.Result(options.Json, command,
                JsonSerializer.SerializeToElement(commands, CliJsonContext.Default.StringArray),
                string.Join(Environment.NewLine, commands) + Environment.NewLine +
                "Sync reads the local Cockpit account libraries and saved quota. List reads the last saved sync.");
        }

        if (action.StartsWith('-'))
            return CliOutput.Invalid(options.Json, "cockpit-accounts", "Unknown option. See cockpit-accounts help.");
        if (action is not ("sync" or "list")) return CliOutput.Unknown(command, options.Json);
        string? platform = null;
        int? offset = null;
        for (var index = 1; index < args.Length; index++)
        {
            var option = args[index];
            if (action != "list" || ++index >= args.Length)
                return CliOutput.Invalid(options.Json, command, "Options apply to list. See cockpit-accounts help.");
            if (option == "--platform" && platform is null)
                platform = args[index];
            else if (option == "--offset" && offset is null && int.TryParse(args[index], out var value) && value >= 0)
                offset = value;
            else
                return CliOutput.Invalid(options.Json, command, "Use --platform <id> or --offset <n> once.");
        }

        if (options.Profile != "headless")
        {
            var request = new CockpitAccountsRequest(action, platform, offset ?? 0);
            return await UnaryAsync(command, "cockpit.accounts.manage",
                JsonSerializer.SerializeToElement(request, ApiJsonContext.Default.CockpitAccountsRequest), options);
        }

        if (action == "sync")
        {
            CliOutput.Write(options.Json, command, null, new("command_requires_desktop", "Sync requires the running TokenBar desktop."));
            return 4;
        }

        try
        {
            var accounts = new CockpitAccountSync(new AppSettingsStore().DataDirectory);
            return CliOutput.Result(options.Json, command,
                JsonSerializer.SerializeToElement(accounts.List(platform, offset ?? 0), ApiJsonContext.Default.CockpitAccountsResult));
        }
        catch (CockpitAccountsException error)
        {
            return CliOutput.Invalid(options.Json, command, error.Message);
        }
    }
}
