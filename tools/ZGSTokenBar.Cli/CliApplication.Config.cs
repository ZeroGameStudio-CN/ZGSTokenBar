using System.Globalization;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.Host;

namespace ZGSTokenBar.Cli;

internal static partial class CliApplication
{
    private const string ConfigPrefsUsage =
        "config prefs [--period today|week|30d|all] [--grain daily|weekly] [--provider <id|all>] " +
        "[--provider-order <ids|clear>] [--usage-board-theme light|dark] " +
        "[--usage-board-collapsed-ledgers <ids|none>] [--router-scope today|all] " +
        "[--refresh-minutes <1..60>] [--locale zh-CN|en] [--palette midnight|graphite|navy|plum] " +
        "[--ring-mode 7d|auto|5h] [--antigravity-group <name|auto>] " +
        "[--open-at-login true|false] [--alerts true|false] [--animations true|false] [--embed-taskbar true|false]";

    private static async Task<int> ConfigCommandAsync(string[] commandArgs, CliArguments options)
    {
        var subcommand = Subcommand(commandArgs, "help");
        return subcommand switch
        {
            "help" or "--help" or "-h" or "h" or "?" => PrintConfigHelp(options.Json),
            "prefs" or "preferences" => await ConfigPrefsCommandAsync(commandArgs[1..], options),
            "migration" => ConfigMigrationCommand(commandArgs[1..], options),
            _ => CliOutput.Unknown($"config {subcommand}", options.Json),
        };
    }

    private static int PrintConfigHelp(bool asJson)
    {
        string[] lines =
        [
            "config prefs                                 Read persisted UI and behavior preferences",
            ConfigPrefsUsage,
            "config migration status|restore-v1 --yes     Inspect or restore schema v1 backup",
        ];
        return CliOutput.Result(
            asJson,
            "config help",
            JsonSerializer.SerializeToElement(new CliHelp("ZGSTokenBar Config", lines), CliJsonContext.Default.CliHelp),
            string.Join(Environment.NewLine, lines));
    }

    private static int ConfigMigrationCommand(string[] commandArgs, CliArguments options)
    {
        var nested = commandArgs.Length > 0 ? commandArgs[0].ToLowerInvariant() : "status";
        var store = new AppSettingsStore();
        var migration = new SettingsMigrationManager(store.DataDirectory);
        return nested switch
        {
            "status" => CliOutput.Result(
                options.Json,
                "config migration status",
                JsonSerializer.SerializeToElement(
                    migration.Status(),
                    CliJsonContext.Default.MigrationStatus)),
            "restore-v1" when commandArgs.Contains("--yes", StringComparer.OrdinalIgnoreCase) =>
                RestoreV1(options.Json, migration),
            "restore-v1" => CliOutput.Invalid(
                options.Json,
                "config migration restore-v1",
                "restore-v1 requires --yes."),
            _ => CliOutput.Unknown($"config migration {nested}", options.Json),
        };
    }

