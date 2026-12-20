using System.Buffers.Binary;
using System.IO.Pipes;
using System.Text.Json;
using System.Text.Json.Serialization.Metadata;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.Transport.NamedPipe;

public static class ZgsPipeNaming
{
    public static string ForCurrentSession()
    {
        using var process = System.Diagnostics.Process.GetCurrentProcess();
        return ForSession(process.SessionId);
    }

    public static string ForSession(int sessionId) => $"ZGSTokenBar.v1.s{sessionId}";
}

internal static class PipeProtocol
{
    public static async ValueTask<T?> ReadAsync<T>(
        Stream stream,
        JsonTypeInfo<T> typeInfo,
        CancellationToken cancellationToken)
    {
        var lengthBytes = new byte[4];
        if (!await ReadExactOrEofAsync(stream, lengthBytes, allowCleanEof: true, cancellationToken).ConfigureAwait(false))
            return default;
        var length = BinaryPrimitives.ReadInt32LittleEndian(lengthBytes);
        if (length is <= 0 or > ZgsHostApi.MaximumFrameBytes)
            throw new InvalidDataException("Invalid frame length.");
        var payload = new byte[length];
        await ReadExactOrEofAsync(stream, payload, allowCleanEof: false, cancellationToken).ConfigureAwait(false);
        return JsonSerializer.Deserialize(payload, typeInfo)
            ?? throw new JsonException("Frame payload is null.");
    }

    public static async ValueTask WriteAsync<T>(
        Stream stream,
        T value,
        JsonTypeInfo<T> typeInfo,
        CancellationToken cancellationToken)
    {
        var payload = JsonSerializer.SerializeToUtf8Bytes(value, typeInfo);
        if (payload.Length is <= 0 or > ZgsHostApi.MaximumFrameBytes)
            throw new InvalidDataException("Frame exceeds the protocol limit.");
        var length = new byte[4];
        BinaryPrimitives.WriteInt32LittleEndian(length, payload.Length);
        await stream.WriteAsync(length, cancellationToken).ConfigureAwait(false);
        await stream.WriteAsync(payload, cancellationToken).ConfigureAwait(false);
        await stream.FlushAsync(cancellationToken).ConfigureAwait(false);
    }

    private static async ValueTask<bool> ReadExactOrEofAsync(
        Stream stream,
        Memory<byte> buffer,
        bool allowCleanEof,
        CancellationToken cancellationToken)
    {
        var read = 0;
        while (read < buffer.Length)
        {
            var current = await stream.ReadAsync(buffer[read..], cancellationToken).ConfigureAwait(false);
            if (current == 0)
            {
                if (allowCleanEof && read == 0) return false;
                throw new EndOfStreamException();
            }
            read += current;
        }
        return true;
    }
}

public sealed class ZgsNamedPipeClient(string? pipeName = null)
{
    private readonly string _pipeName = pipeName ?? ZgsPipeNaming.ForCurrentSession();

    public async ValueTask<ApiResponseEnvelope> InvokeAsync(
        ApiRequestEnvelope request,
        TimeSpan timeout,
        CancellationToken cancellationToken = default)
    {
        using var deadline = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        deadline.CancelAfter(timeout);
        await using var pipe = new NamedPipeClientStream(
            ".",
            _pipeName,
            PipeDirection.InOut,
            PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
        try
        {
            await pipe.ConnectAsync(deadline.Token).ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested)
        {
            return Unavailable(request.RequestId);
        }
        catch (IOException)
        {
            return Unavailable(request.RequestId);
        }
        await PipeProtocol.WriteAsync(pipe, request, ApiJsonContext.Default.ApiRequestEnvelope, deadline.Token).ConfigureAwait(false);
        return await PipeProtocol.ReadAsync(pipe, ApiJsonContext.Default.ApiResponseEnvelope, deadline.Token).ConfigureAwait(false)
            ?? Unavailable(request.RequestId);
    }

    private static ApiResponseEnvelope Unavailable(string requestId) =>
        new(1, requestId, false, null, new("app_not_running", "ZGSTokenBar is not running.", true));
}

public sealed class ZgsNamedPipeServer : IAsyncDisposable
{
    private static readonly TimeSpan InitialFrameTimeout = TimeSpan.FromSeconds(5);
    private static readonly TimeSpan UnaryOperationTimeout = TimeSpan.FromSeconds(30);
    private static readonly TimeSpan WriteTimeout = TimeSpan.FromSeconds(5);
    private const int MaximumConnections = 64;
    private readonly DesktopRpcDispatcher _dispatcher;
    private readonly string _pipeName;
    private readonly CancellationTokenSource _shutdown = new();
    private readonly HashSet<Task> _connections = [];
    private readonly HashSet<NamedPipeServerStream> _pipes = [];
    private readonly object _sync = new();
    private Task? _acceptLoop;

    public ZgsNamedPipeServer(DesktopRpcDispatcher dispatcher, string? pipeName = null)
    {
        _dispatcher = dispatcher;
        _pipeName = pipeName ?? ZgsPipeNaming.ForCurrentSession();
    }

    public string PipeName => _pipeName;

    public void Start()
    {
        lock (_sync)
        {
            if (_acceptLoop is not null) return;
            // Always run the accept loop on the thread pool so a WinForms UI SynchronizationContext is never captured.
            _acceptLoop = Task.Run(() => AcceptLoopAsync(_shutdown.Token));
        }
    }

