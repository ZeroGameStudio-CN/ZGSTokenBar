using System.ComponentModel;
using System.Diagnostics;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using System.Text.RegularExpressions;

namespace ZGSTokenBar.Core;

public sealed class AppSettings
{
    public const int CurrentSchemaVersion = 2;
    internal const int TransitionalProvenanceSchemaVersion = 3;
    public const string DefaultBackgroundPalette = "midnight";
    public const int CurrentPlacementSchemaVersion = 1;
    public const int MaximumPlacementProfiles = 32;

    public int SchemaVersion { get; set; } = CurrentSchemaVersion;
    public Dictionary<string, bool> PluginEnabled { get; set; } = new(StringComparer.Ordinal);
    public string[] PluginEnablementDecisions { get; set; } = [];
    public string[] AutoEnabledPlugins { get; set; } = [];
    public string[] EnabledProviders { get; set; } = [];
    public int RefreshMinutes { get; set; } = 5;
    public bool AutoRefreshClaudeOAuth { get; set; } = true;
    public bool OpenAtLogin { get; set; }
    public bool EnableAlerts { get; set; } = true;
    public bool UseTaskbarRings { get; set; }
    public int GlassDockMaxRings { get; set; } = GlassDockLayout.MaxVisibleRings;
    public bool TaskbarDocked { get; set; } = true;
    public bool EnableAnimations { get; set; } = true;
    /// <summary>Experimental: host the docked bar inside the Windows taskbar (falls back to the overlay).</summary>
    public bool EmbedInTaskbar { get; set; }
    public bool EnableAiGatewayBalance { get; set; }
    public bool EnableSub2ApiPool { get; set; }
    public bool MiniProviderAreaCollapsed { get; set; }
    public Dictionary<string, MiniAreaLayout> MiniAreaLayouts { get; set; } = new(StringComparer.Ordinal);
    public string[] MiniAreaOrder { get; set; } = [];
    public string[] DockBlockOrder { get; set; } = [];
    /// <summary>Custom display order of provider tabs in the conversation/usage popover ("All" is always first).</summary>
    public string[] UsageProviderOrder { get; set; } = [];
    /// <summary>Persisted Token breakdown period in the usage popover: "today", "week" (default), "30d", or "all".</summary>
    public string UsageBreakdownPeriod { get; set; } = UsagePopoverPreferences.DefaultBreakdownPeriod;
    /// <summary>Persisted Token activity heatmap grain in the usage popover: "daily" (default) or "weekly".</summary>
    public string UsageActivityGrain { get; set; } = UsagePopoverPreferences.DefaultActivityGrain;
    /// <summary>Persisted selected provider scope tab in the usage popover (empty = All).</summary>
    public string UsageSelectedProvider { get; set; } = string.Empty;
    /// <summary>Persisted light/dark theme toggle for the multi-tool usage board popup.</summary>
    public bool UsageBoardLightTheme { get; set; }
    /// <summary>Persisted provider IDs whose usage ledger section is collapsed in the usage board popup.</summary>
    public string[] UsageBoardCollapsedLedgers { get; set; } = [];
    /// <summary>Persisted Router monitor history scope: "today" (default) or "all".</summary>
    public string RouterHistoryScope { get; set; } = UsagePopoverPreferences.DefaultRouterHistoryScope;
    /// <summary>Bar rings the user hid from the dock (provider id or Codex/Claude card key).</summary>
    public string[] HiddenDockItems { get; set; } = [];
    /// <summary>Codex tiers allowed in the dock and overflow. Usage and logs remain unfiltered.</summary>
    public string[] CodexDockVisibleTiers { get; set; } = CodexDockTierFilter.All.ToArray();
    public string[] AntigravityDockVisibleTiers { get; set; } = AntigravityDockTierFilter.All.ToArray();
    /// <summary>Whether the overflow (+N) part of the dock is expanded; persisted across restarts.</summary>
    public bool GlassDockExpanded { get; set; }
    // Legacy read-only migration fields from the per-card collapse prototypes.
    // (The retired "codexMiniDisplayMode" key is simply ignored on load and dropped on the next save.)
    public bool AiGatewayMiniCollapsed { get; set; }
    public string[] CollapsedMiniGroups { get; set; } = [];
    public string BackgroundPalette { get; set; } = DefaultBackgroundPalette;
    /// <summary>Antigravity group the bar ring follows (matched case-insensitively in the group name); "auto" = most usable.</summary>
    public string AntigravityPrimaryGroup { get; set; } = AntigravityGroups.DefaultPrimary;
    /// <summary>Default quota window displayed on taskbar rings: "7d" (default), "auto" (tightest), or "5h".</summary>
    public string DockRingWindowMode { get; set; } = DockRingWindowPolicy.Default;
    /// <summary>Optional per-provider ring window overrides (providerId -> "auto" | "5h" | "7d").</summary>
    public Dictionary<string, string> DockRingProviderWindowModes { get; set; } = new(StringComparer.OrdinalIgnoreCase);
    public string Locale { get; set; } = "zh-CN";
    public int? WindowX { get; set; }
    public int? WindowY { get; set; }
    public double? TaskbarPosition { get; set; }
    public string? TaskbarMonitor { get; set; }
    public Dictionary<string, double> TaskbarPositions { get; set; } = new(StringComparer.OrdinalIgnoreCase);
    public int PlacementSchemaVersion { get; set; } = CurrentPlacementSchemaVersion;
    public PlacementMigrationSeed? PlacementMigrationSeed { get; set; }
    public Dictionary<string, WindowPlacementProfile> PlacementProfiles { get; set; } = new(StringComparer.Ordinal);

