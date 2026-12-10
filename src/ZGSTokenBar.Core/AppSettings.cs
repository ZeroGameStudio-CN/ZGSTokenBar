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
                .Where(IsPluginId)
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
            .Where(IsPluginId)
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
            .Where(IsPluginId)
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

    /// <summary>Plugin ids of retired features (the Radar station); old settings may still list them.</summary>
    internal static readonly string[] RetiredPluginIds = ["zgstokenbar.intelligence.radar", "zgs.intelligence.radar"];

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
            .Where(IsPluginId)
            .Distinct(StringComparer.Ordinal)
            .Order(StringComparer.Ordinal)
            .ToArray();
        var explicitDecisions = PluginEnablementDecisions.ToHashSet(StringComparer.Ordinal);
        AutoEnabledPlugins = (AutoEnabledPlugins ?? [])
            .Where(IsPluginId)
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
            if (!IsPluginId(entry.Key) || entry.Value is null) continue;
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
            .Where(IsPluginId)
            .Distinct(StringComparer.Ordinal)
            .ToArray();
        DockBlockOrder = GlassDockBlockIds.Normalize(DockBlockOrder);
        UsageProviderOrder = CopyUsageProviderOrder(UsageProviderOrder);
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
            .Where(IsPluginId)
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

public sealed class PlacementMigrationSeed
{
    public bool TaskbarDocked { get; set; } = true;
    public int? WindowX { get; set; }
    public int? WindowY { get; set; }
    public double? TaskbarPosition { get; set; }
    public string? TaskbarMonitor { get; set; }
    public Dictionary<string, double> TaskbarPositions { get; set; } = new(StringComparer.OrdinalIgnoreCase);

    public PlacementMigrationSeed Copy() => new()
    {
        TaskbarDocked = TaskbarDocked,
        WindowX = WindowX,
        WindowY = WindowY,
        TaskbarPosition = TaskbarPosition,
        TaskbarMonitor = TaskbarMonitor,
        TaskbarPositions = AppSettings.CopyTaskbarPositions(TaskbarPositions),
    };

    internal void Normalize()
    {
        if (TaskbarPosition is { } position)
        {
            TaskbarPosition = double.IsFinite(position) ? Math.Clamp(position, 0, 1) : null;
        }
        TaskbarMonitor = string.IsNullOrWhiteSpace(TaskbarMonitor) ? null : TaskbarMonitor.Trim();
        TaskbarPositions = AppSettings.CopyTaskbarPositions(TaskbarPositions);
    }
}

public sealed class WindowPlacementProfile
{
    public bool IsDocked { get; set; } = true;
    public string? DockedMonitorKey { get; set; }
    public Dictionary<string, double> TaskbarPositions { get; set; } = new(StringComparer.Ordinal);
    public string? FloatingMonitorKey { get; set; }
    public double? FloatingX { get; set; }
    public double? FloatingY { get; set; }

    public WindowPlacementProfile Copy() => new()
    {
        IsDocked = IsDocked,
        DockedMonitorKey = DockedMonitorKey,
        TaskbarPositions = new Dictionary<string, double>(
            TaskbarPositions ?? new Dictionary<string, double>(),
            StringComparer.Ordinal),
        FloatingMonitorKey = FloatingMonitorKey,
        FloatingX = FloatingX,
        FloatingY = FloatingY,
    };

    internal void Normalize()
    {
        DockedMonitorKey = PlacementKey.IsMonitor(DockedMonitorKey?.Trim()) ? DockedMonitorKey!.Trim() : null;
        FloatingMonitorKey = PlacementKey.IsMonitor(FloatingMonitorKey?.Trim()) ? FloatingMonitorKey!.Trim() : null;
        FloatingX = NormalizeRatio(FloatingX);
        FloatingY = NormalizeRatio(FloatingY);

        var positions = new Dictionary<string, double>(StringComparer.Ordinal);
        foreach (var entry in TaskbarPositions ?? new Dictionary<string, double>())
        {
            var monitorKey = entry.Key?.Trim();
            if (!PlacementKey.IsMonitor(monitorKey) || !double.IsFinite(entry.Value)) continue;
            positions[monitorKey!] = Math.Clamp(entry.Value, 0, 1);
        }
        TaskbarPositions = positions;
    }

    private static double? NormalizeRatio(double? value) => value is { } ratio && double.IsFinite(ratio)
        ? Math.Clamp(ratio, 0, 1)
        : null;
}

public static class PlacementKey
{
    private const string MonitorPrefix = "monitor-v1:";
    private const string TopologyPrefix = "topology-v1:";

    public static bool IsMonitor(string? value) => IsHashKey(value, MonitorPrefix);
    public static bool IsTopology(string? value) => IsHashKey(value, TopologyPrefix);

    private static bool IsHashKey(string? value, string prefix)
    {
        if (value is null || value.Length != prefix.Length + 64 || !value.StartsWith(prefix, StringComparison.Ordinal))
        {
            return false;
        }
        return value.AsSpan(prefix.Length).ToString()
            .All(character => character is >= '0' and <= '9' or >= 'a' and <= 'f');
    }
}

