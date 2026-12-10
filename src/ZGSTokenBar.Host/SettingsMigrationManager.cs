using System.Text.Json;

namespace ZGSTokenBar.Host;

public sealed record MigrationStatus(
    int CurrentSchemaVersion,
    bool SettingsExists,
    int? DetectedSchemaVersion,
    bool V1BackupExists,
    bool V2RollbackExists,
    bool V3BackupExists);

public sealed class SettingsMigrationManager
{
    private readonly string _dataRoot;
    private readonly string _settingsPath;

    public SettingsMigrationManager(string dataRoot)
    {
        _dataRoot = Path.GetFullPath(dataRoot);
        _settingsPath = Path.Combine(_dataRoot, "settings.json");
    }

    public MigrationStatus Status() =>
        new(
            2,
            File.Exists(_settingsPath),
            DetectSchema(_settingsPath),
            File.Exists(_settingsPath + ".v1.bak"),
            File.Exists(_settingsPath + ".v2.rollback"),
            File.Exists(_settingsPath + ".v3.bak"));

    public MigrationStatus RestoreV1()
    {
        Directory.CreateDirectory(_dataRoot);
        using var writeLock = AcquireWriteLock(_settingsPath)
            ?? throw new IOException("Settings file is busy. Please retry.");
        var backup = _settingsPath + ".v1.bak";
        if (!IsValidV1(backup)) throw new InvalidDataException("Invalid v1 backup.");
        var rollback = _settingsPath + ".v2.rollback";
        if (File.Exists(_settingsPath)
            && (!File.Exists(rollback) || DetectSchema(_settingsPath) is > 1))
        {
            AtomicCopy(_settingsPath, rollback);
        }
        AtomicCopy(backup, _settingsPath);
        return Status();
    }

    public static bool IsValidV1(string path)
    {
        try
        {
            using var document = JsonDocument.Parse(File.ReadAllBytes(path));
            return document.RootElement.ValueKind is JsonValueKind.Object
                && (!document.RootElement.TryGetProperty("schemaVersion", out var schema)
                    || schema.ValueKind is JsonValueKind.Number && schema.GetInt32() == 1);
        }
        catch
        {
            return false;
        }
    }

    private static int? DetectSchema(string path)
    {
        try
        {
            using var document = JsonDocument.Parse(File.ReadAllBytes(path));
            return document.RootElement.TryGetProperty("schemaVersion", out var schema)
                && schema.TryGetInt32(out var value)
                    ? value
                    : 1;
        }
        catch
        {
            return null;
        }
    }

    private static FileStream? AcquireWriteLock(string path)
    {
        var lockPath = Path.Combine(Path.GetDirectoryName(path)!, $".{Path.GetFileName(path)}.wmt.lock");
        for (var attempt = 0; attempt < 40; attempt++)
        {
            try
            {
                var stream = new FileStream(lockPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
                if (!OperatingSystem.IsWindows())
                {
                    File.SetUnixFileMode(lockPath, UnixFileMode.UserRead | UnixFileMode.UserWrite);
                }
                return stream;
            }
            catch (IOException) when (attempt < 39)
            {
                Thread.Sleep(25);
            }
        }
        return null;
    }

    private static void AtomicCopy(string source, string destination)
    {
        var temporary = destination + $".tmp-{Guid.NewGuid():N}";
        try
        {
            using (var input = new FileStream(source, FileMode.Open, FileAccess.Read, FileShare.Read))
            using (var output = new FileStream(
                temporary,
                FileMode.CreateNew,
                FileAccess.Write,
                FileShare.None,
                4096,
                FileOptions.WriteThrough))
            {
                input.CopyTo(output);
                output.Flush(true);
            }
            File.Move(temporary, destination, overwrite: true);
        }
        finally
        {
            if (File.Exists(temporary)) File.Delete(temporary);
        }
    }
}
