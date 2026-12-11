using System.Collections.Concurrent;
using System.Net;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace ZGSTokenBar.Core;

internal static class CredentialSupport
{
    internal static readonly JsonSerializerOptions IndentedJsonOptions = new() { WriteIndented = true };
    private static readonly ConcurrentDictionary<string, SemaphoreSlim> RefreshGates =
        new(OperatingSystem.IsWindows() ? StringComparer.OrdinalIgnoreCase : StringComparer.Ordinal);
    private static readonly string RefreshLockDirectory =
        Path.Combine(Path.GetTempPath(), "zgstokenbar-refresh-locks");

    internal static bool RefreshDisabled() =>
        string.Equals(Environment.GetEnvironmentVariable("ZTB_DISABLE_REFRESH"), "1", StringComparison.Ordinal);

    internal static bool ShouldWriteRotatedTokens(
        string? diskAccess,
        string? diskRefresh,
        string expectedAccess,
        string expectedRefresh,
        string? newRefresh)
    {
        if (!string.Equals(diskRefresh, expectedRefresh, StringComparison.Ordinal)) return false;
        var rotatedRefresh = !string.IsNullOrEmpty(newRefresh)
            && !string.Equals(newRefresh, expectedRefresh, StringComparison.Ordinal);
        if (!string.Equals(diskAccess, expectedAccess, StringComparison.Ordinal) && !rotatedRefresh) return false;
        return true;
    }

    internal static async Task<string> ReadResponseWithGraceAsync(HttpContent content)
    {
        using var grace = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        return await content.ReadAsStringAsync(grace.Token).ConfigureAwait(false);
    }