    private async Task AcceptLoopAsync(CancellationToken cancellationToken)
    {
        while (!cancellationToken.IsCancellationRequested)
        {
            NamedPipeServerStream? pipe = null;
            try
            {
                pipe = new NamedPipeServerStream(
                    _pipeName,
                    PipeDirection.InOut,
                    NamedPipeServerStream.MaxAllowedServerInstances,
                    PipeTransmissionMode.Byte,
                    PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
                await pipe.WaitForConnectionAsync(cancellationToken).ConfigureAwait(false);
                lock (_sync)
                {
                    if (_connections.Count >= MaximumConnections)
                    {
                        pipe.Dispose();
                        pipe = null;
                        continue;
                    }
                    _pipes.Add(pipe);
                }
                var connectedPipe = pipe;
                pipe = null;
                var connection = Task.Run(() => HandleConnectionAsync(connectedPipe, cancellationToken));
                lock (_sync) _connections.Add(connection);
                _ = connection.ContinueWith(
                    completed =>
                    {
                        _ = completed.Exception;
                        lock (_sync) _connections.Remove(completed);
                    },
                    CancellationToken.None,
                    TaskContinuationOptions.ExecuteSynchronously,
                    TaskScheduler.Default);
            }
            catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
            {
                pipe?.Dispose();
                break;
            }
            catch
            {
                pipe?.Dispose();
                if (cancellationToken.IsCancellationRequested) break;
                await Task.Delay(100, cancellationToken).ConfigureAwait(false);
            }
        }
    }

    private async Task HandleConnectionAsync(NamedPipeServerStream pipe, CancellationToken serverCancellation)
    {
        try
        {
            await using (pipe)
            {
                ApiRequestEnvelope request;
                try
                {
                    using var timeout = CancellationTokenSource.CreateLinkedTokenSource(serverCancellation);
                    timeout.CancelAfter(InitialFrameTimeout);
                    request = await PipeProtocol.ReadAsync(pipe, ApiJsonContext.Default.ApiRequestEnvelope, timeout.Token).ConfigureAwait(false)
                        ?? throw new InvalidDataException("Request is missing.");
                }
                catch (OperationCanceledException) when (!serverCancellation.IsCancellationRequested)
                {
                    return;
                }
                catch (Exception exception) when (exception is InvalidDataException or JsonException or EndOfStreamException)
                {
                    try
                    {
                        await WriteFrameAsync(pipe,
                            new ApiResponseEnvelope(1, "invalid", false, null, new("invalid_request", "Request frame is invalid.")),
                            serverCancellation).ConfigureAwait(false);
                    }
                    catch { }
                    return;
                }

                using var connectionCancellation = CancellationTokenSource.CreateLinkedTokenSource(serverCancellation);
                var disconnectTask = MonitorDisconnectAsync(pipe, connectionCancellation.Token);
                try
                {
                    using var opCancellation = CancellationTokenSource.CreateLinkedTokenSource(connectionCancellation.Token);
                    opCancellation.CancelAfter(UnaryOperationTimeout);
                    var dispatchTask = _dispatcher.DispatchAsync(request, opCancellation.Token).AsTask();
                    if (await Task.WhenAny(dispatchTask, disconnectTask).ConfigureAwait(false) == disconnectTask)
                    {
                        opCancellation.Cancel();
                        try { await dispatchTask.ConfigureAwait(false); }
                        catch { }
                        return;
                    }
                    var response = await dispatchTask.ConfigureAwait(false);
                    try
                    {
                        await WriteFrameAsync(pipe, response, connectionCancellation.Token).ConfigureAwait(false);
                    }
                    catch (InvalidDataException)
                    {
                        await WriteFrameAsync(pipe,
                            new ApiResponseEnvelope(1,
                                DesktopRpcDispatcher.IsValidRequestId(request.RequestId) ? request.RequestId : "invalid",
                                false, null, new("response_too_large", "The API response exceeds the frame limit.")),
                            connectionCancellation.Token).ConfigureAwait(false);
                    }
                }
                finally
                {
                    connectionCancellation.Cancel();
                    try { await disconnectTask.ConfigureAwait(false); }
                    catch { }
                }
            }
        }
        catch (Exception exception) when (
            exception is IOException or OperationCanceledException or ObjectDisposedException or HostCommandException)
        {
        }
        finally
        {
            lock (_sync) _pipes.Remove(pipe);
        }
    }

    private static async Task MonitorDisconnectAsync(Stream pipe, CancellationToken cancellationToken)
    {
        var buffer = new byte[1];
        try
        {
            while (!cancellationToken.IsCancellationRequested)
            {
                if (await pipe.ReadAsync(buffer, cancellationToken).ConfigureAwait(false) == 0) return;
            }
        }
        catch (Exception exception) when (exception is OperationCanceledException or IOException) { }
    }

    private static async Task WriteFrameAsync(Stream pipe, ApiResponseEnvelope response, CancellationToken cancellationToken)
    {
        using var writeDeadline = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        writeDeadline.CancelAfter(WriteTimeout);
        await PipeProtocol.WriteAsync(pipe, response, ApiJsonContext.Default.ApiResponseEnvelope, writeDeadline.Token).ConfigureAwait(false);
    }

    public async ValueTask DisposeAsync()
    {
        _shutdown.Cancel();
        Task? acceptLoop;
        lock (_sync) acceptLoop = _acceptLoop;
        if (acceptLoop is not null)
        {
            try { await acceptLoop.ConfigureAwait(false); }
            catch (OperationCanceledException) { }
        }
        Task[] connections;
        lock (_sync)
        {
            connections = _connections.ToArray();
            foreach (var pipe in _pipes.ToArray())
            {
                try { pipe.Dispose(); }
                catch { }
            }
        }
        try { await Task.WhenAll(connections).WaitAsync(TimeSpan.FromSeconds(20)).ConfigureAwait(false); }
        catch { }
        _shutdown.Dispose();
    }
}
