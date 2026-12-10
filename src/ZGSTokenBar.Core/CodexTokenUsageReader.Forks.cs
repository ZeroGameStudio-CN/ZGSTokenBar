using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ZGSTokenBar.Core;

public sealed partial class CodexTokenUsageReader
{
    private Dictionary<string, CodexForkBaseline> ResolveForkBaselines(
        IReadOnlyDictionary<string, FileInfo> candidates,
        DateTimeOffset now,
        CancellationToken cancellationToken)
    {
        var resolved = new Dictionary<string, CodexForkBaseline>(StringComparer.Ordinal);
        var sessionFiles = candidates.Values
            .Select(file => (SessionId: SessionIdFromFileName(file.Name), File: file))
            .Where(item => item.SessionId is not null)
            .GroupBy(item => item.SessionId!, StringComparer.OrdinalIgnoreCase)
            .ToDictionary(
                group => group.Key,
                group => group.OrderByDescending(item => item.File.Length).First().File,
                StringComparer.OrdinalIgnoreCase);
        var requestsByParent = new Dictionary<string, List<CodexForkBaselineRequest>>(
            StringComparer.OrdinalIgnoreCase);

        foreach (var pair in candidates)
        {
            cancellationToken.ThrowIfCancellationRequested();
            _files.TryGetValue(pair.Key, out var previous);
            pair.Value.Refresh();
            var needsAccountingBaseline = previous is null
                || previous.AccountingVersion != CodexTokenUsageIndex.CurrentAccountingVersion
                || pair.Value.Length < previous.Length
                || !previous.HasTokenData
                || previous.InputTokens is null
                || previous.CachedInputTokens is null
                || previous.LastInputTokens is null
                || previous.LastCachedInputTokens is null;
            var needsSpendBaseline = previous is null
                || previous.SpendAccountingVersion
                    != CodexTokenUsageIndex.CurrentSpendAccountingVersion;
            if (!needsAccountingBaseline
                && needsSpendBaseline
                && ShouldPruneHistoricalSpend(
                    previous!.LatestLocalDate,
                    new DateTimeOffset(pair.Value.LastWriteTimeUtc, TimeSpan.Zero),
                    now,
                    TimeZoneInfo.Local))
            {
                continue;
            }
            if (!needsAccountingBaseline && !needsSpendBaseline) continue;

            CodexForkMetadata? metadata;
            try
            {
                metadata = ForkScanCache.Metadata(pair.Value, () => TryReadForkMetadata(pair.Value.FullName, now.AddMinutes(5), cancellationToken));
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException or JsonException)
            {
                continue;
            }
            if (metadata is null) continue;

            resolved[pair.Key] = new CodexForkBaseline(true, null);
            var replayBaseline = ForkScanCache.Replay(pair.Value, () => TryReadForkReplayBaseline(
                pair.Value.FullName,
                pair.Value.Length,
                cancellationToken));
            if (replayBaseline is not null)
            {
                resolved[pair.Key] = new CodexForkBaseline(true, replayBaseline);
                continue;
            }
            if (!sessionFiles.ContainsKey(metadata.ParentThreadId)) continue;
            if (!requestsByParent.TryGetValue(metadata.ParentThreadId, out var requests))
            {
                requests = [];
                requestsByParent[metadata.ParentThreadId] = requests;
            }
            requests.Add(new CodexForkBaselineRequest(pair.Key, metadata.ForkedAt));
        }

        foreach (var pair in requestsByParent)
        {
            cancellationToken.ThrowIfCancellationRequested();
            if (!sessionFiles.TryGetValue(pair.Key, out var parent)) continue;
            try
            {
                foreach (var baseline in ReadParentBaselines(parent, pair.Value, now, cancellationToken))
                {
                    resolved[baseline.Key] = new CodexForkBaseline(true, baseline.InheritedUsage);
                }
            }
            catch (Exception exception) when (exception is IOException or UnauthorizedAccessException or JsonException)
            {
                // Unresolved forks stay excluded and are retried on the next refresh.
            }
        }
        return resolved;
    }