internal sealed class WindowPlacementProfilesJsonConverter
    : JsonConverter<Dictionary<string, WindowPlacementProfile>>
{
    public override Dictionary<string, WindowPlacementProfile> Read(
        ref Utf8JsonReader reader,
        Type typeToConvert,
        JsonSerializerOptions options)
    {
        using var document = JsonDocument.ParseValue(ref reader);
        var profiles = new Dictionary<string, WindowPlacementProfile>(StringComparer.Ordinal);
        if (document.RootElement.ValueKind != JsonValueKind.Object) return profiles;

        foreach (var entry in document.RootElement.EnumerateObject())
        {
            try
            {
                var profile = entry.Value.Deserialize(
                    AppSettingsJsonContext.Default.WindowPlacementProfile);
                if (profile is not null) profiles[entry.Name] = profile;
            }
            catch (JsonException)
            {
                // One damaged topology must not invalidate unrelated settings or profiles.
            }
        }
        return profiles;
    }

    public override void Write(
        Utf8JsonWriter writer,
        Dictionary<string, WindowPlacementProfile> value,
        JsonSerializerOptions options)
    {
        writer.WriteStartObject();
        foreach (var entry in value)
        {
            writer.WritePropertyName(entry.Key);
            JsonSerializer.Serialize(
                writer,
                entry.Value,
                AppSettingsJsonContext.Default.WindowPlacementProfile);
        }
        writer.WriteEndObject();
    }
}

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    PropertyNameCaseInsensitive = true,
    WriteIndented = true)]
[JsonSerializable(typeof(AppSettings))]
[JsonSerializable(typeof(QuotaSnapshot))]
[JsonSerializable(typeof(WindowPlacementProfile))]
[JsonSerializable(typeof(CodexTokenUsageIndex))]
[JsonSerializable(typeof(string))]
internal partial class AppSettingsJsonContext : JsonSerializerContext;

