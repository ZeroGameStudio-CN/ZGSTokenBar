using System.Text;
using System.Text.Json;

namespace ZGSTokenBar.Core;

public sealed partial class AppSettingsStore
{
    private T LoadProtectedDocument<T>(string path, Func<string, T> parse, Func<T> fallback)
    {
        try
        {
            var document = parse(ReadTextWithRetry(path));
            ClearWriteProtection(path);
            return document;
        }
        catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
        {
            ClearWriteProtection(path);
            return fallback();
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            ProtectWritePath(path);
            return fallback();
        }
        catch (UnsupportedFutureSchemaException)
        {
            PreserveCorruptFile(path);
            ProtectWritePath(path);
            return fallback();
        }
        catch (Exception exception) when (exception is JsonException or InvalidOperationException)
        {
            PreserveCorruptFile(path);
            return fallback();
        }
    }

    private void SaveProtectedJson(string path, string json, string busyMessage)
    {
        EnsureWritable(path, busyMessage);
        Directory.CreateDirectory(DataDirectory);
        if (!CredentialSupport.AtomicWrite(path, json)) throw new IOException(busyMessage);
    }

    public bool TryLoadCodexTokenUsageIndex(out CodexTokenUsageIndex index)
    {
        index = LoadCodexTokenUsageIndex();
        lock (_writeProtectionSync) return !_writeProtectedPaths.Contains(CodexTokenUsageIndexPath);
    }

    public CodexTokenUsageIndex LoadCodexTokenUsageIndex() =>
        LoadProtectedDocument(CodexTokenUsageIndexPath, ParseCodexTokenUsageIndex, static () => new CodexTokenUsageIndex());

    public void SaveCodexTokenUsageIndex(CodexTokenUsageIndex index)
    {
        index.SchemaVersion = CodexTokenUsageIndex.CurrentSchemaVersion;
        SaveProtectedJson(
            CodexTokenUsageIndexPath,
            JsonSerializer.Serialize(index, CompactLedgerJsonContext.CodexTokenUsageIndex),
            "Codex token usage index is busy. Please retry.");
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

    private static CodexTokenUsageIndex ParseCodexTokenUsageIndex(Stream utf8) =>
        ValidateCodexTokenUsageIndex(
            JsonSerializer.Deserialize(utf8, SettingsJsonContext.CodexTokenUsageIndex)
            ?? throw new JsonException("Invalid Codex token usage index."));

    private static CodexTokenUsageIndex ParseCodexTokenUsageIndex(string json) =>
        ValidateCodexTokenUsageIndex(
            JsonSerializer.Deserialize(json, SettingsJsonContext.CodexTokenUsageIndex)
            ?? throw new JsonException("Invalid Codex token usage index."));

    private static CodexTokenUsageIndex ValidateCodexTokenUsageIndex(CodexTokenUsageIndex index)
    {
        if (index.SchemaVersion > CodexTokenUsageIndex.CurrentSchemaVersion)
            throw new UnsupportedFutureSchemaException("Unsupported future Codex token usage index schema.");
        if (index.SchemaVersion < 1)
            throw new JsonException("Unsupported Codex token usage index schema.");
        if (index.HistoricalBaselineTokens is < 0
            || (index.HistoricalBaselineTokens is null) != (index.HistoricalBaselineAt is null))
            throw new JsonException("Invalid historical Token baseline.");
        index.Files ??= [];
        index.ConversationHistory ??= [];
        index.SchemaVersion = CodexTokenUsageIndex.CurrentSchemaVersion;
        return index;
    }

    public CodexQuotaTokenHistory LoadCodexQuotaTokenHistory() =>
        LoadProtectedDocument(CodexQuotaTokenHistoryPath, json =>
        {
            using var document = JsonDocument.Parse(json);
            var schemaVersion = document.RootElement.TryGetProperty("schemaVersion", out var schema) && schema.TryGetInt32(out var parsed) ? parsed : 1;
            if (schemaVersion > CodexQuotaTokenHistory.CurrentSchemaVersion)
                throw new UnsupportedFutureSchemaException("Unsupported future Codex quota token history schema.");
            if (schemaVersion != CodexQuotaTokenHistory.CurrentSchemaVersion)
                throw new JsonException("Unsupported Codex quota token history schema.");
            var history = JsonSerializer.Deserialize<CodexQuotaTokenHistory>(json, JsonOptions);
            return CodexQuotaTokenTracker.IsValidHistory(history) ? history! : throw new JsonException("Invalid Codex quota token history.");
        }, static () => new CodexQuotaTokenHistory());

    public void SaveCodexQuotaTokenHistory(CodexQuotaTokenHistory history)
    {
        if (!CodexQuotaTokenTracker.IsValidHistory(history))
            throw new ArgumentException("Invalid Codex quota token history.", nameof(history));
        history.SchemaVersion = CodexQuotaTokenHistory.CurrentSchemaVersion;
        SaveProtectedJson(
            CodexQuotaTokenHistoryPath,
            JsonSerializer.Serialize(history, JsonOptions),
            "Codex quota token history file is busy. Please retry.");
    }

    public CodexPlanChangeHistoryDocument LoadCodexPlanChangeHistory() =>
        LoadProtectedDocument(CodexPlanChangeHistoryPath, json =>
        {
            using var document = JsonDocument.Parse(json);
            var schemaVersion = document.RootElement.TryGetProperty("schemaVersion", out var schema) && schema.TryGetInt32(out var parsed) ? parsed : 0;
            if (schemaVersion > CodexPlanChangeHistoryDocument.CurrentSchemaVersion)
                throw new UnsupportedFutureSchemaException("Unsupported future Codex plan change history schema.");
            if (schemaVersion != CodexPlanChangeHistoryDocument.CurrentSchemaVersion)
                throw new JsonException("Unsupported Codex plan change history schema.");
            return JsonSerializer.Deserialize<CodexPlanChangeHistoryDocument>(json, JsonOptions)
                ?? throw new JsonException("Invalid Codex plan change history.");
        }, static () => new CodexPlanChangeHistoryDocument());

    public void SaveCodexPlanChangeHistory(CodexPlanChangeHistoryDocument history)
    {
        ArgumentNullException.ThrowIfNull(history);
        history.SchemaVersion = CodexPlanChangeHistoryDocument.CurrentSchemaVersion;
        var json = JsonSerializer.Serialize(history, JsonOptions);
        while (Encoding.UTF8.GetByteCount(json) > CodexPlanChangeHistory.MaximumFileBytes
            && CodexPlanChangeHistory.DropOldest(history))
        {
            json = JsonSerializer.Serialize(history, JsonOptions);
        }
        if (Encoding.UTF8.GetByteCount(json) > CodexPlanChangeHistory.MaximumFileBytes)
            throw new IOException("Codex plan change history exceeds its size limit.");
        SaveProtectedJson(
            CodexPlanChangeHistoryPath,
            json,
            "Codex plan change history file is busy. Please retry.");
    }
}
