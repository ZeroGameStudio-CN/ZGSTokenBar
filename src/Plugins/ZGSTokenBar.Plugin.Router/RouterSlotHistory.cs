using System.Text.Json;

namespace ZGSTokenBar.Plugin.Router;

internal static class RouterSlotHistory
{
    private const long MaxTimestampMs = 253402300799999;
    private const int MaxRanges = 30_000;
    private const int MaxExamples = 8;
    private readonly record struct Edge(long At, int Project, bool Start);

    internal static JsonElement WithoutRanges(JsonElement page)
    {
        if (page.ValueKind != JsonValueKind.Object
            || !page.TryGetProperty("slotDetails", out var details)
            || details.ValueKind != JsonValueKind.Object
            || (!details.TryGetProperty("ranges", out _) && !details.TryGetProperty("startMs", out _)))
        {
            return page;
        }

        using var buffer = new MemoryStream(16384);
        using (var writer = new Utf8JsonWriter(buffer))
        {
            writer.WriteStartObject();
            foreach (var prop in page.EnumerateObject())
            {
                if (prop.Name != "slotDetails")
                {
                    prop.WriteTo(writer);
                    continue;
                }
                writer.WriteStartObject("slotDetails");
                foreach (var detail in details.EnumerateObject())
                {
                    if (detail.Name is "ranges" or "startMs") continue;
                    detail.WriteTo(writer);
                }
                writer.WriteEndObject();
            }
            writer.WriteEndObject();
        }
        using var document = JsonDocument.Parse(buffer.GetBuffer().AsMemory(0, (int)buffer.Length));
        return document.RootElement.Clone();
    }

    internal static void WriteCombined(Utf8JsonWriter writer, (string Project, JsonElement Details)[] projects)
    {
        // Older monitors provide daily totals without the intervals or matching requests.
        if (projects.Length == 0 || projects.Any(p =>
            RouterJson.Field(p.Details, "withoutCli").ValueKind != JsonValueKind.Array)) return;

        writer.WriteStartObject("slotDetails");
        writer.WriteStartArray("withoutCli");
        foreach (var example in projects.SelectMany(p => RouterJson.Rows(p.Details, "withoutCli")
                    .Where(row => row.ValueKind == JsonValueKind.Object).Select(row => (p.Project, Row: row)))
                .OrderByDescending(entry => RouterJson.Number(entry.Row, "createdAt"))
                .ThenBy(entry => RouterJson.Text(entry.Row, "id"), StringComparer.Ordinal).Take(MaxExamples))
        {
            writer.WriteStartObject();
            writer.WriteString("projectName", example.Project);
            foreach (var property in example.Row.EnumerateObject())
                if (property.Name is "id" or "task" or "createdLocal" or "outcome" or "occupiedSeconds") property.WriteTo(writer);
            writer.WriteEndObject();
        }
        writer.WriteEndArray();

        var edges = new List<Edge>();
        if (projects.Select((project, index) => ReadEdges(project.Details, index, edges)).All(ok => ok))
            WriteOverlap(writer, edges, projects);
        writer.WriteEndObject();
    }

    private static bool ReadEdges(JsonElement details, int project, List<Edge> edges)
    {
        var ranges = RouterJson.Field(details, "ranges");
        var first = RouterJson.Field(details, "startMs");
        if (ranges.ValueKind != JsonValueKind.Array || ranges.GetArrayLength() > MaxRanges * 2
            || first.ValueKind != JsonValueKind.Number || !first.TryGetInt64(out var end)
            || end < 0 || end > MaxTimestampMs) return false;

        var numbers = ranges.EnumerateArray();
        while (numbers.MoveNext())
        {
            var gap = numbers.Current;
            if (!numbers.MoveNext()) return false;
            var length = numbers.Current;
            if (gap.ValueKind != JsonValueKind.Number || !gap.TryGetInt64(out var gapMs) || gapMs < 0 || gapMs > MaxTimestampMs - end
                || length.ValueKind != JsonValueKind.Number || !length.TryGetInt64(out var lengthMs) || lengthMs <= 0) return false;
            var start = end + gapMs;
            if (lengthMs > MaxTimestampMs - start) return false;
            end = start + lengthMs;
            edges.Add(new(start, project, true));
            edges.Add(new(end, project, false));
        }
        return true;
    }

    private static void WriteOverlap(Utf8JsonWriter writer, List<Edge> edges, (string Project, JsonElement Details)[] projects)
    {
        // End before start at equal timestamps, including adjacent jobs on one Editor.
        edges.Sort((a, b) => a.At != b.At ? a.At.CompareTo(b.At) : a.Start.CompareTo(b.Start));
        var active = new HashSet<int>();
        var overlapping = new HashSet<int>();
        var previous = 0L;
        var wall = 0L;
        var parallel = 0L;
        var saved = 0L;
        foreach (var edge in edges)
        {
            var elapsed = edge.At - previous;
            if (active.Count > 0) wall += elapsed;
            if (active.Count > 1 && elapsed > 0)
            {
                parallel += elapsed;
                saved += (active.Count - 1L) * elapsed;
                overlapping.UnionWith(active);
            }
            if (edge.Start) active.Add(edge.Project); else active.Remove(edge.Project);
            previous = edge.At;
        }

        writer.WriteNumber("wallSeconds", wall / 1000d);
        writer.WriteNumber("parallelSeconds", parallel / 1000d);
        writer.WriteNumber("savedSeconds", saved / 1000d);
        writer.WriteStartArray("parallelProjects");
        foreach (var project in overlapping.Select(index => projects[index].Project).Order(StringComparer.OrdinalIgnoreCase))
            writer.WriteStringValue(project);
        writer.WriteEndArray();
    }
}
