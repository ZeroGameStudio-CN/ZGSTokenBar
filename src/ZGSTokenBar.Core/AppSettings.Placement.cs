using System.ComponentModel;
using System.Diagnostics;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using System.Text.RegularExpressions;

namespace ZGSTokenBar.Core;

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