public sealed class AppSettingsStore
{
    public const string DataDirectoryEnvironmentVariable = "ZGSTOKENBAR_DATA_DIRECTORY";
    private const int SettingsLoadAttempts = 3;
    private const int SettingsLoadRetryMilliseconds = 25;
    private readonly string? _legacySettingsPath;
    private readonly object _writeProtectionSync = new();
    private readonly HashSet<string> _writeProtectedPaths = new(StringComparer.OrdinalIgnoreCase);
    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
        PropertyNameCaseInsensitive = true,
        WriteIndented = true,
        Converters = { new WindowPlacementProfilesJsonConverter() },
    };
    private static readonly AppSettingsJsonContext SettingsJsonContext = new(
        new JsonSerializerOptions(JsonOptions));
    private static readonly AppSettingsJsonContext CompactLedgerJsonContext = new(
        new JsonSerializerOptions
        {
            PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
            PropertyNameCaseInsensitive = true,
            WriteIndented = false,
        });

    public AppSettingsStore(
        string? dataDirectory = null,
        string? legacySettingsPath = null)
    {
        var configuredDirectory = Environment.GetEnvironmentVariable(
            DataDirectoryEnvironmentVariable);
        if (dataDirectory is null
            && !string.IsNullOrWhiteSpace(configuredDirectory)
            && Path.IsPathFullyQualified(configuredDirectory))
        {
            dataDirectory = configuredDirectory;
        }
        var roamingDirectory = Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData);
        if (string.IsNullOrWhiteSpace(roamingDirectory))
        {
            roamingDirectory = Environment.GetEnvironmentVariable("APPDATA") ?? string.Empty;
        }
        DataDirectory = dataDirectory ?? Path.Combine(roamingDirectory, "ZGSTokenBar");
        _legacySettingsPath = legacySettingsPath;
    }

    public string DataDirectory { get; }

    public string SettingsPath => Path.Combine(DataDirectory, "settings.json");
    public string CachePath => Path.Combine(DataDirectory, "quota-cache.json");
    public string UsageBoardCachePath => Path.Combine(DataDirectory, "usage-board-cache.json");
    public string QuotaRateHistoryPath => Path.Combine(DataDirectory, "quota-rate-history.json");
    public string CodexTokenUsageIndexPath => Path.Combine(DataDirectory, "codex-token-usage-index.json");
    public string CodexConversationCheckpointDirectory => Path.Combine(DataDirectory, "conversation-checkpoints-v1");
    public string CodexQuotaTokenHistoryPath => Path.Combine(DataDirectory, "codex-quota-token-history.json");
    public string CodexPlanChangeHistoryPath => Path.Combine(DataDirectory, "codex-plan-change-history.json");

    public bool SettingsReadPending
    {
        get { lock (_writeProtectionSync) return _writeProtectedPaths.Contains(SettingsPath); }
    }

    public bool TryLoad(out AppSettings settings)
    {
        settings = Load();
        return !SettingsReadPending;
    }

    public AppSettings Load()
    {
        var loaded = TryLoadSettingsFile(SettingsPath, out var invalidContents);
        if (loaded is not null) return loaded;
        if (SettingsReadPending)
        {
            var pending = new AppSettings();
            pending.Normalize();
            return pending;
        }

        if (invalidContents is not null) PreserveCorruptSettings(invalidContents);
        if (File.Exists(SettingsPath + ".corrupt.bak"))
        {
            var recovered = TryLoadSettingsFile(SettingsPath + ".corrupt.bak", out _);
            if (recovered is not null) return recovered;
        }

        var legacy = ImportLegacySettings();
        var imported = legacy ?? new AppSettings();
        if (legacy is not null) imported.CapturePlacementMigrationSeed();
        imported.Normalize();
        return imported;
    }

    public void Save(AppSettings settings)
    {
        EnsureWritable(SettingsPath, "Settings must be reloaded before they can be saved.");
        settings.Normalize();
        Directory.CreateDirectory(DataDirectory);
        if (!CredentialSupport.AtomicWrite(
                SettingsPath,
                JsonSerializer.Serialize(settings, SettingsJsonContext.AppSettings)))
        {
            throw new IOException("Settings file is busy. Please retry.");
        }
    }

    public void SetAiGatewayBalanceEnabled(bool enabled)
    {
        JsonObject settings;
        string? expectedContents = null;
        if (File.Exists(SettingsPath))
        {
            try
            {
                var contents = File.ReadAllText(SettingsPath);
                expectedContents = contents;
                settings = JsonNode.Parse(contents) as JsonObject
                    ?? throw new JsonException("Settings root must be an object.");
            }
            catch (JsonException exception)
            {
                throw new IOException("Settings file is invalid. Please repair it before changing this setting.", exception);
            }
        }
        else
        {
            settings = new JsonObject();
        }

        settings["schemaVersion"] = AppSettings.CurrentSchemaVersion;
        settings["enableAiGatewayBalance"] = enabled;
        var pluginEnabled = settings["pluginEnabled"] as JsonObject ?? new JsonObject();
        pluginEnabled["zgstokenbar.provider.ai-gateway"] = enabled;
        settings["pluginEnabled"] = pluginEnabled;
        var decisions = settings["pluginEnablementDecisions"] as JsonArray ?? [];
        if (!decisions.Any(value => string.Equals(
                value?.GetValue<string>(),
                "zgstokenbar.provider.ai-gateway",
                StringComparison.Ordinal)))
        {
            decisions.Add(JsonSerializer.SerializeToNode(
                "zgstokenbar.provider.ai-gateway",
                SettingsJsonContext.String));
        }
        settings["pluginEnablementDecisions"] = decisions;
        if (!CredentialSupport.AtomicWrite(
                SettingsPath,
                settings.ToJsonString(new JsonSerializerOptions { WriteIndented = true }),
                expectedContents))
        {
            throw new IOException("Settings file is busy. Please retry.");
        }
    }

    public void SetSub2ApiPoolEnabled(bool enabled)
    {
        JsonObject settings;
        string? expectedContents = null;
        if (File.Exists(SettingsPath))
        {
            try
            {
                var contents = File.ReadAllText(SettingsPath);
                expectedContents = contents;
                settings = JsonNode.Parse(contents) as JsonObject
                    ?? throw new JsonException("Settings root must be an object.");
            }
            catch (JsonException exception)
            {
                throw new IOException("Settings file is invalid. Please repair it before changing this setting.", exception);
            }
        }
        else
        {
            settings = new JsonObject();
        }

        settings["schemaVersion"] = AppSettings.CurrentSchemaVersion;
        settings["enableSub2ApiPool"] = enabled;
        if (!CredentialSupport.AtomicWrite(
                SettingsPath,
                settings.ToJsonString(new JsonSerializerOptions { WriteIndented = true }),
                expectedContents))
        {
            throw new IOException("Settings file is busy. Please retry.");
        }
    }

    public bool IsAiGatewayBalanceEnabled()
    {
        try
        {
            if (!File.Exists(SettingsPath)) return false;
            var settings = JsonNode.Parse(File.ReadAllText(SettingsPath)) as JsonObject;
            return settings?["enableAiGatewayBalance"]?.GetValue<bool>() == true;
        }
        catch
        {
            return false;
        }
    }

    public bool IsSub2ApiPoolEnabled()
    {
        try
        {
            if (!File.Exists(SettingsPath)) return false;
            var settings = JsonNode.Parse(File.ReadAllText(SettingsPath)) as JsonObject;
            return settings?["enableSub2ApiPool"]?.GetValue<bool>() == true;
        }
        catch
        {
            return false;
        }
    }

    public QuotaSnapshot? LoadCache(DateTimeOffset now)
    {
        try
        {
            if (!File.Exists(CachePath)) return null;
            var snapshot = JsonSerializer.Deserialize(File.ReadAllText(CachePath), SettingsJsonContext.QuotaSnapshot);
            if (snapshot is null || snapshot.CapturedAt > now.AddMinutes(1) || now - snapshot.CapturedAt > TimeSpan.FromDays(7))
            {
                return null;
            }

            var freshCards = snapshot.Cards
                .Where(card => QuotaCoordinator.IsFresh(card.CapturedAt ?? snapshot.CapturedAt, now))
                .Select(card => NormalizeCachedCard(card, now))
                .ToArray();
            return snapshot with { Cards = freshCards };
        }
        catch
        {
            return null;
        }
    }

    public void SaveCache(QuotaSnapshot snapshot)
    {
        Directory.CreateDirectory(DataDirectory);
        if (!CredentialSupport.AtomicWrite(CachePath, JsonSerializer.Serialize(snapshot, JsonOptions)))
        {
            throw new IOException("Quota cache file is busy. Please retry.");
        }
    }

    public static string? HashUsageIdentity(string? value)
    {
        if (string.IsNullOrWhiteSpace(value)) return null;
        return Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(value.Trim().ToLowerInvariant())));
    }

    private sealed record UsageBoardCacheEnvelope(
        int SchemaVersion,
        DateTimeOffset CapturedAt,
        string? AntigravityAccountHash,
        IReadOnlyList<UsageProviderSnapshot> Providers);

    public UsageBoard? LoadUsageBoardCache(DateTimeOffset now, string? antigravityAccountHash = null)
    {
        try
        {
            if (!File.Exists(UsageBoardCachePath)) return null;
            var envelope = JsonSerializer.Deserialize<UsageBoardCacheEnvelope>(
                File.ReadAllText(UsageBoardCachePath), JsonOptions);
            if (envelope is null
                || envelope.SchemaVersion != 1
                || envelope.CapturedAt > now.AddMinutes(1)
                || now - envelope.CapturedAt > TimeSpan.FromHours(24)
                || envelope.Providers is null)
            {
                return null;
            }

            var providers = new List<UsageProviderSnapshot>();
            foreach (var provider in envelope.Providers)
            {
                if (ProviderCatalog.Find(provider.ProviderId) is not { Surface: UsageSurface.Mini } definition)
                    continue;
                if (provider.ProviderId == UsageProviderIds.Antigravity
                    && !string.Equals(envelope.AntigravityAccountHash, antigravityAccountHash, StringComparison.Ordinal))
                    continue;

                var cachedAccounts = (provider.Accounts ?? [])
                    .Where(account => IsCachedUsageAccountValid(account, envelope.CapturedAt, now))
                    .Select(account => account with { Freshness = UsageFreshness.Cached })
                    .ToArray();
                var normalized = UsageAccounts.Normalize(cachedAccounts);
                if (normalized.Count == 0) continue;
                providers.Add(new UsageProviderSnapshot(
                    definition.Id,
                    definition.DisplayName,
                    definition.Accent,
                    definition.Order,
                    normalized));
            }

            return providers.Count == 0 ? null : new UsageBoard(providers);
        }
        catch
        {
            return null;
        }
    }

    public void SaveUsageBoardCache(UsageBoard board, DateTimeOffset now, string? antigravityAccountHash = null)
    {
        var providers = new List<UsageProviderSnapshot>();
        foreach (var provider in board.Providers)
        {
            if (ProviderCatalog.Find(provider.ProviderId) is not { Surface: UsageSurface.Mini } definition)
                continue;
            var liveAccounts = provider.Accounts
                .Where(account => account.Freshness switch
                {
                    UsageFreshness.Current => HasUsableUsageData(account),
                    UsageFreshness.Cached => account.SampledAt is not null && IsCachedUsageAccountValid(account, now, now),
                    _ => false,
                })
                .ToArray();
            var normalized = UsageAccounts.Normalize(liveAccounts);
            if (normalized.Count == 0) continue;
            providers.Add(new UsageProviderSnapshot(
                definition.Id,
                definition.DisplayName,
                definition.Accent,
                definition.Order,
                normalized));
        }

        if (providers.Count == 0)
        {
            try
            {
                if (File.Exists(UsageBoardCachePath)) File.Delete(UsageBoardCachePath);
            }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException) { }
            return;
        }

        Directory.CreateDirectory(DataDirectory);
        var envelope = new UsageBoardCacheEnvelope(1, now, antigravityAccountHash, providers);
        if (!CredentialSupport.AtomicWrite(UsageBoardCachePath, JsonSerializer.Serialize(envelope, JsonOptions)))
        {
            throw new IOException("Usage board cache file is busy. Please retry.");
        }
    }

    private static bool IsCachedUsageAccountValid(
        UsageAccountSnapshot account,
        DateTimeOffset capturedAt,
        DateTimeOffset now)
    {
        if (account.Freshness is not (UsageFreshness.Current or UsageFreshness.Cached)) return false;
        if (!HasUsableUsageData(account)) return false;
        var sampledAt = account.SampledAt ?? capturedAt;
        return sampledAt <= now.AddMinutes(1) && now - sampledAt <= TimeSpan.FromHours(24);
    }

    private static bool HasUsableUsageData(UsageAccountSnapshot account) =>
        account.Windows.Any(window => window.UsedPercent is not null) || account.Credits is not null;

    private static QuotaCard NormalizeCachedCard(QuotaCard card, DateTimeOffset now)
    {
        var normalized = card;
        if (card.Balance is { } balance)
        {
            var status = AiGatewayBalancePolicy.EffectiveStatus(balance, now);
            if (status != balance.Status) normalized = normalized with { Balance = balance with { Status = status } };
        }
        if (normalized.Sub2ApiPool is { } pool)
        {
            var status = Sub2ApiPoolPolicy.EffectiveStatus(pool, now);
            if (status != pool.Status) normalized = normalized with { Sub2ApiPool = pool with { Status = status } };
        }
        if (normalized.Sub2ApiUsage is { } usage)
        {
            var status = Sub2ApiUsagePolicy.EffectiveStatus(usage, now);
            if (status != usage.Status) normalized = normalized with { Sub2ApiUsage = usage with { Status = status } };
        }
        if (normalized.Sub2ApiQuota is { } quota)
        {
            var status = Sub2ApiQuotaPolicy.EffectiveStatus(quota, now);
            if (status != quota.Status) normalized = normalized with { Sub2ApiQuota = quota with { Status = status } };
        }
        if (normalized.Sub2ApiAccountAvailability is { } availability)
        {
            var effective = Sub2ApiAccountAvailabilityPolicy.EffectiveAvailability(availability, now);
            if (effective != availability) normalized = normalized with { Sub2ApiAccountAvailability = effective };
        }
        return normalized;
    }

    public QuotaRateHistory LoadQuotaRateHistory(DateTimeOffset now)
    {
        try
        {
            var json = ReadTextWithRetry(QuotaRateHistoryPath);
            using var document = JsonDocument.Parse(json);
            var schemaVersion = document.RootElement.TryGetProperty("schemaVersion", out var schema)
                && schema.TryGetInt32(out var parsedSchema)
                    ? parsedSchema
                    : 1;
            if (schemaVersion is not (1 or QuotaRateHistory.CurrentSchemaVersion))
            {
                throw new JsonException("Unsupported quota rate history schema.");
            }

            var history = JsonSerializer.Deserialize<QuotaRateHistory>(
                json,
                JsonOptions);
            if (history is null)
            {
                throw new JsonException("Invalid quota rate history.");
            }

            var result = new QuotaPaceTracker(history).Export(now);
            ClearWriteProtection(QuotaRateHistoryPath);
            return result;
        }
        catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
        {
            ClearWriteProtection(QuotaRateHistoryPath);
            return new QuotaRateHistory();
        }
        catch (IOException)
        {
            ProtectWritePath(QuotaRateHistoryPath);
            return new QuotaRateHistory();
        }
        catch (UnauthorizedAccessException)
        {
            ProtectWritePath(QuotaRateHistoryPath);
            return new QuotaRateHistory();
        }
        catch (Exception exception) when (exception is JsonException or InvalidOperationException)
        {
            PreserveCorruptFile(QuotaRateHistoryPath);
            return new QuotaRateHistory();
        }
    }

    public void SaveQuotaRateHistory(QuotaRateHistory history)
    {
        EnsureWritable(QuotaRateHistoryPath, "Quota rate history file is busy. Please retry.");
        Directory.CreateDirectory(DataDirectory);
        history.SchemaVersion = QuotaRateHistory.CurrentSchemaVersion;
        using var writeLock = CredentialSupport.AcquireWriteLockFor(QuotaRateHistoryPath)
            ?? throw new IOException("Quota rate history file is busy. Please retry.");
        CredentialSupport.AtomicWriteLockedStream(
            QuotaRateHistoryPath,
            stream => JsonSerializer.Serialize(stream, history, JsonOptions));
    }

    private static readonly Regex OrphanedTempFilePattern = new(
        @"^\..+\.(\d+)\.[0-9a-fA-F]{32}\.tmp$",
        RegexOptions.Compiled);

    /// <summary>
    /// Removes stale temp files left behind in <see cref="DataDirectory"/> by dead processes from
    /// earlier crashed atomic writes. Active-PID files and normal state/backup files are untouched.
    /// </summary>
    public int CleanupOrphanedTempFiles(TimeSpan? minimumAge = null)
    {
        if (!Directory.Exists(DataDirectory)) return 0;
        var cutoffUtc = DateTime.UtcNow - (minimumAge ?? TimeSpan.FromHours(24));
        var deleted = 0;
        IEnumerable<string> candidates;
        try
        {
            candidates = Directory.EnumerateFiles(DataDirectory, ".*.tmp", SearchOption.TopDirectoryOnly);
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            return 0;
        }

        foreach (var path in candidates)
        {
            var match = OrphanedTempFilePattern.Match(Path.GetFileName(path));
            if (!match.Success || !int.TryParse(match.Groups[1].Value, out var pid) || pid <= 0) continue;
            try
            {
                var info = new FileInfo(path);
                if (!info.Exists
                    || (info.Attributes & FileAttributes.ReparsePoint) != 0
                    || info.LastWriteTimeUtc > cutoffUtc
                    || IsProcessAlive(pid))
                {
                    continue;
                }

                info.Delete();
                deleted++;
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
            {
            }
        }
        return deleted;
    }

    private static bool IsProcessAlive(int pid)
    {
        try
        {
            using var process = Process.GetProcessById(pid);
            return !process.HasExited;
        }
        catch (ArgumentException)
        {
            return false;
        }
        catch (InvalidOperationException)
        {
            return false;
        }
        catch (Win32Exception)
        {
            return true;
        }
    }

    public bool TryLoadCodexTokenUsageIndex(out CodexTokenUsageIndex index)
    {
        index = LoadCodexTokenUsageIndex();
        lock (_writeProtectionSync) return !_writeProtectedPaths.Contains(CodexTokenUsageIndexPath);
    }

    public CodexTokenUsageIndex LoadCodexTokenUsageIndex()
    {
        try
        {
            var json = ReadTextWithRetry(CodexTokenUsageIndexPath);
            var index = ParseCodexTokenUsageIndex(json);
            ClearWriteProtection(CodexTokenUsageIndexPath);
            return index;
        }
        catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
        {
            ClearWriteProtection(CodexTokenUsageIndexPath);
            return new CodexTokenUsageIndex();
        }
        catch (IOException)
        {
            ProtectWritePath(CodexTokenUsageIndexPath);
            return new CodexTokenUsageIndex();
        }
        catch (UnauthorizedAccessException)
        {
            ProtectWritePath(CodexTokenUsageIndexPath);
            return new CodexTokenUsageIndex();
        }
        catch (Exception exception) when (exception is JsonException or InvalidOperationException)
        {
            PreserveCorruptFile(CodexTokenUsageIndexPath);
            return new CodexTokenUsageIndex();
        }
    }

    public void SaveCodexTokenUsageIndex(CodexTokenUsageIndex index)
    {
        EnsureWritable(CodexTokenUsageIndexPath, "Codex token usage index is busy. Please retry.");
        Directory.CreateDirectory(DataDirectory);
        index.SchemaVersion = CodexTokenUsageIndex.CurrentSchemaVersion;
        if (!CredentialSupport.AtomicWrite(
                CodexTokenUsageIndexPath,
                JsonSerializer.Serialize(index, CompactLedgerJsonContext.CodexTokenUsageIndex)))
        {
            throw new IOException("Codex token usage index is busy. Please retry.");
        }
    }

    // The ledger index is many MB and is read-modify-written on every quota refresh. The parsed
    // index this process last read or wrote is kept with the file's size and write time and is
    // reused while the file is untouched; any other writer changes the stamp and forces a re-read.
    private (long Length, long WriteTicks, CodexTokenUsageIndex Index)? _codexTokenUsageIndexCache;

    internal CodexTokenUsageReadResult UpdateCodexTokenUsageIndex(
        Func<CodexTokenUsageIndex, CodexTokenUsageReadResult> refresh)
    {
        var path = CodexTokenUsageIndexPath;
        using var writeLock = CredentialSupport.AcquireWriteLockFor(path)
            ?? throw new IOException("File is busy. Please retry.");
        var file = new FileInfo(path);
        var cached = _codexTokenUsageIndexCache;
        _codexTokenUsageIndexCache = null;
        CodexTokenUsageIndex current;
        if (file.Exists && cached is { } hit && hit.Length == file.Length && hit.WriteTicks == file.LastWriteTimeUtc.Ticks)
        {
            current = hit.Index;
        }
        else
        {
            FileStream? stream;
            try
            {
                stream = file.Exists
                    ? new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 64 * 1024, FileOptions.SequentialScan)
                    : null;
            }
            catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
            {
                stream = null;
            }
            try
            {
                using (stream)
                {
                    // Streamed parse: no whole-file byte[] on the large-object heap.
                    current = stream is null ? new() : ParseCodexTokenUsageIndex(stream);
                }
            }
            catch (Exception exception) when (exception is JsonException or InvalidOperationException)
            {
                throw new IOException("Token ledger must be recovered before it can be updated.", exception);
            }
        }
        ClearWriteProtection(path);
        var result = refresh(current);
        if (result.Changed)
        {
            CredentialSupport.AtomicWriteLockedStream(
                path,
                stream => JsonSerializer.Serialize(stream, result.Index, CompactLedgerJsonContext.CodexTokenUsageIndex));
            file.Refresh();
            if (file.Exists) _codexTokenUsageIndexCache = (file.Length, file.LastWriteTimeUtc.Ticks, result.Index);
        }
        else if (file.Exists)
        {
            file.Refresh();
            if (file.Exists) _codexTokenUsageIndexCache = (file.Length, file.LastWriteTimeUtc.Ticks, current);
        }
        return result;
    }

    private static CodexTokenUsageIndex ParseCodexTokenUsageIndex(Stream utf8)
    {
        var index = JsonSerializer.Deserialize(utf8, SettingsJsonContext.CodexTokenUsageIndex)
            ?? throw new JsonException("Invalid Codex token usage index.");
        return ValidateCodexTokenUsageIndex(index);
    }


    private static CodexTokenUsageIndex ParseCodexTokenUsageIndex(string json)
    {
        var index = JsonSerializer.Deserialize(json, SettingsJsonContext.CodexTokenUsageIndex)
            ?? throw new JsonException("Invalid Codex token usage index.");
        return ValidateCodexTokenUsageIndex(index);
    }

    private static CodexTokenUsageIndex ValidateCodexTokenUsageIndex(CodexTokenUsageIndex index)
    {
        // Validate the deserialized header without building a second full DOM.
        // A missing legacy header still normalizes to the current in-memory schema.
        if (index.SchemaVersion is < 1 or > CodexTokenUsageIndex.CurrentSchemaVersion)
            throw new JsonException("Unsupported Codex token usage index schema.");
        if (index.HistoricalBaselineTokens is < 0
            || (index.HistoricalBaselineTokens is null) != (index.HistoricalBaselineAt is null))
            throw new JsonException("Invalid historical Token baseline.");
        index.Files ??= [];
        index.ConversationHistory ??= [];
        index.SchemaVersion = CodexTokenUsageIndex.CurrentSchemaVersion;
        return index;
    }

    public CodexQuotaTokenHistory LoadCodexQuotaTokenHistory()
    {
        try
        {
            var json = ReadTextWithRetry(CodexQuotaTokenHistoryPath);
            using var document = JsonDocument.Parse(json);
            var schemaVersion = document.RootElement.TryGetProperty("schemaVersion", out var schema)
                && schema.TryGetInt32(out var parsedSchema)
                    ? parsedSchema
                    : 1;
            if (schemaVersion != CodexQuotaTokenHistory.CurrentSchemaVersion)
            {
                throw new JsonException("Unsupported Codex quota token history schema.");
            }

            var history = JsonSerializer.Deserialize<CodexQuotaTokenHistory>(json, JsonOptions);
            if (!CodexQuotaTokenTracker.IsValidHistory(history))
            {
                throw new JsonException("Invalid Codex quota token history.");
            }

            ClearWriteProtection(CodexQuotaTokenHistoryPath);
            return history!;
        }
        catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
        {
            ClearWriteProtection(CodexQuotaTokenHistoryPath);
            return new CodexQuotaTokenHistory();
        }
        catch (IOException)
        {
            ProtectWritePath(CodexQuotaTokenHistoryPath);
            return new CodexQuotaTokenHistory();
        }
        catch (UnauthorizedAccessException)
        {
            ProtectWritePath(CodexQuotaTokenHistoryPath);
            return new CodexQuotaTokenHistory();
        }
        catch (Exception exception) when (exception is JsonException or InvalidOperationException)
        {
            PreserveCorruptFile(CodexQuotaTokenHistoryPath);
            return new CodexQuotaTokenHistory();
        }
    }

    public void SaveCodexQuotaTokenHistory(CodexQuotaTokenHistory history)
    {
        if (!CodexQuotaTokenTracker.IsValidHistory(history))
        {
            throw new ArgumentException("Invalid Codex quota token history.", nameof(history));
        }

        EnsureWritable(CodexQuotaTokenHistoryPath, "Codex quota token history is busy. Please retry.");
        Directory.CreateDirectory(DataDirectory);
        history.SchemaVersion = CodexQuotaTokenHistory.CurrentSchemaVersion;
        if (!CredentialSupport.AtomicWrite(
                CodexQuotaTokenHistoryPath,
                JsonSerializer.Serialize(history, JsonOptions)))
        {
            throw new IOException("Codex quota token history file is busy. Please retry.");
        }
    }

    public CodexPlanChangeHistoryDocument LoadCodexPlanChangeHistory()
    {
        try
        {
            var json = ReadTextWithRetry(CodexPlanChangeHistoryPath);
            using var document = JsonDocument.Parse(json);
            var schemaVersion = document.RootElement.TryGetProperty("schemaVersion", out var schema)
                && schema.TryGetInt32(out var parsedSchema)
                    ? parsedSchema
                    : 0;
            if (schemaVersion != CodexPlanChangeHistoryDocument.CurrentSchemaVersion)
                throw new JsonException("Unsupported Codex plan change history schema.");
            var history = JsonSerializer.Deserialize<CodexPlanChangeHistoryDocument>(json, JsonOptions)
                ?? throw new JsonException("Invalid Codex plan change history.");
            ClearWriteProtection(CodexPlanChangeHistoryPath);
            return history;
        }
        catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
        {
            ClearWriteProtection(CodexPlanChangeHistoryPath);
            return new CodexPlanChangeHistoryDocument();
        }
        catch (IOException)
        {
            ProtectWritePath(CodexPlanChangeHistoryPath);
            return new CodexPlanChangeHistoryDocument();
        }
        catch (UnauthorizedAccessException)
        {
            ProtectWritePath(CodexPlanChangeHistoryPath);
            return new CodexPlanChangeHistoryDocument();
        }
        catch (Exception exception) when (exception is JsonException or InvalidOperationException)
        {
            PreserveCorruptFile(CodexPlanChangeHistoryPath);
            return new CodexPlanChangeHistoryDocument();
        }
    }

    public void SaveCodexPlanChangeHistory(CodexPlanChangeHistoryDocument history)
    {
        ArgumentNullException.ThrowIfNull(history);
        EnsureWritable(CodexPlanChangeHistoryPath, "Codex plan change history is busy. Please retry.");
        Directory.CreateDirectory(DataDirectory);
        history.SchemaVersion = CodexPlanChangeHistoryDocument.CurrentSchemaVersion;
        var json = JsonSerializer.Serialize(history, JsonOptions);
        while (Encoding.UTF8.GetByteCount(json) > CodexPlanChangeHistory.MaximumFileBytes
            && CodexPlanChangeHistory.DropOldest(history))
        {
            json = JsonSerializer.Serialize(history, JsonOptions);
        }

        if (Encoding.UTF8.GetByteCount(json) > CodexPlanChangeHistory.MaximumFileBytes)
            throw new IOException("Codex plan change history exceeds its size limit.");
        if (!CredentialSupport.AtomicWrite(CodexPlanChangeHistoryPath, json))
            throw new IOException("Codex plan change history file is busy. Please retry.");
    }

    private static string ReadTextWithRetry(string path)
    {
        for (var attempt = 0; ; attempt++)
        {
            try
            {
                return File.ReadAllText(path);
            }
            catch (Exception exception) when (
                exception is IOException or UnauthorizedAccessException
                && exception is not FileNotFoundException and not DirectoryNotFoundException
                && attempt + 1 < SettingsLoadAttempts)
            {
                Thread.Sleep(SettingsLoadRetryMilliseconds);
            }
        }
    }

    private void ProtectWritePath(string path)
    {
        lock (_writeProtectionSync) _writeProtectedPaths.Add(path);
    }

    private void ClearWriteProtection(string path)
    {
        lock (_writeProtectionSync) _writeProtectedPaths.Remove(path);
    }

    private void EnsureWritable(string path, string message)
    {
        lock (_writeProtectionSync)
        {
            if (_writeProtectedPaths.Contains(path)) throw new IOException(message);
        }
    }

    private AppSettings? TryLoadSettingsFile(string path, out string? invalidContents)
    {
        invalidContents = null;
        for (var attempt = 0; attempt < SettingsLoadAttempts; attempt++)
        {
            string? json = null;
            try
            {
                json = File.ReadAllText(path);
                using var document = JsonDocument.Parse(json);
                var schemaVersion = document.RootElement.TryGetProperty("schemaVersion", out var schema)
                    && schema.TryGetInt32(out var parsedSchema)
                        ? parsedSchema
                        : 1;
                if (schemaVersion is not (1 or 2 or AppSettings.TransitionalProvenanceSchemaVersion))
                {
                    throw new JsonException("Unsupported settings schema.");
                }
                var hasLocale = document.RootElement.TryGetProperty("locale", out _);
                var hasTaskbarDocked = document.RootElement.TryGetProperty("taskbarDocked", out _);
                var hasLegacyTaskbarMode = document.RootElement.TryGetProperty("useTaskbarRings", out _);
                var hasPlacementSchema = document.RootElement.TryGetProperty("placementSchemaVersion", out _);
                var hasPluginEnablementProvenance =
                    document.RootElement.TryGetProperty("pluginEnablementDecisions", out _)
                    && document.RootElement.TryGetProperty("autoEnabledPlugins", out _);
                var needsMigration = schemaVersion != AppSettings.CurrentSchemaVersion
                    || !hasPluginEnablementProvenance;
                var loaded = JsonSerializer.Deserialize(json, SettingsJsonContext.AppSettings)
                    ?? new AppSettings();
                if (!hasLocale) loaded.Locale = "en";
                if (!hasTaskbarDocked && hasLegacyTaskbarMode)
                {
                    loaded.TaskbarDocked = loaded.UseTaskbarRings;
                }
                if (!hasPlacementSchema) loaded.CapturePlacementMigrationSeed();
                if (!hasPluginEnablementProvenance)
                {
                    loaded.CaptureLegacyPluginEnablementDecisions();
                }
                loaded.Normalize();
                ClearWriteProtection(path);
                if (needsMigration
                    && string.Equals(path, SettingsPath, StringComparison.OrdinalIgnoreCase))
                {
                    try
                    {
                        PreserveLegacySettings(json, schemaVersion);
                        Save(loaded);
                    }
                    catch (Exception exception) when (
                        exception is IOException or UnauthorizedAccessException)
                    {
                        // A valid older settings file remains usable when migration persistence
                        // is temporarily blocked; a later startup can retry the atomic write.
                    }
                }
                return loaded;
            }
            catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
            {
                ClearWriteProtection(path);
                return null;
            }
            catch (Exception) when (attempt + 1 < SettingsLoadAttempts)
            {
                Thread.Sleep(SettingsLoadRetryMilliseconds);
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
            {
                ProtectWritePath(path);
                return null;
            }
            catch (Exception)
            {
                ClearWriteProtection(path);
                invalidContents = json;
                return null;
            }
        }

        return null;
    }

    private void PreserveCorruptSettings(string contents)
    {
        try
        {
            var backupPath = SettingsPath + ".corrupt.bak";
            if (!File.Exists(backupPath)) File.WriteAllText(backupPath, contents);
        }
        catch
        {
            // Recovery is best-effort and must not prevent startup.
        }
    }

    private void PreserveLegacySettings(string contents, int schemaVersion)
    {
        var backupPath = SettingsPath + $".v{schemaVersion}.bak";
        if (File.Exists(backupPath)) return;
        Directory.CreateDirectory(DataDirectory);
        if (!CredentialSupport.AtomicWrite(backupPath, contents))
        {
            throw new IOException("Version 1 settings backup could not be written.");
        }
    }

    private static void PreserveCorruptFile(string path)
    {
        try
        {
            if (!File.Exists(path)) return;
            var backupPath = path + ".corrupt.bak";
            if (File.Exists(backupPath)) return;
            File.Copy(path, backupPath, false);
        }
        catch
        {
            // Recovery is best-effort and must not prevent startup.
        }
    }

    private AppSettings? ImportLegacySettings()
    {
        if (string.IsNullOrWhiteSpace(_legacySettingsPath) || !File.Exists(_legacySettingsPath)) return null;

        try
        {
            using var document = JsonDocument.Parse(File.ReadAllText(_legacySettingsPath));
            var root = document.RootElement;
            var settings = new AppSettings();
            if (root.TryGetProperty("enabledProviders", out var providers) && providers.ValueKind == JsonValueKind.Array)
            {
                settings.EnabledProviders = providers.EnumerateArray()
                    .Where(item => item.ValueKind == JsonValueKind.String)
                    .Select(item => item.GetString()!)
                    .ToArray();
            }

            if (root.TryGetProperty("autoRefreshClaudeOAuth", out var oauth) && oauth.ValueKind is JsonValueKind.True or JsonValueKind.False)
            {
                settings.AutoRefreshClaudeOAuth = oauth.GetBoolean();
            }

            if (root.TryGetProperty("openAtLogin", out var login) && login.ValueKind is JsonValueKind.True or JsonValueKind.False)
            {
                settings.OpenAtLogin = login.GetBoolean();
            }

            if (root.TryGetProperty("enableAlerts", out var alerts) && alerts.ValueKind is JsonValueKind.True or JsonValueKind.False)
            {
                settings.EnableAlerts = alerts.GetBoolean();
            }

            if (root.TryGetProperty("locale", out var locale) && locale.ValueKind == JsonValueKind.String)
            {
                settings.Locale = locale.GetString() ?? "zh-CN";
            }

            if (root.TryGetProperty("pinnedBarPosition", out var position) && position.ValueKind == JsonValueKind.Object)
            {
                if (position.TryGetProperty("x", out var x) && x.TryGetInt32(out var xValue)) settings.WindowX = xValue;
                if (position.TryGetProperty("y", out var y) && y.TryGetInt32(out var yValue)) settings.WindowY = yValue;
            }

            return settings;
        }
        catch
        {
            return null;
        }
    }
}
