using System.Text.Json;

namespace ZGSTokenBar.Plugin.Router;

public enum VerifySupportState
{
    Unknown,
    Legacy,
    Supported,
}

public enum VerifyObservationState
{
    Loading,
    Fresh,
    Delayed,
    Stale,
    Unavailable,
}

public enum VerifyFetchOutcome
{
    NotSupported,
    NotConfigured,
    Ok,
    TransientFailure,
}

public enum ProjectWorkspaceRole
{
    Workspace,
    Verify,
    Unknown,
}

public readonly record struct VerifyFreshnessEvaluation(
    VerifyObservationState State,
    double? EffectiveAgeSeconds,
    DateTimeOffset? ObservedAtUtc);

public sealed record VerifySlotIdentity(
    string SlotId,
    string DisplayLabel,
    string NormalizedProjectPath,
    string EditorMode,
    string RepoBranchKey);

/// <summary>Slot identity registry decoupled from visible UI cards so temporary failures never leak slots into the primary workspace.</summary>
public sealed class VerifySlotRegistry
{
    public static readonly VerifySlotRegistry Empty = new([]);

    private readonly Dictionary<string, VerifySlotIdentity> _byPath;
    private readonly Dictionary<string, VerifySlotIdentity> _bySlotId;

    public IReadOnlyList<VerifySlotIdentity> Slots { get; }
    public bool IsEmpty => Slots.Count == 0;

    private VerifySlotRegistry(IReadOnlyList<VerifySlotIdentity> slots)
    {
        Slots = slots;
        _byPath = new Dictionary<string, VerifySlotIdentity>(StringComparer.OrdinalIgnoreCase);
        _bySlotId = new Dictionary<string, VerifySlotIdentity>(StringComparer.OrdinalIgnoreCase);
        foreach (var slot in slots)
        {
            if (slot.SlotId.Length > 0) _bySlotId.TryAdd(slot.SlotId, slot);
            if (slot.NormalizedProjectPath.Length > 0) _byPath.TryAdd(slot.NormalizedProjectPath, slot);
        }
    }

    public static string NormalizePath(string? path) =>
        string.IsNullOrWhiteSpace(path)
            ? ""
            : path.Trim().Replace('\\', '/').TrimEnd('/');

    public static VerifySlotRegistry FromOverview(JsonElement? overview) =>
        Merge(Empty, overview, default);

    public static VerifySlotRegistry Merge(VerifySlotRegistry? previous, JsonElement? overview, JsonElement projects)
    {
        var bySlotId = new Dictionary<string, VerifySlotIdentity>(StringComparer.OrdinalIgnoreCase);

        // Only a structurally valid Verify overview (available == true + valid slots/body) may replace
        // the known slot topology; invalid/unavailable payloads (including available:false, slots:[]) keep previous.
        if (VerifyQueue.HasValidStructure(overview) && overview is { ValueKind: JsonValueKind.Object } root)
        {
            foreach (var row in RouterJson.Rows(root, "slots"))
            {
                var slotId = RouterJson.Text(row, "slotId").Trim();
                if (slotId.Length == 0) continue;
                var label = RouterJson.Text(row, "displayLabel").Trim();
                var path = NormalizePath(RouterJson.Text(row, "projectPath"));
                var mode = RouterJson.Text(row, "editorMode").Trim();
                var branch = RouterJson.Text(row, "repoBranchKey").Trim();
                bySlotId[slotId] = new(slotId, label, path, mode, branch);
            }
        }
        else if (previous is not null)
        {
            foreach (var slot in previous.Slots)
                bySlotId[slot.SlotId] = slot;
        }

        if (projects.ValueKind == JsonValueKind.Array)
        {
            foreach (var row in projects.EnumerateArray())
            {
                if (row.ValueKind != JsonValueKind.Object) continue;
                var explicitRole = RouterJson.Text(row, "workspaceRole");
                var explicitSlotId = RouterJson.Text(row, "verifySlotId").Trim();
                var isExplicitVerify = string.Equals(explicitRole, "verify", StringComparison.OrdinalIgnoreCase)
                    || explicitSlotId.Length > 0;
                if (!isExplicitVerify) continue;

                var path = NormalizePath(RouterJson.Text(row, "projectPath"));
                var slotId = explicitSlotId.Length > 0 ? explicitSlotId : RouterJson.Text(row, "name").Trim();
                if (slotId.Length == 0) continue;

                if (bySlotId.TryGetValue(slotId, out var existing))
                {
                    if (existing.NormalizedProjectPath.Length == 0 && path.Length > 0)
                        bySlotId[slotId] = existing with { NormalizedProjectPath = path };
                }
                else
                {
                    bySlotId[slotId] = new(slotId, "", path, "", "");
                }
            }
        }

        if (bySlotId.Count == 0) return Empty;
        var ordered = bySlotId.Values.OrderBy(slot => slot.SlotId, StringComparer.OrdinalIgnoreCase).ToArray();
        return new VerifySlotRegistry(ordered);
    }