    private static CodexTokenUsageEvent? TryReadForkReplayBaseline(
        string path,
        long length,
        CancellationToken cancellationToken)
    {
        var probeBytes = Math.Min(length, InitialTailBytes);
        while (probeBytes > 0)
        {
            var result = ScanForkReplayBoundary(path, length, probeBytes, cancellationToken);
            if (result.BoundaryFound && result.Baseline is not null) return result.Baseline;
            if (probeBytes >= length || probeBytes >= MaximumTailProbeBytes) return null;
            probeBytes = Math.Min(length, Math.Min(MaximumTailProbeBytes, probeBytes * 2));
        }
        return null;
    }

    private static (bool BoundaryFound, CodexTokenUsageEvent? Baseline) ScanForkReplayBoundary(
        string path,
        long length,
        long probeBytes,
        CancellationToken cancellationToken)
    {
        using var stream = new FileStream(
            path,
            FileMode.Open,
            FileAccess.Read,
            FileShare.ReadWrite | FileShare.Delete,
            64 * 1024,
            FileOptions.SequentialScan);
        var start = Math.Max(0, length - probeBytes);
        stream.Seek(start, SeekOrigin.Begin);
        using var reader = new StreamReader(stream, Encoding.UTF8, true, 64 * 1024, leaveOpen: false);
        if (start > 0) reader.ReadLine();

        CodexTokenUsageEvent? baseline = null;
        while (reader.ReadLine() is { } line)
        {
            cancellationToken.ThrowIfCancellationRequested();
            if (line.Length > MaximumLineBytes) continue;
            if (line.Contains("\"inter_agent_communication_metadata\"", StringComparison.Ordinal))
            {
                try
                {
                    using var document = JsonDocument.Parse(line);
                    if (document.RootElement.TryGetProperty("type", out var type)
                        && type.GetString() == "inter_agent_communication_metadata")
                    {
                        return (true, baseline);
                    }
                }
                catch (JsonException)
                {
                    // Continue looking for a valid boundary marker.
                }
            }
            if (line.Contains("\"token_count\"", StringComparison.Ordinal)
                && TryParseLine(line, out var item))
            {
                baseline = item;
            }
        }
        return (false, null);
    }

    private static IReadOnlyList<(string Key, CodexTokenUsageEvent? InheritedUsage)> ReadParentBaselines(
        FileInfo parent,
        IReadOnlyList<CodexForkBaselineRequest> requests,
        DateTimeOffset now,
        CancellationToken cancellationToken)
    {
        parent.Refresh();
        // A forked child that never records its own usage asks for the same parent baseline on
        // every refresh; the parent's ordered token events are cached by its size and write time.
        var events = ForkScanCache.ParentEvents(parent, () => ScanRange(parent.FullName, 0, parent.Length, false, cancellationToken)
            .Where(item => item.CapturedAt <= now.AddMinutes(5))
            .OrderBy(item => item.CapturedAt)
            .ToArray());
        var orderedRequests = requests.OrderBy(item => item.ForkedAt).ToArray();
        var resolved = new List<(string Key, CodexTokenUsageEvent? InheritedUsage)>(orderedRequests.Length);
        var eventIndex = 0;
        CodexTokenUsageEvent? inherited = null;
        foreach (var request in orderedRequests)
        {
            while (eventIndex < events.Length && events[eventIndex].CapturedAt <= request.ForkedAt)
            {
                inherited = events[eventIndex];
                eventIndex++;
            }
            resolved.Add((request.Key, inherited));
        }
        return resolved;
    }

    private static CodexForkMetadata? TryReadForkMetadata(
        string path,
        DateTimeOffset latestAllowed,
        CancellationToken cancellationToken)
    {
        using var stream = new FileStream(
            path,
            FileMode.Open,
            FileAccess.Read,
            FileShare.ReadWrite | FileShare.Delete);
        using var buffer = new MemoryStream(Math.Min(MaximumLineBytes, 64 * 1024));
        while (buffer.Length < MaximumLineBytes)
        {
            cancellationToken.ThrowIfCancellationRequested();
            var value = stream.ReadByte();
            if (value < 0 || value == '\n') break;
            buffer.WriteByte((byte)value);
        }
        if (buffer.Length == 0 || buffer.Length >= MaximumLineBytes) return null;

        using var document = JsonDocument.Parse(buffer.GetBuffer().AsMemory(0, (int)buffer.Length));
        var root = document.RootElement;
        if (!root.TryGetProperty("type", out var type)
            || type.GetString() != "session_meta"
            || !root.TryGetProperty("payload", out var payload)
            || payload.ValueKind != JsonValueKind.Object)
        {
            return null;
        }

        var parentThreadId = TryReadString(payload, "parent_thread_id")
            ?? TryReadString(payload, "forked_from_id")
            ?? TryReadNestedParentThreadId(payload);
        if (string.IsNullOrWhiteSpace(parentThreadId)) return null;

        var timestamp = TryReadString(payload, "timestamp")
            ?? TryReadString(root, "timestamp");
        if (!DateTimeOffset.TryParse(
                timestamp,
                CultureInfo.InvariantCulture,
                DateTimeStyles.AssumeUniversal | DateTimeStyles.AdjustToUniversal,
                out var forkedAt)
            || forkedAt > latestAllowed)
        {
            return null;
        }
        return new CodexForkMetadata(parentThreadId, forkedAt);
    }

