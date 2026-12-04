using System.Net;
using System.Net.Http.Headers;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

sealed class MemoryAiGatewayConnectionStore : IAiGatewayConnectionStore
{
    private AiGatewayConnection? _connection;

    public MemoryAiGatewayConnectionStore(AiGatewayConnection? connection) => _connection = connection;
    public AiGatewayConnection? Read() => _connection;
    public void Write(AiGatewayConnection connection) => _connection = connection;
    public void Delete() => _connection = null;
}

sealed class MemorySub2ApiPoolConnectionStore : ISub2ApiPoolConnectionStore
{
    private Sub2ApiPoolConnection? _connection;

    public MemorySub2ApiPoolConnectionStore(Sub2ApiPoolConnection? connection) => _connection = connection;
    public Sub2ApiPoolConnection? Read() => _connection;
    public void Write(Sub2ApiPoolConnection connection) => _connection = connection;
    public void Delete() => _connection = null;
}

sealed class RecordingHandler(Func<HttpRequestMessage, HttpResponseMessage> responseFactory) : HttpMessageHandler
{
    protected override Task<HttpResponseMessage> SendAsync(
        HttpRequestMessage request,
        CancellationToken cancellationToken) =>
        Task.FromResult(responseFactory(request));
}

sealed class AsyncRecordingHandler(
    Func<HttpRequestMessage, CancellationToken, Task<HttpResponseMessage>> responseFactory)
    : HttpMessageHandler
{
    protected override Task<HttpResponseMessage> SendAsync(
        HttpRequestMessage request,
        CancellationToken cancellationToken) =>
        responseFactory(request, cancellationToken);
}

sealed class LocalProbeTestPlugin(
    string id,
    bool hasCredentials,
    bool canProbe,
    IReadOnlyList<string>? requires = null,
    bool throwOnProbe = false,
    CancellationTokenSource? cancelOnProbe = null,
    string? commandNamespace = null) : BuiltinPluginBase, ILocalCredentialProbe
{
    public int StartCalls { get; private set; }
    public int StopCalls { get; private set; }
    public int ProbeCalls { get; private set; }

    public override PluginManifest Manifest { get; } = new(
        1,
        id,
        "1.0.0",
        ZgsHostApi.Major,
        ZgsHostApi.Minor,
        PluginRuntime.Builtin,
        false,
        commandNamespace ?? id,
        canProbe ? ["local-credentials"] : ["usage"],
        false,
        0,
        requires ?? []);

    public override ValueTask StartAsync(
        PluginStartContext context,
        CancellationToken cancellationToken)
    {
        StartCalls++;
        return ValueTask.CompletedTask;
    }

    public override ValueTask StopAsync(CancellationToken cancellationToken)
    {
        StopCalls++;
        return ValueTask.CompletedTask;
    }

    public ValueTask<bool> HasLocalCredentialsAsync(CancellationToken cancellationToken)
    {
        ProbeCalls++;
        if (cancelOnProbe is not null)
        {
            cancelOnProbe.Cancel();
            cancellationToken.ThrowIfCancellationRequested();
        }
        if (throwOnProbe) throw new InvalidOperationException("probe failure");
        return ValueTask.FromResult(hasCredentials);
    }
}

sealed class RecordingPluginCredentialBroker : IPluginCredentialBroker
{
    public int ResolveCalls { get; private set; }

    public ValueTask<string?> ResolveAsync(
        string pluginId,
        string slot,
        CancellationToken cancellationToken)
    {
        ResolveCalls++;
        return ValueTask.FromResult<string?>(null);
    }
}

sealed class RuntimeCatalogTestPlugin : IZgsPlugin
{
    private readonly bool _publishOnStart;
    private readonly CommandDescriptor _command;
    private readonly SettingsContribution _settings;

