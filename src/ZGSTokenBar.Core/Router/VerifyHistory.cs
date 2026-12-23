using System.Globalization;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace ZGSTokenBar.Plugin.Router;

public readonly record struct VerifyHistoryScope(string? SlotId, string? PrimaryProjectPath, string? ProjectName)
{
    public static readonly VerifyHistoryScope All = new(null, null, null);
    public bool IsAll => SlotId is null && PrimaryProjectPath is null && ProjectName is null;

    public string ToQueryValue() => IsAll ? "all"
        : SlotId is { Length: > 0 } slot ? "slot:" + slot
        : PrimaryProjectPath is { Length: > 0 } path ? "primary:" + path
        : ProjectName is { Length: > 0 } name ? "project:" + name
        : "";
}

/// <summary>Projects bounded recent Verify Router v5 terminal submissions into standard history pages.</summary>
public static class VerifyHistory
{
    private const double MaxUnixSeconds = 253402300800d;

    public sealed record Row(
        string Id,
        string SubmissionId,
        string DisplayName,
        string Task,
        string SlotId,
        string SlotLabel,
        string Source,
        string Kind,
        string VerifyKind,
        string Capability,
        string Phase,
        string Outcome,
        string FailureClass,
        string ReasonCode,
        string Error,
        bool VerifyOnly,
        bool CleanupVerified,
        int FileCount,
        int? BaseChangeset,
        int? LandedChangeset,
        double SubmittedUnix,
        DateTimeOffset SubmittedLocal,
        string CreatedLocal,
        string DayKey,
        double? QueueSeconds,
        double? ExecutionSeconds,
        double? GateWaitSeconds,
        string RepoBranchKey,
        string PrimaryProjectPath,
        string SourceTaskId,
        JsonElement Owner);

    public static bool IsPoolRow(JsonElement row) => RouterJson.Text(row, "historyKind") == "verify";

    internal static string ReadSnapshotVersion(JsonElement root) =>
        ReadRevision(root, "snapshotVersion");

    internal static bool IsVerifyHistoryNotConfigured(JsonElement payload) =>
        payload.ValueKind == JsonValueKind.Object
        && !RouterJson.Boolean(payload, "available")
        && !RouterJson.Boolean(payload, "warming")
        && payload.TryGetProperty("configured", out var configured)
        && configured.ValueKind == JsonValueKind.False;

    internal static bool HasVerifyHistoryMetadata(JsonElement verifyPage) =>
        ReadSnapshotVersion(verifyPage).Length > 0
        || ReadRevision(verifyPage, "revision").Length > 0
        || RouterJson.Number(verifyPage, "asOf") is not null
        || RouterJson.Boolean(verifyPage, "stale");

    internal static bool IsSameVerifyHistoryVersion(JsonElement left, JsonElement right)
    {
        var leftSnap = ReadSnapshotVersion(left);
        var rightSnap = ReadSnapshotVersion(right);
        if (leftSnap.Length > 0 || rightSnap.Length > 0)
            return string.Equals(leftSnap, rightSnap, StringComparison.Ordinal);

        var leftRev = ReadRevision(left, "revision");
        var rightRev = ReadRevision(right, "revision");
        if (leftRev.Length > 0 || rightRev.Length > 0)
            return string.Equals(leftRev, rightRev, StringComparison.Ordinal);

        return true;
    }

    internal static string ReadRevision(JsonElement root, string propertyName)
    {
        var field = RouterJson.Field(root, propertyName);
        return field.ValueKind switch
        {
            JsonValueKind.String => field.GetString()?.Trim() ?? "",
            JsonValueKind.Number => field.GetRawText(),
            _ => "",
        };
    }

    public static string Signature(JsonElement? payload, DateTimeOffset now)
    {
        if (!VerifyQueue.HasValidStructure(payload) || payload is not { } root) return "";
        var revision = ReadRevision(root, "historyRevision");
        if (revision.Length > 0)
            return "rev:" + revision;
        var counts = RouterJson.Field(root, "counts");
        var completed = RouterJson.Integer(counts, "completed");
        var failed = RouterJson.Integer(counts, "failed");
        var cancelled = RouterJson.Integer(counts, "cancelled");
        var recentCount = 0;
        var latestId = "";
        var latestStamp = "";
        foreach (var item in RouterJson.Rows(root, "recent"))
        {
            if (recentCount == 0)
            {
                latestId = RouterJson.Text(item, "id");
                var stamp = RouterJson.Number(item, "finishedAt") ?? RouterJson.Number(item, "updatedAt");
                if (stamp is { } ts) latestStamp = ts.ToString("R", CultureInfo.InvariantCulture);
            }
            recentCount++;
        }
        return string.Create(CultureInfo.InvariantCulture, $"v:{completed}:{failed}:{cancelled}:{recentCount}:{latestId}:{latestStamp}");
    }

    internal static VerifyHistoryScope ResolveScope(RouterSnapshot snapshot, string projectKey, VerifySlotRegistry? slotRegistry = null)
    {
        if (projectKey == RouterMonitorClient.AllProjects) return VerifyHistoryScope.All;
        if (snapshot.Projects.ValueKind != JsonValueKind.Array) return new("", "", "");
        var project = snapshot.Projects.EnumerateArray()
            .FirstOrDefault(r => RouterJson.Text(r, "key") == projectKey);
        if (project.ValueKind != JsonValueKind.Object) return new("", "", "");
        var projectName = RouterJson.Text(project, "name");
        var projectPath = NormalizePath(RouterJson.Text(project, "projectPath"));
        var registry = VerifySlotRegistry.Merge(slotRegistry, snapshot.VerifyOverview, snapshot.Projects);
        if (registry.ResolveSlotIdForProject(project) is { Length: > 0 } slotId)
            return new VerifyHistoryScope(slotId, null, null);
        return new VerifyHistoryScope(null, projectPath, projectName);
    }