    internal static async Task<IDisposable?> TryAcquireRefreshGateAsync(
        string path,
        CancellationToken cancellationToken,
        TimeSpan? timeout = null)
    {
        var normalized = Path.GetFullPath(path);
        var key = OperatingSystem.IsWindows() ? normalized.ToUpperInvariant() : normalized;
        var semaphore = RefreshGates.GetOrAdd(key, static _ => new SemaphoreSlim(1, 1));
        var budget = timeout ?? TimeSpan.FromSeconds(10);
        var started = Environment.TickCount64;
        if (!await semaphore.WaitAsync(budget, cancellationToken).ConfigureAwait(false)) return null;

        FileStream? fileLock = null;
        try
        {
            Directory.CreateDirectory(RefreshLockDirectory);
            var hash = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(key)))[..24];
            var lockPath = Path.Combine(RefreshLockDirectory, hash + ".lock");
            while (true)
            {
                try
                {
                    fileLock = new FileStream(lockPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
                    if (!OperatingSystem.IsWindows())
                    {
                        File.SetUnixFileMode(lockPath, UnixFileMode.UserRead | UnixFileMode.UserWrite);
                    }
                    return new RefreshGateLease(semaphore, fileLock);
                }
                catch (IOException)
                {
                    if (Environment.TickCount64 - started >= budget.TotalMilliseconds)
                    {
                        semaphore.Release();
                        return null;
                    }
                    await Task.Delay(25, cancellationToken).ConfigureAwait(false);
                }
            }
        }
        catch
        {
            fileLock?.Dispose();
            semaphore.Release();
            throw;
        }
    }

    internal static bool TryAtomicUpdateWithRetry<T>(
        string path,
        Func<string?, (string? Contents, T Result)> update,
        out T result,
        int attempts = 5)
    {
        var totalAttempts = Math.Max(1, attempts);
        for (var attempt = 0; attempt < totalAttempts; attempt++)
        {
            try
            {
                result = AtomicUpdate(path, update);
                return true;
            }
            catch (IOException)
            {
                if (attempt < totalAttempts - 1) Thread.Sleep(50 * (attempt + 1));
            }
        }
        result = default!;
        return false;
    }

    private sealed class RefreshGateLease(SemaphoreSlim semaphore, FileStream fileLock) : IDisposable
    {
        private int _disposed;

        public void Dispose()
        {
            if (Interlocked.Exchange(ref _disposed, 1) != 0) return;
            try { fileLock.Dispose(); }
            finally { semaphore.Release(); }
        }
    }
    public static JsonDocument? JwtPayload(string? token)
    {
        if (string.IsNullOrWhiteSpace(token)) return null;
        var parts = token.Split('.');
        if (parts.Length < 2) return null;
        try
        {
            var payload = parts[1].Replace('-', '+').Replace('_', '/');
            payload = payload.PadRight(payload.Length + (4 - payload.Length % 4) % 4, '=');
            return JsonDocument.Parse(Convert.FromBase64String(payload));
        }
        catch
        {
            return null;
        }
    }

    public static DateTimeOffset? JwtExpiry(string? token)
    {
        using var payload = JwtPayload(token);
        if (payload is null) return null;
        var exp = payload.RootElement.NumberProperty("exp");
        if (exp is null) return null;
        try
        {
            return DateTimeOffset.FromUnixTimeSeconds((long)exp.Value);
        }
        catch
        {
            return null;
        }
    }

    public static string? JwtString(string? token, params string[] names)
    {
        using var payload = JwtPayload(token);
        return payload?.RootElement.StringProperty(names);
    }

    public static string? JwtNestedString(string? token, string objectName, params string[] names)
    {
        using var payload = JwtPayload(token);
        return payload?.RootElement.ObjectProperty(objectName)?.StringProperty(names);
    }

    public static string? JwtAudience(string? token)
    {
        using var payload = JwtPayload(token);
        if (payload is null || payload.RootElement.ValueKind != JsonValueKind.Object
            || !payload.RootElement.TryGetProperty("aud", out var audience)) return null;
        if (audience.ValueKind == JsonValueKind.String) return audience.GetString();
        if (audience.ValueKind == JsonValueKind.Array)
        {
            foreach (var item in audience.EnumerateArray())
            {
                if (item.ValueKind == JsonValueKind.String) return item.GetString();
            }
        }

        return null;
    }

    public static bool AtomicWrite(string path, string contents, string? expectedContents = null)
    {
        var directory = Path.GetDirectoryName(path);
        if (string.IsNullOrWhiteSpace(directory)) throw new IOException("Atomic write requires a parent directory.");
        Directory.CreateDirectory(directory);
        using var writeLock = AcquireWriteLock(Path.Combine(directory, $".{Path.GetFileName(path)}.wmt.lock"));
        if (writeLock is null) return false;
        return AtomicWriteLocked(path, contents, expectedContents);
    }

    internal static T AtomicUpdate<T>(
        string path,
        Func<string?, (string? Contents, T Result)> update)
    {
        var directory = Path.GetDirectoryName(path);
        if (string.IsNullOrWhiteSpace(directory)) throw new IOException("Atomic update requires a parent directory.");
        Directory.CreateDirectory(directory);
        using var writeLock = AcquireWriteLock(Path.Combine(directory, $".{Path.GetFileName(path)}.wmt.lock"));
        if (writeLock is null) throw new IOException("File is busy. Please retry.");
        string? contents;
        try { contents = File.ReadAllText(path, Encoding.UTF8); }
        catch (Exception exception) when (exception is FileNotFoundException or DirectoryNotFoundException)
        {
            contents = null;
        }
        var next = update(contents);
        if (next.Contents is not null) AtomicWriteLocked(path, next.Contents);
        return next.Result;
    }

    /// <summary>Takes the same cross-process write lock <see cref="AtomicUpdate{T}"/> uses.</summary>
    internal static FileStream? AcquireWriteLockFor(string path)
    {
        var directory = Path.GetDirectoryName(path);
        if (string.IsNullOrWhiteSpace(directory)) throw new IOException("Atomic update requires a parent directory.");
        Directory.CreateDirectory(directory);
        return AcquireWriteLock(Path.Combine(directory, $".{Path.GetFileName(path)}.wmt.lock"));
    }

    /// <summary>
    /// Atomic replace for large documents: the caller streams into the temporary file through a
    /// large buffer, so multi-MB JSON never materializes as one LOH array (which forces blocking
    /// gen2 collections in this non-concurrent-GC process and stalls the UI thread).
    /// </summary>
    internal static void AtomicWriteLockedStream(string path, Action<Stream> write)
    {
        var directory = Path.GetDirectoryName(path)!;
        var temporaryPath = Path.Combine(
            directory,
            $".{Path.GetFileName(path)}.{Environment.ProcessId}.{Guid.NewGuid():N}.tmp");
        try
        {
            using (var stream = new FileStream(
                temporaryPath,
                FileMode.CreateNew,
                FileAccess.Write,
                FileShare.None,
                64 * 1024,
                FileOptions.SequentialScan))
            {
                write(stream);
                stream.Flush(true);
            }

            if (!OperatingSystem.IsWindows())
            {
                File.SetUnixFileMode(temporaryPath, UnixFileMode.UserRead | UnixFileMode.UserWrite);
            }

            MoveWithRetry(temporaryPath, path);
        }
        finally
        {
            try { File.Delete(temporaryPath); } catch { }
        }
    }

    internal static void AtomicWriteLockedBytes(string path, byte[] contents)
    {
        var directory = Path.GetDirectoryName(path)!;
        var temporaryPath = Path.Combine(
            directory,
            $".{Path.GetFileName(path)}.{Environment.ProcessId}.{Guid.NewGuid():N}.tmp");
        try
        {
            using (var stream = new FileStream(
                temporaryPath,
                FileMode.CreateNew,
                FileAccess.Write,
                FileShare.None,
                4096,
                FileOptions.WriteThrough))
            {
                stream.Write(contents);
                stream.Flush(true);
            }

            if (!OperatingSystem.IsWindows())
            {
                File.SetUnixFileMode(temporaryPath, UnixFileMode.UserRead | UnixFileMode.UserWrite);
            }

            MoveWithRetry(temporaryPath, path);
        }
        finally
        {
            try { File.Delete(temporaryPath); } catch { }
        }
    }

    private static bool AtomicWriteLocked(string path, string contents, string? expectedContents = null)
    {
        var directory = Path.GetDirectoryName(path)!;
        var temporaryPath = Path.Combine(
            directory,
            $".{Path.GetFileName(path)}.{Environment.ProcessId}.{Guid.NewGuid():N}.tmp");
        try
        {
            using (var stream = new FileStream(
                temporaryPath,
                FileMode.CreateNew,
                FileAccess.Write,
                FileShare.None,
                4096,
                FileOptions.WriteThrough))
            {
                using (var writer = new StreamWriter(stream, new UTF8Encoding(false), 1024, true))
                {
                    writer.Write(contents);
                    writer.Flush();
                }
                stream.Flush(true);
            }

            if (!OperatingSystem.IsWindows())
            {
                File.SetUnixFileMode(temporaryPath, UnixFileMode.UserRead | UnixFileMode.UserWrite);
            }

            if (expectedContents is not null)
            {
                string currentContents;
                try
                {
                    currentContents = File.ReadAllText(path, Encoding.UTF8);
                }
                catch (IOException)
                {
                    return false;
                }
                if (!string.Equals(currentContents, expectedContents, StringComparison.Ordinal)) return false;
            }

            MoveWithRetry(temporaryPath, path);
            return true;
        }
        finally
        {
            try { File.Delete(temporaryPath); } catch { }
        }
    }

    private static void MoveWithRetry(string sourcePath, string destinationPath)
    {
        for (var attempt = 0; attempt < 8; attempt++)
        {
            try
            {
                File.Move(sourcePath, destinationPath, true);
                return;
            }
            catch (Exception exception) when (
                (exception is IOException or UnauthorizedAccessException)
                && attempt < 7)
            {
                Thread.Sleep(15);
            }
        }
    }

    private static FileStream? AcquireWriteLock(string lockPath)
    {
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
            catch (IOException)
            {
                if (attempt < 39) Thread.Sleep(25);
            }
        }
        return null;
    }
}