    public RuntimeCatalogTestPlugin(
        string id,
        string commandNamespace,
        PluginRuntime runtime,
        bool publishOnStart,
        string commandId,
        string settingsId)
    {
        _publishOnStart = publishOnStart;
        Manifest = new(
            1,
            id,
            "1.0.0",
            ZgsHostApi.Major,
            ZgsHostApi.Minor,
            runtime,
            false,
            commandNamespace,
            ["commands", "settings"],
            false,
            runtime == PluginRuntime.Builtin ? 0 : 1,
            []);
        _command = new(
            commandId,
            id,
            commandNamespace,
            "status",
            "Synthetic runtime command",
            true,
            true,
            false,
            [],
            RevisionDomain.None);
        _settings = new(settingsId, id, []);
        if (!publishOnStart)
        {
            Commands = [_command];
            Settings = [_settings];
        }
    }

    public PluginManifest Manifest { get; }
    public IReadOnlyList<CommandDescriptor> Commands { get; private set; } = [];
    public IReadOnlyList<SettingsContribution> Settings { get; private set; } = [];
    public int StopCalls { get; private set; }

    public ValueTask StartAsync(PluginStartContext context, CancellationToken cancellationToken)
    {
        if (_publishOnStart)
        {
            Commands = [_command];
            Settings = [_settings];
        }
        return ValueTask.CompletedTask;
    }

    public ValueTask StopAsync(CancellationToken cancellationToken)
    {
        StopCalls++;
        Commands = [];
        Settings = [];
        return ValueTask.CompletedTask;
    }

    public ValueTask DisposeAsync() => StopAsync(CancellationToken.None);
}

sealed class RecordingProxy(Uri proxy) : IWebProxy
{
    public Uri Proxy { get; } = proxy;
    public int GetProxyCalls { get; private set; }
    public int IsBypassedCalls { get; private set; }
    public ICredentials? Credentials { get; set; }

    public Uri GetProxy(Uri destination)
    {
        GetProxyCalls++;
        return Proxy;
    }

    public bool IsBypassed(Uri host)
    {
        IsBypassedCalls++;
        return false;
    }
}

sealed class UnknownLengthContent(byte[] payload) : HttpContent
{
    protected override Task SerializeToStreamAsync(Stream stream, TransportContext? context) =>
        stream.WriteAsync(payload).AsTask();

    protected override bool TryComputeLength(out long length)
    {
        length = 0;
        return false;
    }
}

static class NativeWindowMethods
{
    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")]
    internal static extern nint GetWindowLongPtr(nint window, int index);

    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")]
    internal static extern nint SetWindowLongPtr(nint window, int index, nint value);

    [DllImport("user32.dll")]
    internal static extern bool SetWindowPos(nint window, nint insertAfter, int x, int y, int width, int height, uint flags);

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    internal static extern bool IsWindow(nint window);

    [DllImport("user32.dll")]
    internal static extern nint SendMessage(nint window, int message, nint wParam, nint lParam);
}

sealed record CodexProfileRequest(
    string Path,
    HttpMethod Method,
    string? Authorization,
    string? AccountId,
    bool NoCache,
    string UserAgent);

sealed class CodexProfileUsageHandler(long lifetimeTokens) : HttpMessageHandler
{
    public List<CodexProfileRequest> Requests { get; } = [];
    public HttpStatusCode ProfileStatus { get; set; } = HttpStatusCode.OK;
    public string ProfileBody { get; set; } = $"{{\"stats\":{{\"lifetime_tokens\":{lifetimeTokens}}}}}";

    protected override Task<HttpResponseMessage> SendAsync(
        HttpRequestMessage request,
        CancellationToken cancellationToken)
    {
        Requests.Add(new CodexProfileRequest(
            request.RequestUri?.AbsolutePath ?? "",
            request.Method,
            request.Headers.Authorization?.Parameter,
            request.Headers.TryGetValues("ChatGPT-Account-Id", out var accountIds)
                ? accountIds.SingleOrDefault()
                : null,
            request.Headers.CacheControl?.NoCache == true
                && request.Headers.Pragma.Any(value =>
                    string.Equals(value.Name, "no-cache", StringComparison.OrdinalIgnoreCase)),
            request.Headers.UserAgent.ToString()));
        if (request.RequestUri?.AbsolutePath.EndsWith("/profiles/me", StringComparison.Ordinal) == true)
        {
            return Task.FromResult(new HttpResponseMessage(ProfileStatus)
            {
                Content = new StringContent(ProfileBody, Encoding.UTF8, "application/json"),
            });
        }

        var usage = JsonSerializer.Serialize(new
        {
            plan_type = "pro",
            rate_limit = new
            {
                primary_window = new
                {
                    used_percent = 12,
                    limit_window_seconds = 604_800,
                    reset_at = DateTimeOffset.UtcNow.AddDays(7).ToUnixTimeSeconds(),
                },
            },
        });
        return Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
        {
            Content = new StringContent(usage, Encoding.UTF8, "application/json"),
        });
    }
}