    public static IReadOnlyList<Row> Read(
        JsonElement? payload,
        DateTimeOffset now,
        VerifyHistoryScope? scope = null,
        string kind = "all",
        string outcome = "finished",
        string day = "all",
        string query = "",
        bool includeSlotPrefix = true)
    {
        if (!VerifyQueue.Available(payload, now) || payload is not { } root) return [];
        var effectiveScope = scope ?? VerifyHistoryScope.All;
        var slotLabels = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (var slot in RouterJson.Rows(root, "slots"))
        {
            var slotId = RouterJson.Text(slot, "slotId");
            if (slotId.Length == 0) continue;
            var label = RouterJson.Text(slot, "displayLabel");
            slotLabels[slotId] = label.Length > 0 ? label : slotId;
        }

        var rows = new List<Row>();
        var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var trimmedQuery = query.Trim();

        foreach (var item in RouterJson.Rows(root, "recent"))
        {
            var submissionId = RouterJson.Text(item, "id");
            if (submissionId.Length == 0 || !seen.Add(submissionId)) continue;

            var phase = RouterJson.Text(item, "phase");
            var normalizedOutcome = NormalizeOutcome(RouterJson.Text(item, "outcome"), phase);
            if (normalizedOutcome.Length == 0) continue;

            var createdAt = RouterJson.Number(item, "createdAt");
            var startedAt = RouterJson.Number(item, "startedAt");
            var finishedAt = RouterJson.Number(item, "finishedAt") ?? RouterJson.Number(item, "updatedAt");
            var submittedUnix = createdAt ?? startedAt ?? finishedAt;
            if (submittedUnix is not { } unix || unix <= 0 || unix >= MaxUnixSeconds) continue;

            var slotId = RouterJson.Text(item, "slotId");
            var repoBranchKey = RouterJson.Text(item, "repoBranchKey");
            var primaryProjectPath = NormalizePath(RouterJson.Text(item, "primaryProjectPath"));
            if (!MatchesScope(effectiveScope, slotId, primaryProjectPath, repoBranchKey)) continue;

            var verifyKind = RouterJson.Text(item, "verifyKind");
            var capability = RouterJson.Text(item, "capability");
            if (!MatchesKind(kind, verifyKind, capability)) continue;
            if (!MatchesOutcome(outcome, normalizedOutcome)) continue;

            var submittedLocal = DateTimeOffset.FromUnixTimeMilliseconds((long)(unix * 1000d)).ToLocalTime();
            var dayKey = submittedLocal.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);
            if (!MatchesDay(day, dayKey)) continue;

            var slotLabel = ResolveSlotLabel(slotId, repoBranchKey, capability, slotLabels);
            var displayName = RouterJson.Text(item, "displayName").Trim();
            if (displayName.Length == 0)
                displayName = submissionId.Length > 8 ? submissionId[..8] : submissionId;

            var task = includeSlotPrefix && slotLabel.Length > 0 ? $"{slotLabel} · {displayName}" : displayName;
            var verifyOnly = RouterJson.Boolean(item, "verifyOnly");
            var landedChangeset = RouterJson.Number(item, "landedChangeset") is { } lcs ? (int)lcs : (int?)null;
            var baseChangeset = RouterJson.Number(item, "baseChangeset") is { } bcs ? (int)bcs : (int?)null;
            var owner = RouterJson.Field(item, "owner");
            var source = BuildSource(owner, verifyOnly, landedChangeset);
            var reasonCode = RouterJson.Text(item, "reasonCode", RouterJson.Text(item, "errorCode"));
            var error = RouterJson.Text(item, "error");
            var failureClass = normalizedOutcome == "failed" ? MapFailureClass(reasonCode) : "";
            var sourceTaskId = RouterJson.Text(item, "sourceTaskId");
            var cleanupRecovery = RouterJson.Text(item, "cleanupRecovery");
            var cleanupVerified = phase is "completed" or "failed_reclaimed" or "cancelled"
                && !string.Equals(cleanupRecovery, "waiting", StringComparison.OrdinalIgnoreCase)
                && !string.Equals(cleanupRecovery, "failed", StringComparison.OrdinalIgnoreCase)
                && !string.Equals(cleanupRecovery, "recovering", StringComparison.OrdinalIgnoreCase);

            var queueSeconds = createdAt is > 0 && startedAt is > 0 && startedAt >= createdAt
                ? Math.Round(startedAt.Value - createdAt.Value, 3) : (double?)null;
            var executionSeconds = startedAt is > 0 && finishedAt is > 0 && finishedAt >= startedAt
                ? Math.Round(finishedAt.Value - startedAt.Value, 3) : (double?)null;
            var gateWaitSeconds = RouterJson.Number(item, "gateWaitSeconds") is >= 0 and var gw
                ? Math.Round(gw, 3) : (double?)null;

            var row = new Row(
                Id: "verify:" + submissionId,
                SubmissionId: submissionId,
                DisplayName: displayName,
                Task: task,
                SlotId: slotId,
                SlotLabel: slotLabel,
                Source: source,
                Kind: NormalizeRowKind(verifyKind, capability),
                VerifyKind: verifyKind,
                Capability: capability,
                Phase: phase,
                Outcome: normalizedOutcome,
                FailureClass: failureClass,
                ReasonCode: reasonCode,
                Error: error,
                VerifyOnly: verifyOnly,
                CleanupVerified: cleanupVerified,
                FileCount: RouterJson.Integer(item, "fileCount"),
                BaseChangeset: baseChangeset,
                LandedChangeset: landedChangeset,
                SubmittedUnix: unix,
                SubmittedLocal: submittedLocal,
                CreatedLocal: submittedLocal.ToString("O", CultureInfo.InvariantCulture),
                DayKey: dayKey,
                QueueSeconds: queueSeconds,
                ExecutionSeconds: executionSeconds,
                GateWaitSeconds: gateWaitSeconds,
                RepoBranchKey: repoBranchKey,
                PrimaryProjectPath: primaryProjectPath,
                SourceTaskId: sourceTaskId,
                Owner: owner);

            if (trimmedQuery.Length > 0 && !MatchesQuery(row, trimmedQuery)) continue;
            rows.Add(row);
        }