    public bool IsEnabled(ProviderKind provider) => provider == ProviderKind.AiGateway
        ? EnableAiGatewayBalance
        : EnabledProviders.Contains(
            provider == ProviderKind.Claude ? "claude" : "codex",
            StringComparer.OrdinalIgnoreCase);

    public bool IsPluginEnabled(string pluginId, bool fallback = false) =>
        PluginEnabled.TryGetValue(pluginId, out var enabled) ? enabled : fallback;

    public bool HasExplicitPluginEnablement(string pluginId) =>
        PluginEnablementDecisions.Contains(pluginId, StringComparer.Ordinal);

    public bool WasPluginAutoEnabled(string pluginId) =>
        AutoEnabledPlugins.Contains(pluginId, StringComparer.Ordinal);

    public void SetPluginEnabled(string pluginId, bool enabled, bool explicitChoice = true)
    {
        PluginEnabled[pluginId] = enabled;
        if (explicitChoice)
        {
            PluginEnablementDecisions = PluginEnablementDecisions
                .Append(pluginId)
                .Where(id => IsPluginId(id) && !RetiredPluginIds.Contains(id))
                .Distinct(StringComparer.Ordinal)
                .Order(StringComparer.Ordinal)
                .ToArray();
            AutoEnabledPlugins = AutoEnabledPlugins
                .Where(value => !string.Equals(value, pluginId, StringComparison.Ordinal))
                .ToArray();
        }
        switch (pluginId)
        {
            case "zgstokenbar.provider.claude":
                SetLegacyProvider("claude", enabled);
                break;
            case "zgstokenbar.provider.codex":
                SetLegacyProvider("codex", enabled);
                if (!enabled) PluginEnabled["zgstokenbar.usage.codex-local"] = false;
                break;
            case "zgstokenbar.usage.codex-local":
                break;
            case "zgstokenbar.provider.ai-gateway":
                EnableAiGatewayBalance = enabled;
                break;
            case "zgstokenbar.metrics.system":
                break;
        }
    }

    public void SetPluginAutoEnabled(string pluginId)
    {
        if (HasExplicitPluginEnablement(pluginId)) return;
        SetPluginEnabled(pluginId, true, explicitChoice: false);
        AutoEnabledPlugins = AutoEnabledPlugins
            .Append(pluginId)
            .Where(id => IsPluginId(id) && !RetiredPluginIds.Contains(id))
            .Distinct(StringComparer.Ordinal)
            .Order(StringComparer.Ordinal)
            .ToArray();
    }

