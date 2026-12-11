using System.ComponentModel;
using System.Diagnostics;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using System.Text.RegularExpressions;

namespace ZGSTokenBar.Core;

public sealed partial class AppSettingsStore
{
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
        catch (UnsupportedFutureSchemaException)
        {
            PreserveCorruptFile(CodexTokenUsageIndexPath);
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
            if (schemaVersion > CodexQuotaTokenHistory.CurrentSchemaVersion)
            {
                throw new UnsupportedFutureSchemaException("Unsupported future Codex quota token history schema.");
            }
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
        catch (UnsupportedFutureSchemaException)
        {
            PreserveCorruptFile(CodexQuotaTokenHistoryPath);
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
            if (schemaVersion > CodexPlanChangeHistoryDocument.CurrentSchemaVersion)
                throw new UnsupportedFutureSchemaException("Unsupported future Codex plan change history schema.");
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
        catch (UnsupportedFutureSchemaException)
        {
            PreserveCorruptFile(CodexPlanChangeHistoryPath);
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
}