        rows.Sort(CompareRows);
        return rows;
    }

    public static IReadOnlyList<Row> FilterDay(IReadOnlyList<Row> rows, string day)
    {
        if (string.IsNullOrWhiteSpace(day) || string.Equals(day, "all", StringComparison.OrdinalIgnoreCase))
            return rows;
        return rows.Where(row => string.Equals(row.DayKey, day, StringComparison.Ordinal)).ToArray();
    }

    internal static JsonElement MergePage(
        JsonElement directPage,
        IReadOnlyList<Row> filteredVerify,
        IReadOnlyList<Row> allDayVerify,
        int offset,
        int limit,
        IReadOnlyList<JsonElement>? directWindow = null,
        int directStart = 0)
    {
        if (filteredVerify.Count == 0 && allDayVerify.Count == 0)
            return directPage;

        if (RouterJson.Field(directPage, "items").ValueKind != JsonValueKind.Array
            || RouterJson.Number(directPage, "total") is not >= 0)
            throw new InvalidDataException("Invalid Editor history page.");

        var directTotal = RouterJson.Integer(directPage, "total");
        var combinedTotal = checked(directTotal + filteredVerify.Count);
        var directRows = directWindow ?? RouterJson.Rows(directPage, "items").ToArray();

        List<MergedEntry> pageItems;
        if (filteredVerify.Count == 0)
        {
            pageItems = directRows.Select(row => new MergedEntry(null, row, ParseTimestamp(row), RouterJson.Text(row, "id"))).ToList();
        }
        else if (offset >= combinedTotal)
        {
            pageItems = [];
        }
        else if (directStart == 0)
        {
            var merged = new List<MergedEntry>(filteredVerify.Count + directRows.Count);
            foreach (var v in filteredVerify) merged.Add(new MergedEntry(v, default, v.SubmittedLocal, v.Id));
            foreach (var d in directRows) merged.Add(new MergedEntry(null, d, ParseTimestamp(d), RouterJson.Text(d, "id")));
            merged.Sort(CompareMergedEntries);
            pageItems = merged.Skip(offset).Take(limit).ToList();
        }
        else if (directRows.Count > 0)
        {
            var anchor = new MergedEntry(null, directRows[0], ParseTimestamp(directRows[0]), RouterJson.Text(directRows[0], "id"));
            var beforeCount = 0;
            var merged = new List<MergedEntry>(filteredVerify.Count + directRows.Count);
            foreach (var v in filteredVerify)
            {
                var entry = new MergedEntry(v, default, v.SubmittedLocal, v.Id);
                if (CompareMergedEntries(entry, anchor) < 0) beforeCount++;
                else merged.Add(entry);
            }
            foreach (var d in directRows) merged.Add(new MergedEntry(null, d, ParseTimestamp(d), RouterJson.Text(d, "id")));
            merged.Sort(CompareMergedEntries);
            var skip = Math.Max(0, offset - (directStart + beforeCount));
            pageItems = merged.Skip(skip).Take(limit).ToList();
        }
        else
        {
            var skip = Math.Max(0, offset - directTotal);
            pageItems = filteredVerify.Skip(skip).Take(limit)
                .Select(v => new MergedEntry(v, default, v.SubmittedLocal, v.Id)).ToList();
        }

        using var buffer = new MemoryStream(16384);
        using (var writer = new Utf8JsonWriter(buffer))
        {
            writer.WriteStartObject();

            writer.WriteStartArray("items");
            foreach (var entry in pageItems)
            {
                if (entry.Verify is { } verifyRow) WriteVerifyRow(writer, verifyRow);
                else entry.Direct.WriteTo(writer);
            }
            writer.WriteEndArray();

            writer.WriteNumber("total", combinedTotal);
            writer.WriteNumber("offset", offset);
            writer.WriteNumber("limit", limit);

            var directCounts = RouterJson.Field(directPage, "counts");
            if (directTotal == 0 || directCounts.ValueKind == JsonValueKind.Object)
            {
                writer.WriteStartObject("counts");
                writer.WriteNumber("completed", RouterJson.Integer(directCounts, "completed") + filteredVerify.Count(r => r.Outcome == "completed"));
                writer.WriteNumber("failed", RouterJson.Integer(directCounts, "failed") + filteredVerify.Count(r => r.Outcome == "failed"));
                writer.WriteNumber("cancelled", RouterJson.Integer(directCounts, "cancelled") + filteredVerify.Count(r => r.Outcome == "cancelled"));
                writer.WriteEndObject();
            }

            var directDays = RouterJson.Field(directPage, "days");
            if (directDays.ValueKind == JsonValueKind.Array || directTotal == 0)
            {
                WriteMergedDays(writer, directDays.ValueKind == JsonValueKind.Array ? directDays : default, allDayVerify);
            }

            var slotDetails = RouterJson.Field(directPage, "slotDetails");
            if (slotDetails.ValueKind == JsonValueKind.Object)
            {
                writer.WritePropertyName("slotDetails");
                slotDetails.WriteTo(writer);
            }

            var groups = RouterJson.Field(directPage, "groups");
            writer.WriteStartArray("groups");
            if (groups.ValueKind == JsonValueKind.Array)
            {
                foreach (var group in groups.EnumerateArray()) group.WriteTo(writer);
            }
            writer.WriteEndArray();

            writer.WriteEndObject();
        }

        using var document = JsonDocument.Parse(buffer.GetBuffer().AsMemory(0, (int)buffer.Length));
        return document.RootElement.Clone();
    }

    internal static int CompareJsonRows(JsonElement a, JsonElement b)
    {
        var cmp = ParseTimestamp(b).CompareTo(ParseTimestamp(a));
        return cmp != 0 ? cmp : StringComparer.Ordinal.Compare(RouterJson.Text(a, "id"), RouterJson.Text(b, "id"));
    }

    internal static JsonElement MergeServerPages(
        JsonElement directPage,
        JsonElement verifyPage,
        int offset,
        int limit,
        IReadOnlyList<JsonElement> pageItems,
        bool forceVerifyStale = false)
    {
        if (RouterJson.Field(directPage, "items").ValueKind != JsonValueKind.Array
            || RouterJson.Number(directPage, "total") is not >= 0)
            throw new InvalidDataException("Invalid Editor history page.");
        if (RouterJson.Field(verifyPage, "items").ValueKind != JsonValueKind.Array
            || RouterJson.Number(verifyPage, "total") is not >= 0)
            throw new InvalidDataException("Invalid Verify history page.");

        var directTotal = RouterJson.Integer(directPage, "total");
        var verifyTotal = RouterJson.Integer(verifyPage, "total");
        var combinedTotal = checked(directTotal + verifyTotal);

        using var buffer = new MemoryStream(16384);
        using (var writer = new Utf8JsonWriter(buffer))
        {
            writer.WriteStartObject();

            writer.WriteStartArray("items");
            foreach (var item in pageItems) item.WriteTo(writer);
            writer.WriteEndArray();

            writer.WriteNumber("total", combinedTotal);
            writer.WriteNumber("offset", offset);
            writer.WriteNumber("limit", limit);

            var directCounts = RouterJson.Field(directPage, "counts");
            var verifyCounts = RouterJson.Field(verifyPage, "counts");
            if ((directTotal == 0 || directCounts.ValueKind == JsonValueKind.Object)
                && (verifyTotal == 0 || verifyCounts.ValueKind == JsonValueKind.Object))
            {
                writer.WriteStartObject("counts");
                writer.WriteNumber("completed", RouterJson.Integer(directCounts, "completed") + RouterJson.Integer(verifyCounts, "completed"));
                writer.WriteNumber("failed", RouterJson.Integer(directCounts, "failed") + RouterJson.Integer(verifyCounts, "failed"));
                writer.WriteNumber("cancelled", RouterJson.Integer(directCounts, "cancelled") + RouterJson.Integer(verifyCounts, "cancelled"));
                writer.WriteEndObject();
            }

            var directDays = RouterJson.Field(directPage, "days");
            var verifyDays = RouterJson.Field(verifyPage, "days");
            if (directDays.ValueKind == JsonValueKind.Array || directTotal == 0)
            {
                WriteMergedDayArrays(writer,
                    directDays.ValueKind == JsonValueKind.Array ? directDays : default,
                    verifyDays.ValueKind == JsonValueKind.Array ? verifyDays : default);
            }

            var slotDetails = RouterJson.Field(directPage, "slotDetails");
            if (slotDetails.ValueKind == JsonValueKind.Object)
            {
                writer.WritePropertyName("slotDetails");
                slotDetails.WriteTo(writer);
            }

            var groups = RouterJson.Field(directPage, "groups");
            writer.WriteStartArray("groups");
            if (groups.ValueKind == JsonValueKind.Array)
            {
                foreach (var group in groups.EnumerateArray()) group.WriteTo(writer);
            }
            writer.WriteEndArray();

            var verifySnapshotVersion = ReadSnapshotVersion(verifyPage);
            if (verifySnapshotVersion.Length > 0) writer.WriteString("verifySnapshotVersion", verifySnapshotVersion);
            var verifyRevision = ReadRevision(verifyPage, "revision");
            if (verifyRevision.Length > 0) writer.WriteString("verifyRevision", verifyRevision);
            if (RouterJson.Number(verifyPage, "asOf") is { } asOf) writer.WriteNumber("verifyAsOf", asOf);
            if (forceVerifyStale || RouterJson.Boolean(verifyPage, "stale")) writer.WriteBoolean("verifyStale", true);

            writer.WriteEndObject();
        }

        using var document = JsonDocument.Parse(buffer.GetBuffer().AsMemory(0, (int)buffer.Length));
        return document.RootElement.Clone();
    }

    private static void WriteMergedDayArrays(Utf8JsonWriter writer, JsonElement directDays, JsonElement verifyDays)
    {
        var directByDate = new Dictionary<string, JsonElement>(StringComparer.Ordinal);
        if (directDays.ValueKind == JsonValueKind.Array)
        {
            foreach (var entry in directDays.EnumerateArray())
            {
                var date = RouterJson.Text(entry, "date");
                if (date.Length > 0) directByDate[date] = entry;
            }
        }
        var verifyByDate = new Dictionary<string, JsonElement>(StringComparer.Ordinal);
        if (verifyDays.ValueKind == JsonValueKind.Array)
        {
            foreach (var entry in verifyDays.EnumerateArray())
            {
                var date = RouterJson.Text(entry, "date");
                if (date.Length > 0) verifyByDate[date] = entry;
            }
        }
        var allDates = directByDate.Keys.Union(verifyByDate.Keys, StringComparer.Ordinal)
            .OrderByDescending(date => date, StringComparer.Ordinal);

        writer.WriteStartArray("days");
        foreach (var date in allDates)
        {
            var hasDirect = directByDate.TryGetValue(date, out var directRow);
            var hasVerify = verifyByDate.TryGetValue(date, out var verifyRow);
            if (!hasVerify)
            {
                directRow.WriteTo(writer);
                continue;
            }
            if (!hasDirect)
            {
                verifyRow.WriteTo(writer);
                continue;
            }

            writer.WriteStartObject();
            writer.WriteString("date", date);
            var directDayTotal = RouterJson.Integer(directRow, "total");
            var verifyDayTotal = RouterJson.Integer(verifyRow, "total");
            writer.WriteNumber("total", directDayTotal + verifyDayTotal);

            var directCounts = RouterJson.Field(directRow, "counts");
            var verifyCounts = RouterJson.Field(verifyRow, "counts");
            if ((directDayTotal == 0 || directCounts.ValueKind == JsonValueKind.Object)
                && (verifyDayTotal == 0 || verifyCounts.ValueKind == JsonValueKind.Object))
            {
                writer.WriteStartObject("counts");
                writer.WriteNumber("completed", RouterJson.Integer(directCounts, "completed") + RouterJson.Integer(verifyCounts, "completed"));
                writer.WriteNumber("failed", RouterJson.Integer(directCounts, "failed") + RouterJson.Integer(verifyCounts, "failed"));
                writer.WriteNumber("cancelled", RouterJson.Integer(directCounts, "cancelled") + RouterJson.Integer(verifyCounts, "cancelled"));
                writer.WriteNumber("pending", RouterJson.Integer(directCounts, "pending") + RouterJson.Integer(verifyCounts, "pending"));
                writer.WriteEndObject();
            }

            var directDurations = RouterJson.Field(directRow, "durations");
            var verifyDurations = RouterJson.Field(verifyRow, "durations");
            var hasDirectDur = directDurations.ValueKind == JsonValueKind.Object;
            var hasVerifyDur = verifyDurations.ValueKind == JsonValueKind.Object;
            if (hasDirectDur && !hasVerifyDur)
            {
                writer.WritePropertyName("durations");
                directDurations.WriteTo(writer);
            }
            else if (!hasDirectDur && hasVerifyDur)
            {
                writer.WritePropertyName("durations");
                verifyDurations.WriteTo(writer);
            }
            else if (hasDirectDur && hasVerifyDur)
            {
                writer.WriteStartObject("durations");
                writer.WriteNumber("dispatchedCount", RouterJson.Integer(directDurations, "dispatchedCount") + RouterJson.Integer(verifyDurations, "dispatchedCount"));
                writer.WriteNumber("measuredCount", RouterJson.Integer(directDurations, "measuredCount") + RouterJson.Integer(verifyDurations, "measuredCount"));
                writer.WriteNumber("occupiedSeconds", Math.Round((RouterJson.Number(directDurations, "occupiedSeconds") ?? 0d) + (RouterJson.Number(verifyDurations, "occupiedSeconds") ?? 0d), 3));
                writer.WriteNumber("executionSeconds", Math.Round((RouterJson.Number(directDurations, "executionSeconds") ?? 0d) + (RouterJson.Number(verifyDurations, "executionSeconds") ?? 0d), 3));
                writer.WriteNumber("cleanupSeconds", Math.Round((RouterJson.Number(directDurations, "cleanupSeconds") ?? 0d) + (RouterJson.Number(verifyDurations, "cleanupSeconds") ?? 0d), 3));
                writer.WriteNumber("editorActiveSeconds", Math.Round((RouterJson.Number(directDurations, "editorActiveSeconds") ?? 0d) + (RouterJson.Number(verifyDurations, "editorActiveSeconds") ?? 0d), 3));
                writer.WriteNumber("routerOverheadSeconds", Math.Round((RouterJson.Number(directDurations, "routerOverheadSeconds") ?? 0d) + (RouterJson.Number(verifyDurations, "routerOverheadSeconds") ?? 0d), 3));
                writer.WriteNumber("nonEditorScriptSeconds", Math.Round((RouterJson.Number(directDurations, "nonEditorScriptSeconds") ?? 0d) + (RouterJson.Number(verifyDurations, "nonEditorScriptSeconds") ?? 0d), 3));
                writer.WriteNumber("unmeasuredSeconds", Math.Round((RouterJson.Number(directDurations, "unmeasuredSeconds") ?? 0d) + (RouterJson.Number(verifyDurations, "unmeasuredSeconds") ?? 0d), 3));
                writer.WriteNumber("zeroEditorScriptCount", RouterJson.Integer(directDurations, "zeroEditorScriptCount") + RouterJson.Integer(verifyDurations, "zeroEditorScriptCount"));
                writer.WriteNumber("readyToDispatchSeconds", Math.Round((RouterJson.Number(directDurations, "readyToDispatchSeconds") ?? 0d) + (RouterJson.Number(verifyDurations, "readyToDispatchSeconds") ?? 0d), 3));
                writer.WriteNumber("readyToDispatchSamples", RouterJson.Integer(directDurations, "readyToDispatchSamples") + RouterJson.Integer(verifyDurations, "readyToDispatchSamples"));
                writer.WriteEndObject();
            }
            writer.WriteEndObject();
        }
        writer.WriteEndArray();
    }

    private readonly record struct MergedEntry(Row? Verify, JsonElement Direct, DateTimeOffset Timestamp, string Id);

    private static int CompareRows(Row a, Row b)
    {
        var cmp = b.SubmittedLocal.CompareTo(a.SubmittedLocal);
        return cmp != 0 ? cmp : StringComparer.Ordinal.Compare(a.Id, b.Id);
    }

    private static int CompareMergedEntries(MergedEntry a, MergedEntry b)
    {
        var cmp = b.Timestamp.CompareTo(a.Timestamp);
        return cmp != 0 ? cmp : StringComparer.Ordinal.Compare(a.Id, b.Id);
    }

    private static DateTimeOffset ParseTimestamp(JsonElement row) =>
        DateTimeOffset.TryParse(RouterJson.HistoryCreatedLocal(row), CultureInfo.InvariantCulture, DateTimeStyles.None, out var at)
            ? at
            : DateTimeOffset.MinValue;

    private static void WriteVerifyRow(Utf8JsonWriter writer, Row row)
    {
        writer.WriteStartObject();
        writer.WriteString("historyKind", "verify");
        writer.WriteString("id", row.Id);
        writer.WriteString("submissionId", row.SubmissionId);
        writer.WriteString("kind", row.Kind);
        writer.WriteString("verifyKind", row.VerifyKind);
        writer.WriteString("capability", row.Capability);
        writer.WriteString("task", row.Task);
        writer.WriteString("displayName", row.DisplayName);
        if (row.SlotId.Length > 0) writer.WriteString("slotId", row.SlotId);
        if (row.SlotLabel.Length > 0)
        {
            writer.WriteString("slotLabel", row.SlotLabel);
            writer.WriteString("projectName", row.SlotLabel);
        }
        writer.WriteString("source", row.Source);
        writer.WriteString("phase", row.Phase);
        writer.WriteString("outcome", row.Outcome);
        if (row.FailureClass.Length > 0) writer.WriteString("failureClass", row.FailureClass);
        if (row.ReasonCode.Length > 0) writer.WriteString("reasonCode", row.ReasonCode);
        if (row.Error.Length > 0) writer.WriteString("error", row.Error);
        writer.WriteBoolean("verifyOnly", row.VerifyOnly);
        writer.WriteBoolean("cleanupVerified", row.CleanupVerified);
        if (row.FileCount > 0) writer.WriteNumber("fileCount", row.FileCount);
        if (row.BaseChangeset is { } bcs) writer.WriteNumber("baseChangeset", bcs);
        if (row.LandedChangeset is { } lcs) writer.WriteNumber("landedChangeset", lcs);
        writer.WriteNumber("createdAt", row.SubmittedUnix);
        writer.WriteString("createdLocal", row.CreatedLocal);
        if (row.QueueSeconds is { } q) writer.WriteNumber("queueSeconds", q);
        if (row.ExecutionSeconds is { } exec)
        {
            writer.WriteNumber("executionSeconds", exec);
            writer.WriteNumber("occupiedSeconds", exec);
        }
        if (row.GateWaitSeconds is { } gw) writer.WriteNumber("gateWaitSeconds", gw);
        if (row.RepoBranchKey.Length > 0) writer.WriteString("repoBranchKey", row.RepoBranchKey);
        if (row.SourceTaskId.Length > 0) writer.WriteString("sourceTaskId", row.SourceTaskId);
        if (row.Owner.ValueKind == JsonValueKind.Object)
        {
            writer.WritePropertyName("owner");
            row.Owner.WriteTo(writer);
        }
        writer.WriteEndObject();
    }

    private static void WriteMergedDays(Utf8JsonWriter writer, JsonElement directDays, IReadOnlyList<Row> allDayVerify)
    {
        var directByDate = new Dictionary<string, JsonElement>(StringComparer.Ordinal);
        if (directDays.ValueKind == JsonValueKind.Array)
        {
            foreach (var entry in directDays.EnumerateArray())
            {
                var date = RouterJson.Text(entry, "date");
                if (date.Length > 0) directByDate[date] = entry;
            }
        }
        var verifyByDate = allDayVerify
            .GroupBy(row => row.DayKey, StringComparer.Ordinal)
            .ToDictionary(group => group.Key, group => group.ToArray(), StringComparer.Ordinal);
        var allDates = directByDate.Keys.Union(verifyByDate.Keys, StringComparer.Ordinal)
            .OrderByDescending(date => date, StringComparer.Ordinal);

        writer.WriteStartArray("days");
        foreach (var date in allDates)
        {
            var hasDirect = directByDate.TryGetValue(date, out var directRow);
            var hasVerify = verifyByDate.TryGetValue(date, out var verifyRows);
            if (!hasVerify)
            {
                directRow.WriteTo(writer);
                continue;
            }

            writer.WriteStartObject();
            writer.WriteString("date", date);
            var directDayTotal = hasDirect ? RouterJson.Integer(directRow, "total") : 0;
            writer.WriteNumber("total", directDayTotal + verifyRows!.Length);

            var directCounts = hasDirect ? RouterJson.Field(directRow, "counts") : default;
            if (!hasDirect || directDayTotal == 0 || directCounts.ValueKind == JsonValueKind.Object)
            {
                writer.WriteStartObject("counts");
                writer.WriteNumber("completed", RouterJson.Integer(directCounts, "completed") + verifyRows.Count(r => r.Outcome == "completed"));
                writer.WriteNumber("failed", RouterJson.Integer(directCounts, "failed") + verifyRows.Count(r => r.Outcome == "failed"));
                writer.WriteNumber("cancelled", RouterJson.Integer(directCounts, "cancelled") + verifyRows.Count(r => r.Outcome == "cancelled"));
                writer.WriteNumber("pending", RouterJson.Integer(directCounts, "pending"));
                writer.WriteEndObject();
            }

            var directDurations = hasDirect ? RouterJson.Field(directRow, "durations") : default;
            if (directDurations.ValueKind == JsonValueKind.Object)
            {
                writer.WritePropertyName("durations");
                directDurations.WriteTo(writer);
            }
            writer.WriteEndObject();
        }
        writer.WriteEndArray();
    }

    private static string NormalizeOutcome(string outcome, string phase)
    {
        if (outcome is "completed" or "failed" or "cancelled") return outcome;
        return phase switch
        {
            "completed" => "completed",
            "cancelled" => "cancelled",
            "failed" or "failed_reclaimed" => "failed",
            _ => "",
        };
    }

    private static bool MatchesScope(VerifyHistoryScope scope, string slotId, string primaryProjectPath, string repoBranchKey)
    {
        if (scope.IsAll) return true;
        if (scope.SlotId is { Length: > 0 } targetSlot)
            return string.Equals(slotId, targetSlot, StringComparison.OrdinalIgnoreCase);
        if (scope.PrimaryProjectPath is { Length: > 0 } targetPath && primaryProjectPath.Length > 0)
            return string.Equals(primaryProjectPath, targetPath, StringComparison.OrdinalIgnoreCase);
        if (primaryProjectPath.Length == 0 && scope.ProjectName is { Length: > 0 } targetName && repoBranchKey.Length > 0)
        {
            var branchProject = repoBranchKey.Split(':', 2)[0];
            return string.Equals(branchProject, targetName, StringComparison.OrdinalIgnoreCase);
        }
        return false;
    }

    private static bool MatchesKind(string kind, string verifyKind, string capability) => kind switch
    {
        "" or "all" => true,
        "script_no_cli" => false,
        "compile" => string.Equals(verifyKind, "compile", StringComparison.OrdinalIgnoreCase),
        "editmode" => string.Equals(verifyKind, "editmode", StringComparison.OrdinalIgnoreCase)
            || ((string.Equals(verifyKind, "test", StringComparison.OrdinalIgnoreCase)
                || string.Equals(verifyKind, "stages", StringComparison.OrdinalIgnoreCase))
                && !string.Equals(capability, "gui", StringComparison.OrdinalIgnoreCase)),
        "playmode" => string.Equals(verifyKind, "playmode", StringComparison.OrdinalIgnoreCase)
            || ((string.Equals(verifyKind, "test", StringComparison.OrdinalIgnoreCase)
                || string.Equals(verifyKind, "stages", StringComparison.OrdinalIgnoreCase))
                && string.Equals(capability, "gui", StringComparison.OrdinalIgnoreCase)),
        "script" => string.Equals(verifyKind, "script", StringComparison.OrdinalIgnoreCase),
        _ => false,
    };

    private static bool MatchesOutcome(string filter, string normalizedOutcome) => filter switch
    {
        "" or "all" or "finished" => true,
        _ => string.Equals(filter, normalizedOutcome, StringComparison.OrdinalIgnoreCase),
    };

    private static bool MatchesDay(string filter, string dayKey) =>
        string.IsNullOrWhiteSpace(filter) || string.Equals(filter, "all", StringComparison.OrdinalIgnoreCase)
            || string.Equals(filter, dayKey, StringComparison.Ordinal);

    private static bool MatchesQuery(Row row, string query) =>
        row.DisplayName.Contains(query, StringComparison.OrdinalIgnoreCase)
        || row.Task.Contains(query, StringComparison.OrdinalIgnoreCase)
        || row.SubmissionId.Contains(query, StringComparison.OrdinalIgnoreCase)
        || row.SlotId.Contains(query, StringComparison.OrdinalIgnoreCase)
        || row.SlotLabel.Contains(query, StringComparison.OrdinalIgnoreCase)
        || row.Source.Contains(query, StringComparison.OrdinalIgnoreCase)
        || row.SourceTaskId.Contains(query, StringComparison.OrdinalIgnoreCase)
        || row.Error.Contains(query, StringComparison.OrdinalIgnoreCase)
        || row.ReasonCode.Contains(query, StringComparison.OrdinalIgnoreCase)
        || row.VerifyKind.Contains(query, StringComparison.OrdinalIgnoreCase)
        || (row.LandedChangeset is { } lcs && string.Create(CultureInfo.InvariantCulture, $"cs:{lcs}").Contains(query, StringComparison.OrdinalIgnoreCase))
        || (row.BaseChangeset is { } bcs && string.Create(CultureInfo.InvariantCulture, $"cs:{bcs}").Contains(query, StringComparison.OrdinalIgnoreCase));

    private static string ResolveSlotLabel(string slotId, string repoBranchKey, string capability, Dictionary<string, string> slotLabels)
    {
        if (slotId.Length > 0 && slotLabels.TryGetValue(slotId, out var label)) return label;
        if (slotId.Length > 0) return slotId;
        var project = repoBranchKey.Split(':', 2)[0];
        if (project == "ZGSProject_5") project = "P5";
        var role = capability switch { "gui" => "GUI", "headless" => "无头", _ => "验证池" };
        return (project + " " + role).Trim();
    }

    private static string BuildSource(JsonElement owner, bool verifyOnly, int? landedChangeset)
    {
        var agent = RouterJson.Text(owner, "agent").Trim();
        var title = RouterJson.Text(owner, "title").Trim();
        if (agent.Length > 0 && title.Length > 0) return $"{agent} · {title}";
        if (agent.Length > 0) return agent;
        if (title.Length > 0) return $"验证池 · {title}";
        if (verifyOnly) return "验证池 · 仅验";
        if (landedChangeset is { } cs) return string.Create(CultureInfo.InvariantCulture, $"验证池 · cs:{cs}");
        return "验证池";
    }

    private static string NormalizeRowKind(string verifyKind, string capability) => verifyKind.ToLowerInvariant() switch
    {
        "compile" => "compile",
        "editmode" => "editmode",
        "playmode" => "playmode",
        "script" => "script",
        "test" or "stages" => string.Equals(capability, "gui", StringComparison.OrdinalIgnoreCase) ? "playmode" : "editmode",
        _ => "verify",
    };

    private static string MapFailureClass(string reasonCode) => reasonCode.ToLowerInvariant() switch
    {
        "compile_failed" => "compile_failed",
        "verification_failed" => "verification_failed",
        "candidate_base_drift" => "candidate_base_drift",
        "preflight_failed" => "preflight_failed",
        "slot_dirty" or "dirty_blocked" => "slot_dirty",
        "slot_reclaim_failed" => "slot_reclaim_failed",
        "execution_timeout" or "timeout" => "execution_timeout",
        _ => "",
    };

    private static string NormalizePath(string path) =>
        string.IsNullOrWhiteSpace(path) ? "" : path.Trim().Replace('\\', '/').TrimEnd('/');
}