sealed class CodexUsageHandler(string expectedToken, double usedPercent) : HttpMessageHandler
{
    private int _calls;
    private int _expectedCalls;

    public int Calls => Volatile.Read(ref _calls);
    public int ExpectedCalls => Volatile.Read(ref _expectedCalls);

    protected override Task<HttpResponseMessage> SendAsync(
        HttpRequestMessage request,
        CancellationToken cancellationToken)
    {
        if (request.RequestUri?.AbsolutePath.EndsWith("/profiles/me", StringComparison.Ordinal) == true)
        {
            return Task.FromResult(new HttpResponseMessage(HttpStatusCode.NotFound));
        }
        Interlocked.Increment(ref _calls);
        if (!string.Equals(
                request.Headers.Authorization?.Parameter,
                expectedToken,
                StringComparison.Ordinal))
        {
            return Task.FromResult(new HttpResponseMessage(HttpStatusCode.Unauthorized)
            {
                Content = new StringContent("""{"error":"expired"}""", Encoding.UTF8, "application/json"),
            });
        }

        Interlocked.Increment(ref _expectedCalls);
        var payload = JsonSerializer.Serialize(new
        {
            plan_type = "pro",
            rate_limit = new
            {
                primary_window = new
                {
                    used_percent = usedPercent,
                    limit_window_seconds = 604_800,
                    reset_at = DateTimeOffset.UtcNow.AddDays(7).ToUnixTimeSeconds(),
                },
            },
        });
        return Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
        {
            Content = new StringContent(payload, Encoding.UTF8, "application/json"),
        });
    }
}

sealed class CodexUsageMapHandler(
    IReadOnlyDictionary<string, double> usageByToken,
    IReadOnlyDictionary<string, string>? planByToken = null,
    IReadOnlyDictionary<string, (int Total, int Applicable)>? creditsByToken = null,
    IReadOnlyDictionary<string, string>? creditDetailsByToken = null) : HttpMessageHandler
{
    private int _calls;
    private int _expectedCalls;
    private int _profileCalls;
    private int _creditCalls;

    public int Calls => Volatile.Read(ref _calls);
    public int ExpectedCalls => Volatile.Read(ref _expectedCalls);
    public int ProfileCalls => Volatile.Read(ref _profileCalls);
    public int CreditCalls => Volatile.Read(ref _creditCalls);
    public bool CreditHasAccountHeader { get; private set; }
    public System.Collections.Concurrent.ConcurrentDictionary<string, byte> RequestedTokens { get; } =
        new(StringComparer.Ordinal);

    protected override Task<HttpResponseMessage> SendAsync(
        HttpRequestMessage request,
        CancellationToken cancellationToken)
    {
        if (request.RequestUri?.AbsolutePath.EndsWith("/rate-limit-reset-credits", StringComparison.Ordinal) == true)
        {
            Interlocked.Increment(ref _creditCalls);
            if (request.Method != HttpMethod.Get) throw new InvalidOperationException("Credit inspection must be read-only.");
            CreditHasAccountHeader = request.Headers.Contains("ChatGPT-Account-Id");
            var creditToken = request.Headers.Authorization?.Parameter;
            return Task.FromResult(creditToken is not null && creditDetailsByToken?.TryGetValue(creditToken, out var details) == true
                ? new HttpResponseMessage(HttpStatusCode.OK) { Content = new StringContent(details, Encoding.UTF8, "application/json") }
                : new HttpResponseMessage(HttpStatusCode.NotFound));
        }
        if (request.RequestUri?.AbsolutePath.EndsWith("/profiles/me", StringComparison.Ordinal) == true)
        {
            Interlocked.Increment(ref _profileCalls);
            return Task.FromResult(new HttpResponseMessage(HttpStatusCode.NotFound));
        }
        Interlocked.Increment(ref _calls);
        var token = request.Headers.Authorization?.Parameter;
        if (token is not null) RequestedTokens.TryAdd(token, 0);
        if (token is null || !usageByToken.TryGetValue(token, out var usedPercent))
        {
            return Task.FromResult(new HttpResponseMessage(HttpStatusCode.Unauthorized)
            {
                Content = new StringContent("""{"error":"expired"}""", Encoding.UTF8, "application/json"),
            });
        }

        Interlocked.Increment(ref _expectedCalls);
        var plan = token is not null
            && planByToken is not null
            && planByToken.TryGetValue(token, out var mappedPlan)
            ? mappedPlan
            : "pro";
        var payload = JsonSerializer.Serialize(new
        {
            plan_type = plan,
            rate_limit_reset_credits = creditsByToken?.TryGetValue(token!, out var credits) == true ? new
            {
                available_count = credits.Total,
                applicable_available_count = credits.Applicable,
            } : null,
            rate_limit = new
            {
                primary_window = new
                {
                    used_percent = usedPercent,
                    limit_window_seconds = 604_800,
                    reset_at = DateTimeOffset.UtcNow.AddDays(7).ToUnixTimeSeconds(),
                },
            },
        });
        return Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
        {
            Content = new StringContent(payload, Encoding.UTF8, "application/json"),
        });
    }
}