    internal void CaptureLegacyPluginEnablementDecisions()
    {
        var known = new HashSet<string>(PluginEnabled.Keys, StringComparer.Ordinal)
        {
            "zgstokenbar.metrics.system",
            "zgstokenbar.provider.claude",
            "zgstokenbar.provider.codex",
            "zgstokenbar.usage.codex-local",
        };
        const string harnessProviderId = "zgstokenbar.provider.ai-gateway";
        if (EnableAiGatewayBalance
            || PluginEnabled.TryGetValue(harnessProviderId, out var legacyGatewayEnabled)
            && legacyGatewayEnabled)
        {
            known.Add(harnessProviderId);
        }
        else
        {
            // Legacy false was also the default for the retired key-based gateway.
            // Leave it undecided so the replacement Harness Provider can be discovered once.
            known.Remove(harnessProviderId);
        }
        PluginEnablementDecisions = known
            .Where(id => IsPluginId(id) && !RetiredPluginIds.Contains(id))
            .Order(StringComparer.Ordinal)
            .ToArray();
        AutoEnabledPlugins = [];
    }

    private void SetLegacyProvider(string provider, bool enabled)
    {
        var providers = EnabledProviders.ToHashSet(StringComparer.OrdinalIgnoreCase);
        if (enabled) providers.Add(provider);
        else providers.Remove(provider);
        EnabledProviders = providers.OrderBy(value => value, StringComparer.Ordinal).ToArray();
    }

    private static bool IsPluginId(string? value)
    {
        if (string.IsNullOrWhiteSpace(value) || value.Length > 128) return false;
        var previousSeparator = true;
        foreach (var character in value)
        {
            if (character is '.' or '-')
            {
                if (previousSeparator) return false;
                previousSeparator = true;
                continue;
            }
            if (!char.IsAsciiLetterOrDigit(character) || char.IsAsciiLetterUpper(character)) return false;
            previousSeparator = false;
        }
        return !previousSeparator;
    }

    /// <summary>Plugin ids of retired features (Radar station, Work intake); old settings may still list them.</summary>
    internal static readonly string[] RetiredPluginIds = ["zgstokenbar.intelligence.radar", "zgs.intelligence.radar", "zgstokenbar.monitor.intake"];

    private void DropRetiredPlugins()
    {
        PluginEnabled ??= new(StringComparer.Ordinal);
        foreach (var id in RetiredPluginIds) PluginEnabled.Remove(id);
        PluginEnablementDecisions = (PluginEnablementDecisions ?? []).Where(id => !RetiredPluginIds.Contains(id)).ToArray();
        AutoEnabledPlugins = (AutoEnabledPlugins ?? []).Where(id => !RetiredPluginIds.Contains(id)).ToArray();
    }