public sealed partial class RouterMonitorClient
{
    private static readonly TimeSpan HistoryPageDeadline = TimeSpan.FromSeconds(15);

    private readonly record struct VerifyHistoryReadResult(bool NotConfigured, JsonElement Payload);

    private async Task<VerifyHistoryReadResult> ReadVerifyHistoryAsync(
        VerifyHistoryScope scope,
        string kind,
        string outcome,
        string day,
        string query,
        int offset,
        int limit,
        bool verifyConfiguredLocked,
        CancellationToken cancellationToken)
    {
        var scopeVal = scope.ToQueryValue();
        if (scopeVal.Length == 0)
            throw new InvalidDataException("Invalid Verify history scope.");
        var trimmed = query.Length > 160 ? query[..160] : query;
        var payload = await ReadAsync(
            $"api/verify/history?scope={Escape(scopeVal)}&category={Escape(kind)}&outcome={Escape(outcome)}"
            + $"&day={Escape(day)}&query={Escape(trimmed)}&offset={Math.Max(0, offset)}&limit={PageLimit(limit)}",
            cancellationToken).ConfigureAwait(false);
        if (payload.ValueKind != JsonValueKind.Object)
            throw new InvalidDataException("Invalid Verify history response.");
        if (RouterJson.Boolean(payload, "warming"))
            throw new InvalidDataException("Verify history is warming.");
        if (VerifyHistory.IsVerifyHistoryNotConfigured(payload))
        {
            if (!verifyConfiguredLocked)
                return new(NotConfigured: true, payload);
            throw new InvalidDataException("Verify history unavailable.");
        }
        if (!RouterJson.Boolean(payload, "available"))
            throw new InvalidDataException("Verify history unavailable.");
        var totalNum = RouterJson.Number(payload, "total");
        if (totalNum is not >= 0 || Math.Truncate(totalNum.Value) != totalNum.Value
            || RouterJson.Field(payload, "items").ValueKind != JsonValueKind.Array)
            throw new InvalidDataException("Invalid Verify history payload.");
        var returnedOffset = RouterJson.Integer(payload, "offset");
        var totalInt = (int)totalNum.Value;
        var itemCount = RouterJson.Field(payload, "items").GetArrayLength();
        if (returnedOffset != offset || (offset < totalInt && limit > 0 && itemCount == 0))
            throw new InvalidDataException("Short or misaligned Verify history page.");
        return new(NotConfigured: false, payload);
    }