    /// <summary>
    /// Classifies a project catalog row using the authoritative priority order:
    /// 1. Explicit workspaceRole / verifySlotId from /api/projects
    /// 2. Standardized full projectPath in LastGoodSlotRegistry (including offline/standby slots)
    /// 3. Unique, unambiguous slotId when path is missing
    /// 4. Legacy POB_Verify_ prefix compatibility rule
    /// </summary>
    public ProjectWorkspaceRole ClassifyProject(JsonElement projectRow, out string? slotId)
    {
        slotId = null;
        if (projectRow.ValueKind != JsonValueKind.Object) return ProjectWorkspaceRole.Workspace;

        var explicitRole = RouterJson.Text(projectRow, "workspaceRole").Trim();
        var explicitSlotId = RouterJson.Text(projectRow, "verifySlotId").Trim();
        var name = RouterJson.Text(projectRow, "name").Trim();
        var normPath = NormalizePath(RouterJson.Text(projectRow, "projectPath"));

        // Priority 1: Explicit assignment from monitor /api/projects
        if (string.Equals(explicitRole, "verify", StringComparison.OrdinalIgnoreCase) || explicitSlotId.Length > 0)
        {
            if (explicitSlotId.Length > 0)
            {
                slotId = explicitSlotId;
            }
            else if (normPath.Length > 0 && _byPath.TryGetValue(normPath, out var pathSlot))
            {
                slotId = pathSlot.SlotId;
            }
            else if (name.Length > 0 && _bySlotId.TryGetValue(name, out var nameSlot))
            {
                slotId = nameSlot.SlotId;
            }
            else if (name.Length > 0)
            {
                slotId = name;
            }
            return ProjectWorkspaceRole.Verify;
        }

        if (string.Equals(explicitRole, "workspace", StringComparison.OrdinalIgnoreCase))
            return ProjectWorkspaceRole.Workspace;

        // Priority 2: Normalized full projectPath in LastGoodSlotRegistry (including offline/standby slots)
        if (normPath.Length > 0 && _byPath.TryGetValue(normPath, out var byPath))
        {
            slotId = byPath.SlotId;
            return ProjectWorkspaceRole.Verify;
        }

        // Priority 3: Unambiguous slotId when either side lacks a projectPath
        if (name.Length > 0 && _bySlotId.TryGetValue(name, out var byId)
            && (normPath.Length == 0 || byId.NormalizedProjectPath.Length == 0))
        {
            slotId = byId.SlotId;
            return ProjectWorkspaceRole.Verify;
        }

        // Priority 4: Legacy POB_Verify_ prefix compatibility
        if (name.StartsWith("POB_Verify_", StringComparison.OrdinalIgnoreCase))
        {
            slotId = name;
            return ProjectWorkspaceRole.Verify;
        }

        if (string.Equals(explicitRole, "unknown", StringComparison.OrdinalIgnoreCase))
            return ProjectWorkspaceRole.Unknown;

        return ProjectWorkspaceRole.Workspace;
    }

    public string? ResolveSlotIdForProject(JsonElement projectRow) =>
        ClassifyProject(projectRow, out var slotId) == ProjectWorkspaceRole.Verify ? slotId : null;

    public string ResolveProjectKeyForSlot(JsonElement projects, string slotId, string? slotProjectPath = null)
    {
        if (projects.ValueKind != JsonValueKind.Array || string.IsNullOrWhiteSpace(slotId)) return "";
        var trimmedSlotId = slotId.Trim();
        var normTarget = NormalizePath(slotProjectPath);
        if (normTarget.Length == 0 && _bySlotId.TryGetValue(trimmedSlotId, out var known))
            normTarget = known.NormalizedProjectPath;

        var explicitMatches = 0;
        var explicitKey = "";
        var pathKey = "";
        var nameMatches = 0;
        var nameKey = "";

        foreach (var row in projects.EnumerateArray())
        {
            if (row.ValueKind != JsonValueKind.Object) continue;
            var key = RouterJson.Text(row, "key");
            if (key.Length == 0) continue;

            var rowVerifySlotId = RouterJson.Text(row, "verifySlotId").Trim();
            if (rowVerifySlotId.Length > 0 && string.Equals(rowVerifySlotId, trimmedSlotId, StringComparison.OrdinalIgnoreCase))
            {
                explicitMatches++;
                explicitKey = key;
            }

            var rowPath = NormalizePath(RouterJson.Text(row, "projectPath"));
            if (normTarget.Length > 0 && string.Equals(rowPath, normTarget, StringComparison.OrdinalIgnoreCase))
            {
                pathKey = key;
            }

            if ((normTarget.Length == 0 || rowPath.Length == 0)
                && string.Equals(RouterJson.Text(row, "name").Trim(), trimmedSlotId, StringComparison.OrdinalIgnoreCase))
            {
                nameMatches++;
                nameKey = key;
            }
        }

        if (explicitMatches == 1) return explicitKey;
        if (pathKey.Length > 0) return pathKey;
        return nameMatches == 1 ? nameKey : "";
    }

    public string? ResolveSlotIdForProjectKey(JsonElement projects, string projectKey)
    {
        if (projects.ValueKind != JsonValueKind.Array || string.IsNullOrWhiteSpace(projectKey)) return null;
        foreach (var row in projects.EnumerateArray())
        {
            if (RouterJson.Text(row, "key") != projectKey) continue;
            return ResolveSlotIdForProject(row);
        }
        return null;
    }

    public string? ResolveDisplayLabel(string slotIdOrName)
    {
        if (string.IsNullOrWhiteSpace(slotIdOrName)) return null;
        return _bySlotId.TryGetValue(slotIdOrName.Trim(), out var slot) && slot.DisplayLabel.Length > 0
            ? slot.DisplayLabel
            : null;
    }

    public VerifySlotIdentity? FindSlot(string slotId) =>
        !string.IsNullOrWhiteSpace(slotId) && _bySlotId.TryGetValue(slotId.Trim(), out var slot) ? slot : null;
}