    public void Normalize()
    {
        CodexDockVisibleTiers = CodexDockTierFilter.Normalize(CodexDockVisibleTiers);
        AntigravityDockVisibleTiers = AntigravityDockTierFilter.Normalize(AntigravityDockVisibleTiers);
        SchemaVersion = CurrentSchemaVersion;
        DropRetiredPlugins();
        EnabledProviders = (EnabledProviders ?? [])
            .Where(value => !string.IsNullOrWhiteSpace(value))
            .Select(value => value.Trim().ToLowerInvariant())
            .Where(value => value is "claude" or "codex")
            .Distinct(StringComparer.Ordinal)
            .ToArray();
        PluginEnabled = (PluginEnabled ?? new Dictionary<string, bool>())
            .Where(entry => IsPluginId(entry.Key))
            .ToDictionary(entry => entry.Key, entry => entry.Value, StringComparer.Ordinal);
        PluginEnablementDecisions = (PluginEnablementDecisions ?? [])
            .Where(id => IsPluginId(id) && !RetiredPluginIds.Contains(id))
            .Distinct(StringComparer.Ordinal)
            .Order(StringComparer.Ordinal)
            .ToArray();
        var explicitDecisions = PluginEnablementDecisions.ToHashSet(StringComparer.Ordinal);
        AutoEnabledPlugins = (AutoEnabledPlugins ?? [])
            .Where(id => IsPluginId(id) && !RetiredPluginIds.Contains(id))
            .Where(value => !explicitDecisions.Contains(value))
            .Distinct(StringComparer.Ordinal)
            .Order(StringComparer.Ordinal)
            .ToArray();
        PluginEnabled["zgstokenbar.metrics.system"] =
            PluginEnabled.TryGetValue("zgstokenbar.metrics.system", out var systemMetrics)
                ? systemMetrics
                : true;
        PluginEnabled["zgstokenbar.provider.claude"] = EnabledProviders.Contains("claude", StringComparer.Ordinal);
        PluginEnabled["zgstokenbar.provider.codex"] = EnabledProviders.Contains("codex", StringComparer.Ordinal);
        PluginEnabled["zgstokenbar.usage.codex-local"] =
            PluginEnabled["zgstokenbar.provider.codex"]
            && (PluginEnabled.TryGetValue("zgstokenbar.usage.codex-local", out var localUsage)
                ? localUsage
                : true);
        PluginEnabled["zgstokenbar.provider.ai-gateway"] = EnableAiGatewayBalance;
        if (!PluginEnabled["zgstokenbar.provider.codex"])
        {
            EnableSub2ApiPool = false;
        }

        RefreshMinutes = Math.Clamp(RefreshMinutes, 1, 60);
        var miniAreaLayouts = new Dictionary<string, MiniAreaLayout>(StringComparer.Ordinal);
        foreach (var entry in MiniAreaLayouts ?? new Dictionary<string, MiniAreaLayout>())
        {
            if (!IsPluginId(entry.Key) || entry.Value is null || RetiredPluginIds.Contains(entry.Key)) continue;
            var normalized = entry.Value.Normalized(entry.Key);
            miniAreaLayouts[entry.Key] = normalized;
        }
        if (MiniProviderAreaCollapsed)
        {
            miniAreaLayouts[MiniAreaIds.Claude] = new(true, miniAreaLayouts.GetValueOrDefault(MiniAreaIds.Claude)?.Width);
            miniAreaLayouts[MiniAreaIds.Codex] = new(true, miniAreaLayouts.GetValueOrDefault(MiniAreaIds.Codex)?.Width);
            miniAreaLayouts[MiniAreaIds.AiGateway] = new(true, miniAreaLayouts.GetValueOrDefault(MiniAreaIds.AiGateway)?.Width);
        }
        if (AiGatewayMiniCollapsed)
        {
            miniAreaLayouts[MiniAreaIds.AiGateway] = new(true, miniAreaLayouts.GetValueOrDefault(MiniAreaIds.AiGateway)?.Width);
        }
        foreach (var legacyGroup in CollapsedMiniGroups ?? [])
        {
            var areaId = legacyGroup?.Trim().ToLowerInvariant() switch
            {
                { } value when value.StartsWith("claude:", StringComparison.Ordinal) => MiniAreaIds.Claude,
                { } value when value.StartsWith("codex:", StringComparison.Ordinal) => MiniAreaIds.Codex,
                _ => null,
            };
            if (areaId is null) continue;
            miniAreaLayouts[areaId] = new(true, miniAreaLayouts.GetValueOrDefault(areaId)?.Width);
        }
        MiniAreaLayouts = miniAreaLayouts;
        MiniAreaOrder = (MiniAreaOrder ?? [])
            .Where(value => !string.IsNullOrWhiteSpace(value))
            .Select(value => value.Trim())
            .Where(id => IsPluginId(id) && !RetiredPluginIds.Contains(id))
            .Distinct(StringComparer.Ordinal)
            .ToArray();
        DockBlockOrder = GlassDockBlockIds.Normalize(DockBlockOrder);
        UsageProviderOrder = CopyUsageProviderOrder(UsageProviderOrder);
        UsageBreakdownPeriod = UsagePopoverPreferences.NormalizeBreakdownPeriod(UsageBreakdownPeriod);
        UsageActivityGrain = UsagePopoverPreferences.NormalizeActivityGrain(UsageActivityGrain);
        UsageSelectedProvider = UsagePopoverPreferences.NormalizeSelectedProvider(UsageSelectedProvider);
        UsageBoardCollapsedLedgers = UsagePopoverPreferences.CopyCollapsedLedgers(UsageBoardCollapsedLedgers);
        RouterHistoryScope = UsagePopoverPreferences.NormalizeRouterHistoryScope(RouterHistoryScope);
        MiniProviderAreaCollapsed = false;
        AiGatewayMiniCollapsed = false;
        CollapsedMiniGroups = [];
        BackgroundPalette = NormalizeBackgroundPalette(BackgroundPalette);
        AntigravityPrimaryGroup = string.IsNullOrWhiteSpace(AntigravityPrimaryGroup)
            ? AntigravityGroups.DefaultPrimary
            : AntigravityPrimaryGroup.Trim();
        DockRingWindowMode = DockRingWindowPolicy.NormalizeMode(DockRingWindowMode);
        DockRingProviderWindowModes = DockRingWindowPolicy.NormalizeOverrides(DockRingProviderWindowModes);
        Locale = string.Equals(Locale?.Trim(), "en", StringComparison.OrdinalIgnoreCase)
            ? "en"
            : "zh-CN";
        if (TaskbarPosition is { } taskbarPosition)
        {
            TaskbarPosition = double.IsFinite(taskbarPosition)
                ? Math.Clamp(taskbarPosition, 0, 1)
                : null;
        }
        TaskbarMonitor = string.IsNullOrWhiteSpace(TaskbarMonitor)
            ? null
            : TaskbarMonitor.Trim();

        var taskbarPositions = new Dictionary<string, double>(StringComparer.OrdinalIgnoreCase);
        foreach (var entry in TaskbarPositions ?? new Dictionary<string, double>())
        {
            var monitor = entry.Key?.Trim();
            if (string.IsNullOrWhiteSpace(monitor) || !double.IsFinite(entry.Value)) continue;
            taskbarPositions[monitor] = Math.Clamp(entry.Value, 0, 1);
        }
        TaskbarPositions = taskbarPositions;

        PlacementSchemaVersion = CurrentPlacementSchemaVersion;
        PlacementMigrationSeed?.Normalize();
        var placementProfiles = new Dictionary<string, WindowPlacementProfile>(StringComparer.Ordinal);
        foreach (var entry in PlacementProfiles ?? new Dictionary<string, WindowPlacementProfile>())
        {
            var topologyKey = entry.Key?.Trim();
            if (!PlacementKey.IsTopology(topologyKey) || entry.Value is null) continue;
            entry.Value.Normalize();
            placementProfiles[topologyKey!] = entry.Value;
        }
        PlacementProfiles = placementProfiles;
        TrimPlacementProfiles();
    }