    private async Task<VerifyHistoryReadResult?> TryReadPrimaryVerifyHistoryAsync(
        VerifyHistoryScope scope,
        string kind,
        string outcome,
        string day,
        string query,
        int limit,
        bool verifyConfiguredLocked,
        CancellationToken cancellationToken)
    {
        if (scope.ToQueryValue().Length == 0) return null;
        try
        {
            return await ReadVerifyHistoryAsync(scope, kind, outcome, day, query, 0, limit, verifyConfiguredLocked, cancellationToken).ConfigureAwait(false);
        }
        catch (Exception error) when (!cancellationToken.IsCancellationRequested
            && error is HttpRequestException or OperationCanceledException or JsonException or InvalidDataException or IOException)
        {
            return null;
        }
    }

    private static bool IsSameVerifyHistoryChunk(JsonElement baseline, JsonElement chunk) =>
        RouterJson.Integer(baseline, "total") == RouterJson.Integer(chunk, "total")
        && VerifyHistory.IsSameVerifyHistoryVersion(baseline, chunk);

    private static List<JsonElement> MergeTwoSorted(IEnumerable<JsonElement> first, IEnumerable<JsonElement> second, int skip, int take)
    {
        var combined = new List<JsonElement>();
        combined.AddRange(first);
        combined.AddRange(second);
        combined.Sort(VerifyHistory.CompareJsonRows);
        return combined.Skip(Math.Max(0, skip)).Take(take).ToList();
    }