    private static async Task<int> ConfigPrefsCommandAsync(string[] args, CliArguments options)
    {
        const string command = "config prefs";
        if (args is ["help" or "--help" or "-h"])
        {
            return PrintConfigHelp(options.Json);
        }

        var store = new AppSettingsStore();
        if (!store.TryLoad(out var settings))
        {
            CliOutput.Write(options.Json, command, null,
                new("settings_unavailable", "Stored configuration is currently unreadable or write-protected.", true));
            return 4;
        }

        var mutated = false;
        for (var i = 0; i < args.Length; i++)
        {
            var flag = args[i].ToLowerInvariant();
            if (!flag.StartsWith("--", StringComparison.Ordinal))
                return CliOutput.Invalid(options.Json, command, $"Unexpected argument '{args[i]}'. Use {ConfigPrefsUsage}.");
            if (i + 1 >= args.Length)
                return CliOutput.Invalid(options.Json, command, $"{flag} requires a value.");
            var value = args[++i];
            switch (flag)
            {
                case "--period":
                    if (!UsagePopoverPreferences.TryParseBreakdownPeriod(value, out var period))
                        return CliOutput.Invalid(options.Json, command, "--period must be today, week, 30d, or all.");
                    settings.UsageBreakdownPeriod = UsagePopoverPreferences.ToName(period);
                    mutated = true;
                    break;
                case "--grain":
                    if (!UsagePopoverPreferences.TryParseActivityGrain(value, out var grain))
                        return CliOutput.Invalid(options.Json, command, "--grain must be daily or weekly.");
                    settings.UsageActivityGrain = UsagePopoverPreferences.ToName(grain);
                    mutated = true;
                    break;
                case "--provider":
                    if (string.Equals(value.Trim(), "all", StringComparison.OrdinalIgnoreCase)
                        || string.Equals(value.Trim(), "none", StringComparison.OrdinalIgnoreCase))
                    {
                        settings.UsageSelectedProvider = string.Empty;
                    }
                    else
                    {
                        var normalizedProvider = UsagePopoverPreferences.NormalizeSelectedProvider(value);
                        if (normalizedProvider.Length == 0)
                            return CliOutput.Invalid(options.Json, command, "--provider must be a valid provider ID or all.");
                        settings.UsageSelectedProvider = normalizedProvider;
                    }
                    mutated = true;
                    break;
                case "--provider-order":
                    settings.UsageProviderOrder = string.Equals(value.Trim(), "clear", StringComparison.OrdinalIgnoreCase)
                        ? []
                        : AppSettings.CopyUsageProviderOrder(value.Split(',', StringSplitOptions.TrimEntries | StringSplitOptions.RemoveEmptyEntries));
                    mutated = true;
                    break;
                case "--usage-board-theme":
                    if (string.Equals(value, "light", StringComparison.OrdinalIgnoreCase))
                        settings.UsageBoardLightTheme = true;
                    else if (string.Equals(value, "dark", StringComparison.OrdinalIgnoreCase))
                        settings.UsageBoardLightTheme = false;
                    else
                        return CliOutput.Invalid(options.Json, command, "--usage-board-theme must be light or dark.");
                    mutated = true;
                    break;
                case "--usage-board-collapsed-ledgers":
                    settings.UsageBoardCollapsedLedgers = string.Equals(value.Trim(), "none", StringComparison.OrdinalIgnoreCase)
                        ? []
                        : UsagePopoverPreferences.CopyCollapsedLedgers(value.Split(',', StringSplitOptions.TrimEntries | StringSplitOptions.RemoveEmptyEntries));
                    mutated = true;
                    break;
                case "--router-scope":
                    if (!UsagePopoverPreferences.TryParseRouterHistoryScope(value, out var routerScope))
                        return CliOutput.Invalid(options.Json, command, "--router-scope must be today or all.");
                    settings.RouterHistoryScope = routerScope;
                    mutated = true;
                    break;
                case "--refresh-minutes":
                    if (!int.TryParse(value, NumberStyles.Integer, CultureInfo.InvariantCulture, out var minutes)
                        || minutes is < 1 or > 60)
                        return CliOutput.Invalid(options.Json, command, "--refresh-minutes must be an integer between 1 and 60.");
                    settings.RefreshMinutes = minutes;
                    mutated = true;
                    break;
                case "--locale":
                    if (!string.Equals(value, "zh-CN", StringComparison.OrdinalIgnoreCase)
                        && !string.Equals(value, "en", StringComparison.OrdinalIgnoreCase))
                        return CliOutput.Invalid(options.Json, command, "--locale must be zh-CN or en.");
                    settings.Locale = string.Equals(value, "en", StringComparison.OrdinalIgnoreCase) ? "en" : "zh-CN";
                    mutated = true;
                    break;
                case "--palette":
                    var palette = value.Trim().ToLowerInvariant();
                    if (palette is not ("midnight" or "graphite" or "navy" or "plum"))
                        return CliOutput.Invalid(options.Json, command, "--palette must be midnight, graphite, navy, or plum.");
                    settings.BackgroundPalette = palette;
                    mutated = true;
                    break;
                case "--ring-mode":
                    var ringMode = value.Trim().ToLowerInvariant();
                    if (ringMode is not ("7d" or "auto" or "5h"))
                        return CliOutput.Invalid(options.Json, command, "--ring-mode must be 7d, auto, or 5h.");
                    settings.DockRingWindowMode = ringMode;
                    mutated = true;
                    break;
                case "--antigravity-group":
                    if (string.IsNullOrWhiteSpace(value))
                        return CliOutput.Invalid(options.Json, command, "--antigravity-group cannot be empty.");
                    settings.AntigravityPrimaryGroup = value.Trim();
                    mutated = true;
                    break;
                case "--open-at-login":
                    if (!TryParseBoolFlag(value, out var openAtLogin))
                        return CliOutput.Invalid(options.Json, command, "--open-at-login must be true or false.");
                    settings.OpenAtLogin = openAtLogin;
                    mutated = true;
                    break;
                case "--alerts":
                    if (!TryParseBoolFlag(value, out var alerts))
                        return CliOutput.Invalid(options.Json, command, "--alerts must be true or false.");
                    settings.EnableAlerts = alerts;
                    mutated = true;
                    break;
                case "--animations":
                    if (!TryParseBoolFlag(value, out var animations))
                        return CliOutput.Invalid(options.Json, command, "--animations must be true or false.");
                    settings.EnableAnimations = animations;
                    mutated = true;
                    break;
                case "--embed-taskbar":
                    if (!TryParseBoolFlag(value, out var embed))
                        return CliOutput.Invalid(options.Json, command, "--embed-taskbar must be true or false.");
                    settings.EmbedInTaskbar = embed;
                    mutated = true;
                    break;
                default:
                    return CliOutput.Invalid(options.Json, command, $"Unknown option '{flag}'. Use {ConfigPrefsUsage}.");
            }
        }

        if (mutated)
        {
            try
            {
                store.Save(settings);
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
            {
                CliOutput.Write(options.Json, command, null,
                    new("settings_write_failed", "Configuration could not be saved.", true));
                return 4;
            }

            if (options.Profile != "headless")
            {
                var syncError = await ReloadRunningAppSettingsAsync();
                if (syncError is not null)
                {
                    CliOutput.Write(options.Json, command, null, syncError);
                    return 3;
                }
            }
        }

        var snapshot = ToPreferencesSnapshot(settings);
        var text = $"period={snapshot.UsageBreakdownPeriod} grain={snapshot.UsageActivityGrain} " +
            $"provider={(snapshot.UsageSelectedProvider.Length == 0 ? "all" : snapshot.UsageSelectedProvider)} " +
            $"boardTheme={(snapshot.UsageBoardLightTheme ? "light" : "dark")} routerScope={snapshot.RouterHistoryScope} " +
            $"refresh={snapshot.RefreshMinutes}m locale={snapshot.Locale} ringMode={snapshot.DockRingWindowMode}";
        return CliOutput.Result(
            options.Json,
            command,
            JsonSerializer.SerializeToElement(snapshot, CliJsonContext.Default.CliPreferencesSnapshot),
            text);
    }

    private static bool TryParseBoolFlag(string value, out bool result)
    {
        if (string.Equals(value, "true", StringComparison.OrdinalIgnoreCase) || value == "1")
        {
            result = true;
            return true;
        }
        if (string.Equals(value, "false", StringComparison.OrdinalIgnoreCase) || value == "0")
        {
            result = false;
            return true;
        }
        result = false;
        return false;
    }

    private static CliPreferencesSnapshot ToPreferencesSnapshot(AppSettings settings) =>
        new(
            UsagePopoverPreferences.NormalizeBreakdownPeriod(settings.UsageBreakdownPeriod),
            UsagePopoverPreferences.NormalizeActivityGrain(settings.UsageActivityGrain),
            UsagePopoverPreferences.NormalizeSelectedProvider(settings.UsageSelectedProvider),
            AppSettings.CopyUsageProviderOrder(settings.UsageProviderOrder),
            settings.UsageBoardLightTheme,
            UsagePopoverPreferences.CopyCollapsedLedgers(settings.UsageBoardCollapsedLedgers),
            UsagePopoverPreferences.NormalizeRouterHistoryScope(settings.RouterHistoryScope),
            settings.RefreshMinutes,
            settings.Locale,
            AppSettings.NormalizeBackgroundPalette(settings.BackgroundPalette),
            DockRingWindowPolicy.NormalizeMode(settings.DockRingWindowMode),
            AppSettings.CopyDockRingProviderWindowModes(settings.DockRingProviderWindowModes),
            settings.AntigravityPrimaryGroup,
            settings.OpenAtLogin,
            settings.EnableAlerts,
            settings.EnableAnimations,
            settings.EmbedInTaskbar,
            AppSettings.CopyHiddenDockItems(settings.HiddenDockItems));
}