    public void TrimPlacementProfiles(string? keepTopologyKey = null)
    {
        if (PlacementProfiles.Count <= MaximumPlacementProfiles) return;
        var excess = PlacementProfiles.Count - MaximumPlacementProfiles;
        foreach (var key in PlacementProfiles.Keys.ToArray())
        {
            if (excess <= 0) break;
            if (keepTopologyKey is not null && string.Equals(key, keepTopologyKey, StringComparison.Ordinal)) continue;
            PlacementProfiles.Remove(key);
            excess--;
        }
    }

    public void CapturePlacementMigrationSeed()
    {
        PlacementMigrationSeed ??= new PlacementMigrationSeed
        {
            TaskbarDocked = TaskbarDocked,
            WindowX = WindowX,
            WindowY = WindowY,
            TaskbarPosition = TaskbarPosition,
            TaskbarMonitor = TaskbarMonitor,
            TaskbarPositions = CopyTaskbarPositions(TaskbarPositions),
        };
        PlacementSchemaVersion = CurrentPlacementSchemaVersion;
    }

    public void CopyPlacementStateFrom(AppSettings source)
    {
        PlacementSchemaVersion = CurrentPlacementSchemaVersion;
        PlacementMigrationSeed = source.PlacementMigrationSeed?.Copy();
        PlacementProfiles = CopyPlacementProfiles(source.PlacementProfiles);
        TaskbarDocked = source.TaskbarDocked;
        WindowX = source.WindowX;
        WindowY = source.WindowY;
        TaskbarPosition = source.TaskbarPosition;
        TaskbarMonitor = source.TaskbarMonitor;
        TaskbarPositions = CopyTaskbarPositions(source.TaskbarPositions);
    }

    public void CopyMiniAreaLayoutsFrom(AppSettings source)
    {
        MiniAreaLayouts = CopyMiniAreaLayouts(source.MiniAreaLayouts);
        MiniAreaOrder = CopyMiniAreaOrder(source.MiniAreaOrder);
        DockBlockOrder = GlassDockBlockIds.Normalize(source.DockBlockOrder);
    }