    public Task<JsonElement> HistoryPageAsync(
        RouterSnapshot snapshot,
        string kind,
        string outcome,
        string day,
        string query,
        int offset,
        CancellationToken cancellationToken = default,
        int limit = 25) =>
        HistoryPageAsync(snapshot, kind, outcome, day, query, offset, cancellationToken, limit, slotRegistry: null, verifyConfiguredLocked: false);

    public Task<JsonElement> HistoryPageAsync(
        RouterSnapshot snapshot,
        string kind,
        string outcome,
        string day,
        string query,
        int offset,
        CancellationToken cancellationToken,
        int limit,
        VerifySlotRegistry? slotRegistry) =>
        HistoryPageAsync(snapshot, kind, outcome, day, query, offset, cancellationToken, limit, slotRegistry, verifyConfiguredLocked: false);

    public async Task<JsonElement> HistoryPageAsync(
        RouterSnapshot snapshot,
        string kind,
        string outcome,
        string day,
        string query,
        int offset,
        CancellationToken cancellationToken,
        int limit,
        VerifySlotRegistry? slotRegistry,
        bool verifyConfiguredLocked)
    {
        offset = Math.Max(0, offset);
        limit = PageLimit(limit);
        var scope = VerifyHistory.ResolveScope(snapshot, snapshot.ProjectKey, slotRegistry);
        var effectiveConfiguredLocked = verifyConfiguredLocked
            || snapshot.EffectiveVerifyOutcome == VerifyFetchOutcome.Ok
            || VerifyQueue.IsExplicitlyConfigured(snapshot.VerifyOverview);

        // Single authoritative source: when the monitor supports verify-history, never silently fall back
        // to the 30-item overview.recent preview on failure; propagate the error so callers keep their last committed view.
        if (snapshot.SupportsVerifyHistory)
        {
            if (scope.ToQueryValue().Length == 0)
                return await HistoryAsync(snapshot.ProjectKey, kind, outcome, day, query, offset, cancellationToken, limit).ConfigureAwait(false);
            return await ServerVerifyHistoryPageAsync(snapshot.ProjectKey, scope, kind, outcome, day, query, offset, limit, effectiveConfiguredLocked, cancellationToken).ConfigureAwait(false);
        }

        // Legacy monitor with verify-overview only (no verify-history endpoint): bounded overview.recent compatibility path.
        if (!snapshot.SupportsVerifyOverview)
            return await HistoryAsync(snapshot.ProjectKey, kind, outcome, day, query, offset, cancellationToken, limit).ConfigureAwait(false);

        var now = DateTimeOffset.UtcNow;
        var allDayVerify = VerifyHistory.Read(
            snapshot.VerifyOverview, now, scope, kind, outcome, "all", query, includeSlotPrefix: scope.SlotId is null);
        if (allDayVerify.Count == 0)
            return await HistoryAsync(snapshot.ProjectKey, kind, outcome, day, query, offset, cancellationToken, limit).ConfigureAwait(false);

        var filteredVerify = VerifyHistory.FilterDay(allDayVerify, day);
        if (filteredVerify.Count == 0)
        {
            var directOnly = await HistoryAsync(snapshot.ProjectKey, kind, outcome, day, query, offset, cancellationToken, limit).ConfigureAwait(false);
            return VerifyHistory.MergePage(directOnly, filteredVerify, allDayVerify, offset, limit);
        }

        var directStart = Math.Max(0, offset - filteredVerify.Count);
        var needed = (offset - directStart) + limit;
        var firstSize = Math.Min(100, needed);
        var firstDirect = await HistoryAsync(snapshot.ProjectKey, kind, outcome, day, query, directStart, cancellationToken, firstSize).ConfigureAwait(false);
        var directTotal = RouterJson.Integer(firstDirect, "total");
        var directRows = new List<JsonElement>(Math.Min(needed, Math.Max(0, directTotal - directStart)));
        if (directStart < directTotal && RouterJson.Integer(firstDirect, "offset") == directStart)
        {
            directRows.AddRange(RouterJson.Rows(firstDirect, "items"));
            while (directRows.Count < needed && directStart + directRows.Count < directTotal)
            {
                var nextOffset = directStart + directRows.Count;
                var nextSize = Math.Min(100, needed - directRows.Count);
                var chunk = await HistoryAsync(snapshot.ProjectKey, kind, outcome, day, query, nextOffset, cancellationToken, nextSize).ConfigureAwait(false);
                if (RouterJson.Integer(chunk, "offset") != nextOffset) break;
                var rows = RouterJson.Rows(chunk, "items").ToArray();
                if (rows.Length == 0) break;
                directRows.AddRange(rows);
            }
        }
        return VerifyHistory.MergePage(firstDirect, filteredVerify, allDayVerify, offset, limit, directRows, directStart);
    }