internal static class QuotaHttp
{
    public static HttpClient Create()
    {
        return new HttpClient
        {
            Timeout = TimeSpan.FromSeconds(8),
            MaxResponseContentBufferSize = 256 * 1024,
        };
    }

    public static HttpClient CreateAiGateway()
    {
        return new HttpClient(new HttpClientHandler
        {
            AllowAutoRedirect = false,
            MaxConnectionsPerServer = 2,
            Proxy = new PrivateObserverProxy(HttpClient.DefaultProxy),
            UseProxy = true,
        })
        {
            Timeout = TimeSpan.FromSeconds(5),
            MaxResponseContentBufferSize = 32 * 1024,
        };
    }
}

internal sealed class PrivateObserverProxy(IWebProxy fallback) : IWebProxy
{
    private readonly IWebProxy _fallback = fallback ?? throw new ArgumentNullException(nameof(fallback));

    public ICredentials? Credentials
    {
        get => _fallback.Credentials;
        set => _fallback.Credentials = value;
    }

    public Uri GetProxy(Uri destination) =>
        IsPrivateObserverEndpoint(destination) ? destination : _fallback.GetProxy(destination) ?? destination;

    public bool IsBypassed(Uri host) =>
        IsPrivateObserverEndpoint(host) || _fallback.IsBypassed(host);

    internal static bool IsPrivateObserverEndpoint(Uri destination)
    {
        if (destination.IsLoopback
            || destination.Host.Equals("localhost", StringComparison.OrdinalIgnoreCase))
        {
            return true;
        }

        return false;
    }
}