    private static string? TryReadNestedParentThreadId(JsonElement payload)
    {
        if (!payload.TryGetProperty("source", out var source)
            || source.ValueKind != JsonValueKind.Object
            || !source.TryGetProperty("subagent", out var subagent)
            || subagent.ValueKind != JsonValueKind.Object
            || !subagent.TryGetProperty("thread_spawn", out var threadSpawn)
            || threadSpawn.ValueKind != JsonValueKind.Object)
        {
            return null;
        }
        return TryReadString(threadSpawn, "parent_thread_id");
    }

    private static string? TryReadString(JsonElement owner, string propertyName) =>
        owner.TryGetProperty(propertyName, out var value)
        && value.ValueKind == JsonValueKind.String
            ? value.GetString()
            : null;

    private static string? SessionIdFromFileName(string fileName)
    {
        var stem = Path.GetFileNameWithoutExtension(fileName);
        if (stem.Length < 36) return null;
        var candidate = stem[^36..];
        return Guid.TryParse(candidate, out _) ? candidate : null;
    }

    internal static string SessionFileKey(string fileName) =>
        Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(fileName))).ToLowerInvariant();
}

/// <summary>
/// Process-wide memo of fork-baseline reads. Readers are rebuilt on every ledger refresh, and
/// a fork child without token data of its own is re-resolved each time; these reads are pure
/// functions of the file's content, so they are cached by path, length and write time. Entries
/// also expire after a few minutes so time-dependent filters are re-applied eventually.
/// </summary>
internal static class ForkScanCache
{
    private const long TimeToLiveMs = 10 * 60_000;
    private const int MaximumEntries = 256;
    private static readonly object Gate = new();
    private static readonly Dictionary<string, Entry> Entries = new(StringComparer.OrdinalIgnoreCase);

    private sealed record Entry(long Length, long WriteTicks, long CachedAt, object? Value);

    internal static CodexForkMetadata? Metadata(FileInfo file, Func<CodexForkMetadata?> read) =>
        Get("m|", file, read);

    internal static CodexTokenUsageEvent? Replay(FileInfo file, Func<CodexTokenUsageEvent?> read) =>
        Get("r|", file, read);

    internal static CodexTokenUsageEvent[] ParentEvents(FileInfo file, Func<CodexTokenUsageEvent[]> read) =>
        Get("p|", file, read) ?? [];

    internal static void Clear()
    {
        lock (Gate) Entries.Clear();
    }

    private static T? Get<T>(string kind, FileInfo file, Func<T?> read) where T : class
    {
        var key = kind + file.FullName;
        var length = file.Length;
        var writeTicks = file.LastWriteTimeUtc.Ticks;
        var now = Environment.TickCount64;
        lock (Gate)
        {
            if (Entries.TryGetValue(key, out var hit)
                && hit.Length == length
                && hit.WriteTicks == writeTicks
                && now - hit.CachedAt < TimeToLiveMs)
                return (T?)hit.Value;
        }

        var value = read();
        lock (Gate)
        {
            if (Entries.Count >= MaximumEntries)
            {
                foreach (var stale in Entries.Where(pair => now - pair.Value.CachedAt >= TimeToLiveMs).Select(pair => pair.Key).ToArray())
                    Entries.Remove(stale);
                if (Entries.Count >= MaximumEntries) Entries.Clear();
            }
            Entries[key] = new Entry(length, writeTicks, now, value);
        }
        return value;
    }
}