    public void CopyUsagePreferencesFrom(AppSettings source)
    {
        UsageProviderOrder = CopyUsageProviderOrder(source.UsageProviderOrder);
        UsageBreakdownPeriod = UsagePopoverPreferences.NormalizeBreakdownPeriod(source.UsageBreakdownPeriod);
        UsageActivityGrain = UsagePopoverPreferences.NormalizeActivityGrain(source.UsageActivityGrain);
        UsageSelectedProvider = UsagePopoverPreferences.NormalizeSelectedProvider(source.UsageSelectedProvider);
        UsageBoardLightTheme = source.UsageBoardLightTheme;
        UsageBoardCollapsedLedgers = UsagePopoverPreferences.CopyCollapsedLedgers(source.UsageBoardCollapsedLedgers);
        RouterHistoryScope = UsagePopoverPreferences.NormalizeRouterHistoryScope(source.RouterHistoryScope);
    }

    public static Dictionary<string, MiniAreaLayout> CopyMiniAreaLayouts(
        IReadOnlyDictionary<string, MiniAreaLayout>? source) =>
        (source ?? new Dictionary<string, MiniAreaLayout>())
            .Where(entry => entry.Value is not null)
            .ToDictionary(entry => entry.Key, entry => entry.Value with { }, StringComparer.Ordinal);

    public static string[] CopyHiddenDockItems(IEnumerable<string>? source) =>
        (source ?? [])
            .Where(value => !string.IsNullOrWhiteSpace(value))
            .Select(value => value.Trim())
            .Distinct(StringComparer.Ordinal)
            .Order(StringComparer.Ordinal)
            .ToArray();

    public static string[] CopyMiniAreaOrder(IEnumerable<string>? source) =>
        (source ?? [])
            .Where(value => !string.IsNullOrWhiteSpace(value))
            .Select(value => value.Trim())
            .Where(id => IsPluginId(id) && !RetiredPluginIds.Contains(id))
            .Distinct(StringComparer.Ordinal)
            .ToArray();

    public static string[] CopyUsageProviderOrder(IEnumerable<string>? source) =>
        (source ?? [])
            .Where(value => !string.IsNullOrWhiteSpace(value))
            .Select(value => value.Trim().ToLowerInvariant())
            .Where(IsUsageProviderId)
            .Distinct(StringComparer.Ordinal)
            .Take(16)
            .ToArray();

    private static bool IsUsageProviderId(string value)
    {
        if (value.Length is 0 or > 32) return false;
        foreach (var ch in value)
        {
            if (!(char.IsAsciiLetterLower(ch) || char.IsAsciiDigit(ch) || ch is '.' or '-' or '_'))
                return false;
        }
        return char.IsAsciiLetterLower(value[0]) || char.IsAsciiDigit(value[0]);
    }

    public static Dictionary<string, WindowPlacementProfile> CopyPlacementProfiles(
        IEnumerable<KeyValuePair<string, WindowPlacementProfile>>? profiles)
    {
        var copy = new Dictionary<string, WindowPlacementProfile>(StringComparer.Ordinal);
        if (profiles is null) return copy;
        foreach (var entry in profiles)
        {
            if (!PlacementKey.IsTopology(entry.Key) || entry.Value is null) continue;
            copy[entry.Key] = entry.Value.Copy();
        }
        return copy;
    }

    internal static Dictionary<string, double> CopyTaskbarPositions(
        IEnumerable<KeyValuePair<string, double>>? positions)
    {
        var copy = new Dictionary<string, double>(StringComparer.OrdinalIgnoreCase);
        if (positions is null) return copy;
        foreach (var entry in positions)
        {
            if (string.IsNullOrWhiteSpace(entry.Key) || !double.IsFinite(entry.Value)) continue;
            copy[entry.Key.Trim()] = Math.Clamp(entry.Value, 0, 1);
        }
        return copy;
    }

    public static Dictionary<string, string> CopyDockRingProviderWindowModes(
        IReadOnlyDictionary<string, string>? source) =>
        DockRingWindowPolicy.NormalizeOverrides(source);

    public static string NormalizeBackgroundPalette(string? value)
    {
        var normalized = value?.Trim().ToLowerInvariant();
        return normalized is "midnight" or "graphite" or "navy" or "plum"
            ? normalized
            : DefaultBackgroundPalette;
    }
}

public static class UsagePopoverPreferences
{
    public const string PeriodToday = "today";
    public const string PeriodWeek = "week";
    public const string PeriodThirtyDays = "30d";
    public const string PeriodAll = "all";
    public const string DefaultBreakdownPeriod = PeriodWeek;

    public const string GrainDaily = "daily";
    public const string GrainWeekly = "weekly";
    public const string DefaultActivityGrain = GrainDaily;