sealed class ClaudeRateLimitHandler : HttpMessageHandler
{
    public int Calls { get; private set; }
    public bool SawNoCache { get; private set; }

    protected override Task<HttpResponseMessage> SendAsync(
        HttpRequestMessage request,
        CancellationToken cancellationToken)
    {
        Calls++;
        SawNoCache |= request.Headers.CacheControl?.NoCache == true;
        if (Calls == 1)
        {
            var limited = new HttpResponseMessage(HttpStatusCode.TooManyRequests);
            limited.Headers.RetryAfter = new RetryConditionHeaderValue(TimeSpan.FromMinutes(30));
            return Task.FromResult(limited);
        }

        return Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
        {
            Content = new StringContent("""
                {
                  "five_hour": { "utilization": 12, "resets_at": "2026-07-27T18:00:00Z" },
                  "seven_day": { "utilization": 34, "resets_at": "2026-07-30T00:00:00Z" }
                }
                """),
        });
    }
}

sealed class ClaudeOAuthRefreshHandler : HttpMessageHandler
{
    public int RefreshCalls { get; private set; }
    public int UsageCalls { get; private set; }
    public bool SawRefreshedToken { get; private set; }

    protected override Task<HttpResponseMessage> SendAsync(
        HttpRequestMessage request,
        CancellationToken cancellationToken)
    {
        if (request.Method == HttpMethod.Post)
        {
            RefreshCalls++;
            return Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
            {
                Content = new StringContent("""
                    {
                      "access_token": "token-b",
                      "refresh_token": "refresh-b",
                      "expires_in": 3600
                    }
                    """),
            });
        }

        UsageCalls++;
        SawRefreshedToken = request.Headers.Authorization?.Parameter == "token-b";
        return Task.FromResult(new HttpResponseMessage(HttpStatusCode.OK)
        {
            Content = new StringContent("""
                {
                  "five_hour": { "utilization": 98, "resets_at": "2026-07-27T18:00:00Z" },
                  "seven_day": { "utilization": 98, "resets_at": "2026-07-30T00:00:00Z" },
                  "limits": [
                    {
                      "kind": "weekly_scoped",
                      "percent": 38,
                      "resets_at": "2026-07-30T00:01:00Z",
                      "scope": { "model": { "display_name": "Fable" } }
                    }
                  ]
                }
                """),
        });
    }
}
