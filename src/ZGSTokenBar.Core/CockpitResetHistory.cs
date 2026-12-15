using System.Runtime.InteropServices;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Core;

/// <summary>Optional history for an account's first observation. Refreshes can proceed without Cockpit.</summary>
internal static class CockpitResetHistory
{
    private const int OpenReadOnly = 1;
    private const int Row = 100;

    internal static CodexResetReading? Read(string home, string id, QuotaWindow window, DateTimeOffset capturedAt)
    {
        var column = QuotaPaceTracker.NormalizeWindowLabel(window) switch
        {
            "7d" when window.Duration == TimeSpan.FromDays(7) => "weekly_remaining",
            "5h" when window.Duration == TimeSpan.FromHours(5) => "short_remaining",
            _ => null,
        };
        var path = Path.Combine(home, "codex-quota-history-v1.sqlite");
        if (column is null || !OperatingSystem.IsWindows() || !File.Exists(path)) return null;
        // The same Cockpit slot can be reused. Only consider its most recent identity, never join across identities.
        var sql = $"""
            SELECT observed_at, {column}, typeof(observed_at) = 'integer' AND typeof({column}) = 'integer' FROM quota_samples
            WHERE account_id = ?1 AND identity = (
                SELECT identity FROM quota_samples WHERE account_id = ?1 ORDER BY observed_at DESC LIMIT 1
            ) AND {column} IS NOT NULL
            ORDER BY observed_at DESC LIMIT 256
            """;
        nint db = 0, statement = 0;
        try
        {
            if (sqlite3_open_v2(path, out db, OpenReadOnly, 0) != 0
                || sqlite3_prepare_v2(db, sql, -1, out statement, 0) != 0
                || sqlite3_bind_text(statement, 1, id, -1, -1) != 0) return null;

            long? newer = null;
            var ceiling = capturedAt.ToUnixTimeMilliseconds();
            var floor = (capturedAt - window.Duration).ToUnixTimeMilliseconds();
            while (sqlite3_step(statement) == Row)
            {
                var at = sqlite3_column_int64(statement, 0);
                var remaining = sqlite3_column_int64(statement, 1);
                if (sqlite3_column_int64(statement, 2) != 1 || at > ceiling || at < floor || remaining is < 0 or > 100) break;
                if (remaining < newer)
                {
                    // A change-only log has no reset deadline. Only a recorded return to full is unambiguous.
                    if (newer != 100) break;
                    return new(remaining, DateTimeOffset.FromUnixTimeMilliseconds(at));
                }
                ceiling = at - 1;
                newer = remaining;
            }
        }
        catch (Exception error) when (error is DllNotFoundException or EntryPointNotFoundException or BadImageFormatException)
        {
            return null;
        }
        finally
        {
            if (statement != 0) sqlite3_finalize(statement);
            if (db != 0) sqlite3_close(db);
        }
        return null;
    }

    // Use the SQLite library shipped with Windows. A busy or incompatible store simply yields no history.
    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern int sqlite3_open_v2([MarshalAs(UnmanagedType.LPUTF8Str)] string path, out nint db, int flags, nint vfs);
    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern int sqlite3_prepare_v2(nint db, [MarshalAs(UnmanagedType.LPUTF8Str)] string sql, int bytes, out nint statement, nint tail);
    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern int sqlite3_bind_text(nint statement, int index, [MarshalAs(UnmanagedType.LPUTF8Str)] string text, int bytes, nint destructor);
    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern int sqlite3_step(nint statement);
    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern long sqlite3_column_int64(nint statement, int index);
    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern int sqlite3_finalize(nint statement);
    [DllImport("winsqlite3", CallingConvention = CallingConvention.Cdecl)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern int sqlite3_close(nint db);
}