    private async Task<JsonElement> ServerVerifyHistoryPageAsync(
        string projectKey,
        VerifyHistoryScope scope,
        string kind,
        string outcome,
        string day,
        string query,
        int offset,
        int limit,
        bool verifyConfiguredLocked,
        CancellationToken cancellationToken)
    {
        using var pageDeadline = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        pageDeadline.CancelAfter(HistoryPageDeadline);
        var pageToken = pageDeadline.Token;

        for (var attempt = 0; attempt < 2; attempt++)
        {
            pageToken.ThrowIfCancellationRequested();
            if (offset == 0)
            {
                var directTask = HistoryAsync(projectKey, kind, outcome, day, query, 0, pageToken, limit);
                var verifyTask = ReadVerifyHistoryAsync(scope, kind, outcome, day, query, 0, limit, verifyConfiguredLocked, pageToken);
                await Task.WhenAll(directTask, verifyTask).ConfigureAwait(false);
                var directPage = await directTask.ConfigureAwait(false);
                var verifyResult = await verifyTask.ConfigureAwait(false);
                if (verifyResult.NotConfigured) return directPage;
                var verifyPage = verifyResult.Payload;
                if (RouterJson.Integer(verifyPage, "total") == 0 && !RouterJson.Rows(verifyPage, "days").Any())
                {
                    if (!VerifyHistory.HasVerifyHistoryMetadata(verifyPage)) return directPage;
                    return VerifyHistory.MergeServerPages(directPage, verifyPage, 0, limit, RouterJson.Rows(directPage, "items").Take(limit).ToArray());
                }
                var mergedItems = MergeTwoSorted(RouterJson.Rows(verifyPage, "items"), RouterJson.Rows(directPage, "items"), 0, limit);
                return VerifyHistory.MergeServerPages(directPage, verifyPage, 0, limit, mergedItems);
            }

            var verifyOffsetTask = ReadVerifyHistoryAsync(scope, kind, outcome, day, query, offset, limit, verifyConfiguredLocked, pageToken);
            var directHeadTask = HistoryAsync(projectKey, kind, outcome, day, query, 0, pageToken, 1);
            await Task.WhenAll(verifyOffsetTask, directHeadTask).ConfigureAwait(false);
            var verifyAtOffsetResult = await verifyOffsetTask.ConfigureAwait(false);
            var directHead = await directHeadTask.ConfigureAwait(false);
            if (verifyAtOffsetResult.NotConfigured)
                return await HistoryAsync(projectKey, kind, outcome, day, query, offset, pageToken, limit).ConfigureAwait(false);
            var verifyAtOffset = verifyAtOffsetResult.Payload;

            var verifyTotal = RouterJson.Integer(verifyAtOffset, "total");
            var directTotal = RouterJson.Integer(directHead, "total");
            var combinedTotal = checked(verifyTotal + directTotal);
            if (verifyTotal == 0)
            {
                var directPage = await HistoryAsync(projectKey, kind, outcome, day, query, offset, pageToken, limit).ConfigureAwait(false);
                if (!RouterJson.Rows(verifyAtOffset, "days").Any() && !VerifyHistory.HasVerifyHistoryMetadata(verifyAtOffset))
                    return directPage;
                return VerifyHistory.MergeServerPages(directPage, verifyAtOffset, offset, limit, RouterJson.Rows(directPage, "items").Take(limit).ToArray());
            }
            if (directTotal == 0)
            {
                var items = RouterJson.Rows(verifyAtOffset, "items").Take(limit).ToArray();
                return VerifyHistory.MergeServerPages(directHead, verifyAtOffset, offset, limit, items);
            }
            if (offset >= combinedTotal)
                return VerifyHistory.MergeServerPages(directHead, verifyAtOffset, offset, limit, []);

            var anyVerifyStale = RouterJson.Boolean(verifyAtOffset, "stale");
            var directFirst = RouterJson.Rows(directHead, "items").FirstOrDefault();
            var verifyLastResult = await ReadVerifyHistoryAsync(scope, kind, outcome, day, query, verifyTotal - 1, 1, verifyConfiguredLocked, pageToken).ConfigureAwait(false);
            if (verifyLastResult.NotConfigured || !IsSameVerifyHistoryChunk(verifyAtOffset, verifyLastResult.Payload))
                continue;
            anyVerifyStale |= RouterJson.Boolean(verifyLastResult.Payload, "stale");
            var verifyLast = RouterJson.Rows(verifyLastResult.Payload, "items").FirstOrDefault();
            if (directFirst.ValueKind == JsonValueKind.Object && verifyLast.ValueKind == JsonValueKind.Object
                && VerifyHistory.CompareJsonRows(verifyLast, directFirst) <= 0)
            {
                var pageItems = new List<JsonElement>(limit);
                if (offset < verifyTotal)
                    pageItems.AddRange(RouterJson.Rows(verifyAtOffset, "items").Take(limit));
                var remaining = limit - pageItems.Count;
                if (remaining > 0)
                {
                    var directOff = Math.Max(0, offset - verifyTotal);
                    if (directOff < directTotal)
                    {
                        var directSlice = await HistoryAsync(projectKey, kind, outcome, day, query, directOff, pageToken, remaining).ConfigureAwait(false);
                        if (RouterJson.Integer(directSlice, "offset") != directOff
                            || RouterJson.Integer(directSlice, "total") != directTotal)
                            continue;
                        pageItems.AddRange(RouterJson.Rows(directSlice, "items").Take(remaining));
                    }
                }
                return VerifyHistory.MergeServerPages(directHead, verifyAtOffset, offset, limit, pageItems, forceVerifyStale: anyVerifyStale);
            }

            // Interleaved timestamps across both engines: gather bounded linear O(N) prefixes under a shared snapshotVersion/revision check.
            var target = checked(offset + limit);
            var verifyPrefix = new List<JsonElement>(Math.Min(target, verifyTotal));
            var consistent = true;
            while (verifyPrefix.Count < target && verifyPrefix.Count < verifyTotal)
            {
                pageToken.ThrowIfCancellationRequested();
                var chunkSize = Math.Min(100, target - verifyPrefix.Count);
                var chunkResult = await ReadVerifyHistoryAsync(scope, kind, outcome, day, query, verifyPrefix.Count, chunkSize, verifyConfiguredLocked, pageToken).ConfigureAwait(false);
                if (chunkResult.NotConfigured || !IsSameVerifyHistoryChunk(verifyAtOffset, chunkResult.Payload))
                {
                    consistent = false;
                    break;
                }
                anyVerifyStale |= RouterJson.Boolean(chunkResult.Payload, "stale");
                var rows = RouterJson.Rows(chunkResult.Payload, "items").ToArray();
                if (rows.Length == 0) { consistent = false; break; }
                verifyPrefix.AddRange(rows);
            }
            if (!consistent) continue;

            var (directPrefix, directConsistent) = await ReadDirectHistoryPrefixAsync(
                projectKey, kind, outcome, day, query, Math.Min(target, directTotal), pageToken).ConfigureAwait(false);
            if (!directConsistent) continue;
            var interleaved = MergeTwoSorted(verifyPrefix, directPrefix, offset, limit);
            return VerifyHistory.MergeServerPages(directHead, verifyAtOffset, offset, limit, interleaved, forceVerifyStale: anyVerifyStale);
        }

        throw new InvalidDataException("Verify history revision changed during pagination.");
    }