    public const string RouterScopeToday = "today";
    public const string RouterScopeAll = "all";
    public const string DefaultRouterHistoryScope = RouterScopeToday;

    public static string NormalizeBreakdownPeriod(string? value) =>
        TryParseBreakdownPeriod(value, out var period) ? ToName(period) : DefaultBreakdownPeriod;

    public static bool TryParseBreakdownPeriod(string? value, out TokenBreakdownPeriod period)
    {
        switch (value?.Trim().ToLowerInvariant())
        {
            case "today" or "day":
                period = TokenBreakdownPeriod.Today;
                return true;
            case "week" or "wk" or "7d":
                period = TokenBreakdownPeriod.Week;
                return true;
            case "30d" or "thirtydays" or "month":
                period = TokenBreakdownPeriod.ThirtyDays;
                return true;
            case "all" or "alltime" or "total":
                period = TokenBreakdownPeriod.AllTime;
                return true;
            default:
                period = TokenBreakdownPeriod.Week;
                return false;
        }
    }

    public static TokenBreakdownPeriod ParseBreakdownPeriodOrDefault(string? value) =>
        TryParseBreakdownPeriod(value, out var period) ? period : TokenBreakdownPeriod.Week;

    public static string ToName(TokenBreakdownPeriod period) => period switch
    {
        TokenBreakdownPeriod.Today => PeriodToday,
        TokenBreakdownPeriod.Week => PeriodWeek,
        TokenBreakdownPeriod.ThirtyDays => PeriodThirtyDays,
        TokenBreakdownPeriod.AllTime => PeriodAll,
        _ => DefaultBreakdownPeriod,
    };

    public static string NormalizeActivityGrain(string? value) =>
        TryParseActivityGrain(value, out var grain) ? ToName(grain) : DefaultActivityGrain;

    public static bool TryParseActivityGrain(string? value, out TokenActivityGrain grain)
    {
        switch (value?.Trim().ToLowerInvariant())
        {
            case "daily" or "day":
                grain = TokenActivityGrain.Daily;
                return true;
            case "weekly" or "week":
                grain = TokenActivityGrain.Weekly;
                return true;
            default:
                grain = TokenActivityGrain.Daily;
                return false;
        }
    }

    public static TokenActivityGrain ParseActivityGrainOrDefault(string? value) =>
        TryParseActivityGrain(value, out var grain) ? grain : TokenActivityGrain.Daily;

    public static string ToName(TokenActivityGrain grain) => grain switch
    {
        TokenActivityGrain.Weekly => GrainWeekly,
        _ => GrainDaily,
    };

    public static string NormalizeSelectedProvider(string? value)
    {
        if (string.IsNullOrWhiteSpace(value)) return string.Empty;
        var trimmed = value.Trim().ToLowerInvariant();
        if (trimmed == "all") return string.Empty;
        var normalized = ObservedOutputRate.NormalizeProviderId(trimmed);
        if (normalized.Length is 0 or > 32) return string.Empty;
        foreach (var ch in normalized)
        {
            if (!(char.IsAsciiLetterLower(ch) || char.IsAsciiDigit(ch) || ch is '.' or '-' or '_'))
                return string.Empty;
        }
        return char.IsAsciiLetterLower(normalized[0]) || char.IsAsciiDigit(normalized[0])
            ? normalized
            : string.Empty;
    }

    public static string[] CopyCollapsedLedgers(IEnumerable<string>? source) =>
        (source ?? [])
            .Where(value => !string.IsNullOrWhiteSpace(value))
            .Select(value => value.Trim())
            .Where(value => value.Length <= 64)
            .Distinct(StringComparer.Ordinal)
            .Order(StringComparer.Ordinal)
            .Take(32)
            .ToArray();

    public static string NormalizeRouterHistoryScope(string? value) =>
        TryParseRouterHistoryScope(value, out var scope) ? scope : DefaultRouterHistoryScope;

    public static bool TryParseRouterHistoryScope(string? value, out string normalized)
    {
        switch (value?.Trim().ToLowerInvariant())
        {
            case "today":
                normalized = RouterScopeToday;
                return true;
            case "all":
                normalized = RouterScopeAll;
                return true;
            default:
                normalized = DefaultRouterHistoryScope;
                return false;
        }
    }
}