    public Task<(JsonElement Page, JsonElement? ProjectHistory)> OverviewHistoryPageAsync(
        RouterSnapshot snapshot,
        string primaryProject,
        string kind,
        string outcome,
        string day,
        string query,
        int limit,
        CancellationToken cancellationToken = default) =>
        OverviewHistoryPageAsync(snapshot, primaryProject, kind, outcome, day, query, limit, cancellationToken, slotRegistry: null, verifyConfiguredLocked: false);

    public Task<(JsonElement Page, JsonElement? ProjectHistory)> OverviewHistoryPageAsync(
        RouterSnapshot snapshot,
        string primaryProject,
        string kind,
        string outcome,
        string day,
        string query,
        int limit,
        CancellationToken cancellationToken,
        VerifySlotRegistry? slotRegistry) =>
        OverviewHistoryPageAsync(snapshot, primaryProject, kind, outcome, day, query, limit, cancellationToken, slotRegistry, verifyConfiguredLocked: false);

    public async Task<(JsonElement Page, JsonElement? ProjectHistory)> OverviewHistoryPageAsync(
        RouterSnapshot snapshot,
        string primaryProject,
        string kind,
        string outcome,
        string day,
        string query,
        int limit,
        CancellationToken cancellationToken,
        VerifySlotRegistry? slotRegistry,
        bool verifyConfiguredLocked)
    {
        limit = PageLimit(limit);
        var effectiveConfiguredLocked = verifyConfiguredLocked
            || snapshot.EffectiveVerifyOutcome == VerifyFetchOutcome.Ok
            || VerifyQueue.IsExplicitlyConfigured(snapshot.VerifyOverview);

        if (snapshot.SupportsVerifyHistory)
        {
            using var pageDeadline = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
            pageDeadline.CancelAfter(HistoryPageDeadline);
            var pageToken = pageDeadline.Token;

            var primaryScope = VerifyHistory.ResolveScope(snapshot, primaryProject, slotRegistry);
            var needsPrimaryVerify = primaryScope.ToQueryValue().Length > 0;
            var overviewTask = OverviewHistoryAsync(primaryProject, kind, outcome, day, query, limit, pageToken);
            var allVerifyTask = ReadVerifyHistoryAsync(VerifyHistoryScope.All, kind, outcome, day, query, 0, limit, effectiveConfiguredLocked, pageToken);
            var primaryVerifyTask = needsPrimaryVerify
                ? TryReadPrimaryVerifyHistoryAsync(primaryScope, kind, outcome, day, query, limit, effectiveConfiguredLocked, pageToken)
                : Task.FromResult<VerifyHistoryReadResult?>(null);

            await Task.WhenAll(overviewTask, allVerifyTask, primaryVerifyTask).ConfigureAwait(false);
            var (allPageSrv, primaryHistorySrv) = await overviewTask.ConfigureAwait(false);
            var allVerifyResult = await allVerifyTask.ConfigureAwait(false);
            var primaryVerifyOpt = await primaryVerifyTask.ConfigureAwait(false);

            if (allVerifyResult.NotConfigured)
                return (allPageSrv, primaryHistorySrv);

            var allVerify = allVerifyResult.Payload;
            if (RouterJson.Integer(allVerify, "total") > 0 || RouterJson.Rows(allVerify, "days").Any())
            {
                var mergedAllItems = MergeTwoSorted(RouterJson.Rows(allVerify, "items"), RouterJson.Rows(allPageSrv, "items"), 0, limit);
                allPageSrv = VerifyHistory.MergeServerPages(allPageSrv, allVerify, 0, limit, mergedAllItems);
            }
            else if (VerifyHistory.HasVerifyHistoryMetadata(allVerify))
            {
                allPageSrv = VerifyHistory.MergeServerPages(allPageSrv, allVerify, 0, limit, RouterJson.Rows(allPageSrv, "items").Take(limit).ToArray());
            }

            if (primaryHistorySrv is { } primaryPageSrv && needsPrimaryVerify)
            {
                // Prevent cache pollution: require a complete, non-stale primary Verify response
                // whose snapshotVersion/revision matches the all-projects Verify response.
                if (primaryVerifyOpt is not { NotConfigured: false } primaryVerifyResult
                    || RouterJson.Boolean(primaryVerifyResult.Payload, "stale")
                    || !VerifyHistory.IsSameVerifyHistoryVersion(allVerify, primaryVerifyResult.Payload))
                {
                    primaryHistorySrv = null;
                }
                else
                {
                    var primaryVerify = primaryVerifyResult.Payload;
                    if (RouterJson.Integer(primaryVerify, "total") > 0 || RouterJson.Rows(primaryVerify, "days").Any())
                    {
                        var mergedPrimaryItems = MergeTwoSorted(RouterJson.Rows(primaryVerify, "items"), RouterJson.Rows(primaryPageSrv, "items"), 0, limit);
                        primaryHistorySrv = VerifyHistory.MergeServerPages(primaryPageSrv, primaryVerify, 0, limit, mergedPrimaryItems);
                    }
                    else if (VerifyHistory.HasVerifyHistoryMetadata(primaryVerify))
                    {
                        primaryHistorySrv = VerifyHistory.MergeServerPages(primaryPageSrv, primaryVerify, 0, limit, RouterJson.Rows(primaryPageSrv, "items").Take(limit).ToArray());
                    }
                }
            }
            return (allPageSrv, primaryHistorySrv);
        }

        var (allPage, primaryHistory) = await OverviewHistoryAsync(primaryProject, kind, outcome, day, query, limit, cancellationToken).ConfigureAwait(false);
        if (!snapshot.SupportsVerifyOverview)
            return (allPage, primaryHistory);

        var now = DateTimeOffset.UtcNow;
        if (!VerifyQueue.Available(snapshot.VerifyOverview, now))
            return (allPage, primaryHistory);

        var allVerifyAllDays = VerifyHistory.Read(
            snapshot.VerifyOverview, now, VerifyHistoryScope.All, kind, outcome, "all", query, includeSlotPrefix: true);
        if (allVerifyAllDays.Count > 0)
        {
            var allVerifyFiltered = VerifyHistory.FilterDay(allVerifyAllDays, day);
            allPage = VerifyHistory.MergePage(allPage, allVerifyFiltered, allVerifyAllDays, offset: 0, limit: limit);
        }

        if (primaryHistory is { } primaryPage)
        {
            var primaryScope = VerifyHistory.ResolveScope(snapshot, primaryProject, slotRegistry);
            var primaryVerifyAllDays = VerifyHistory.Read(
                snapshot.VerifyOverview, now, primaryScope, kind, outcome, "all", query, includeSlotPrefix: primaryScope.SlotId is null);
            if (primaryVerifyAllDays.Count > 0)
            {
                var primaryVerifyFiltered = VerifyHistory.FilterDay(primaryVerifyAllDays, day);
                primaryHistory = VerifyHistory.MergePage(primaryPage, primaryVerifyFiltered, primaryVerifyAllDays, offset: 0, limit: limit);
            }
        }

        return (allPage, primaryHistory);
    }
}
