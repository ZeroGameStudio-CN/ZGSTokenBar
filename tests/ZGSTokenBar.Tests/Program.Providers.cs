using System.Drawing;
using System.Drawing.Imaging;
using System.Globalization;
using System.Net;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;
using ZGSTokenBar.Host;
using ZGSTokenBar.PluginSdk;
using ZGSTokenBar.Plugin.AiGatewayObserver;

internal partial class Program
{
    static void TestClaudeParser()
    {
        const string json = """
            {
              "five_hour": { "utilization": 12.5, "resets_at": "2026-07-15T12:00:00Z" },
              "seven_day": { "utilization": 43, "resets_at": "2026-07-20T00:00:00Z" },
              "limits": [
                {
                  "kind": "weekly_scoped",
                  "percent": 38,
                  "resets_at": "2026-07-20T00:01:00Z",
                  "scope": { "model": { "display_name": "Fable" } }
                }
              ]
            }
            """;
        var usage = ClaudeUsageParser.Parse(json);
        Equal(12.5, usage.FiveHourUsedPercent, "five-hour utilization");
        Equal(43, usage.WeekUsedPercent, "weekly utilization");
        Equal(DateTimeOffset.Parse("2026-07-15T12:00:00Z"), usage.FiveHourResetsAt, "five-hour reset");
        Equal(38, usage.FableWeekUsedPercent, "Fable weekly utilization");
        Equal(DateTimeOffset.Parse("2026-07-20T00:01:00Z"), usage.FableWeekResetsAt, "Fable weekly reset");
    }

    static void TestProcessFrameWireFormat()
    {
        var protocol = new ZGSTokenBar.Transport.ProcessFrameProtocol("invalid length", "frame too large");
        var strings = (System.Text.Json.Serialization.Metadata.JsonTypeInfo<string>)JsonSerializerOptions.Default.GetTypeInfo(typeof(string));
        using var wire = new MemoryStream();
        protocol.WriteAsync(wire, "x", strings, CancellationToken.None).AsTask().GetAwaiter().GetResult();
        Check(wire.ToArray().SequenceEqual(new byte[] { 3, 0, 0, 0, 34, 120, 34 }), "Wire uses a little-endian byte count and UTF-8 JSON.");
        wire.Position = 0;
        Equal("x", protocol.ReadElementAsync(wire, CancellationToken.None).AsTask().GetAwaiter().GetResult().GetString(), "Captured wire payload");
        foreach (var bytes in new byte[][] { [], [3, 0], [3, 0, 0, 0, 34] })
        {
            using var truncated = new MemoryStream(bytes);
            Throws<EndOfStreamException>(() => protocol.ReadAsync(truncated, strings, CancellationToken.None).AsTask().GetAwaiter().GetResult(),
                "A truncated process frame retains its EOF contract.");
        }
        using var invalid = new MemoryStream(new byte[] { 255, 255, 255, 127 });
        Throws<InvalidDataException>(() => protocol.ReadElementAsync(invalid, CancellationToken.None).AsTask().GetAwaiter().GetResult(),
            "An oversized frame is rejected before the payload is read.");
    }

    static void TestAiGatewayObserverPlugin()
    {
        var now = DateTimeOffset.Parse("2026-08-29T08:00:00Z", CultureInfo.InvariantCulture);
        const string key = "deepseek-test-secret-never-cache";
        var expectedKey = key;
        var dataRoot = Path.Combine(Path.GetTempPath(), $"zgstokenbar-deepseek-harness-{Guid.NewGuid():N}");
        var harnessHome = Path.Combine(dataRoot, "harness");
        var cachePath = Path.Combine(dataRoot, "plugin-data", AiGatewayObserverClient.CacheFileName);
        Directory.CreateDirectory(harnessHome);
        try
        {
            File.WriteAllText(
                Path.Combine(harnessHome, ".credentials.yaml"),
                $"{AiGatewayObserverClient.DefaultCredentialReference}: \"{key}\"\n",
                new UTF8Encoding(false));

            var requests = 0;
            var responseMode = "success";
            using var http = new HttpClient(new RecordingHandler(request =>
            {
                requests++;
                Equal("GET", request.Method.Method, "DeepSeek Harness balance uses a read-only GET");
                Equal("https", request.RequestUri?.Scheme, "DeepSeek Harness balance uses HTTPS");
                Equal("api.deepseek.com", request.RequestUri?.Host, "DeepSeek Harness uses the official DeepSeek host");
                Equal("/user/balance", request.RequestUri?.AbsolutePath, "DeepSeek Harness uses the official balance route");
                Equal("Bearer", request.Headers.Authorization?.Scheme, "Harness provider credentials use bearer auth");
                Equal(expectedKey, request.Headers.Authorization?.Parameter, "Harness credential is used only for the provider request");
                return responseMode switch
                {
                    "unauthorized" => new HttpResponseMessage(HttpStatusCode.Unauthorized),
                    "unavailable" => JsonResponse(
                        """
                        {
                          "is_available": false,
                          "balance_infos": [
                            {
                              "currency": "CNY",
                              "total_balance": "0.00",
                              "topped_up_balance": "0.00",
                              "granted_balance": "0.00"
                            }
                          ]
                        }
                        """),
                    _ => JsonResponse(
                        """
                        {
                          "is_available": true,
                          "balance_infos": [
                            {
                              "currency": "USD",
                              "total_balance": "10.00",
                              "topped_up_balance": "9.00",
                              "granted_balance": "1.00"
                            },
                            {
                              "currency": "CNY",
                              "total_balance": "42.50",
                              "topped_up_balance": "40.00",
                              "granted_balance": "2.50"
                            }
                          ]
                        }
                        """),
                };
            }));
            using var client = new AiGatewayObserverClient(
                http,
                new Uri(AiGatewayObserverClient.OfficialBalanceEndpoint),
                TimeSpan.FromSeconds(1),
                harnessHome,
                cachePath);
            using var plugin = new AiGatewayObserverPlugin(client);
            var credentialFingerprint = AiGatewayObserverClient.CredentialFingerprint(key);

            var description = plugin.Describe();
            Equal(0, description.Settings.Count, "DeepSeek Harness plugin describes no host settings");
            Equal(
                false,
                typeof(AiGatewayObserverPlugin).GetMethods(
                        System.Reflection.BindingFlags.Instance
                        | System.Reflection.BindingFlags.Public
                        | System.Reflection.BindingFlags.NonPublic)
                    .SelectMany(method => method.GetParameters())
                    .Any(parameter => parameter.ParameterType == typeof(Func<CancellationToken, ValueTask<string?>>)),
                "DeepSeek Harness plugin exposes no host credential resolver seam");
            Equal(true, AiGatewayObserverClient.HasLocalCredentials(harnessHome), "local probe finds Harness credentials without a provider request");
            Equal(true, plugin.HasLocalCredentials(), "plugin exposes the local-only credential probe");
            Equal(0, requests, "credential probing performs no network request");

            var snapshot = plugin.RefreshAsync(now, CancellationToken.None)
                .GetAwaiter()
                .GetResult();
            Equal(1, requests, "DeepSeek Harness fetches one official balance snapshot");
            Equal(PluginHealthCode.Current, snapshot.Health.Code, "fresh official balance is current");
            Equal(1, snapshot.MiniCards.Count, "official balance creates one generic balance card");
            Equal(ContributionKind.Balance, snapshot.MiniCards.Single().Kind, "card uses the generic balance contribution");
            Equal(42.50m, snapshot.MiniCards.Single().Summary[0].Value.Decimal, "CNY is preferred from a multi-currency response");
            Equal("CNY", snapshot.MiniCards.Single().Summary[0].Value.Text, "card identifies the selected currency");
            Equal(1, snapshot.Details.Count, "provider balance details stay inside the plugin contribution");
            Equal(true, File.Exists(cachePath), "a successful provider response creates the local balance cache");
            var cachedPayload = File.ReadAllText(cachePath, Encoding.UTF8);
            Equal(false, cachedPayload.Contains(key, StringComparison.Ordinal), "balance cache never contains the Harness credential");
            Equal(true, cachedPayload.Contains("deepseek-harness", StringComparison.Ordinal), "balance cache identifies its sanitized source");

            responseMode = "unauthorized";
            var rejected = client.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(ObserverFailureKind.Authentication, rejected.Failure, "401 is classified as rejected Harness credentials");
            Equal(401, rejected.HttpStatus, "provider authentication failure preserves the safe HTTP status");
            Equal(true, rejected.IsCached, "provider failure falls back to the sanitized cache");
            Equal(42.50m, rejected.Snapshot?.TotalBalance, "provider failure preserves the last successful amount");
            var cachedSnapshot = plugin.RefreshAsync(now.AddMinutes(1), CancellationToken.None)
                .GetAwaiter()
                .GetResult();
            Equal(PluginHealthCode.Cached, cachedSnapshot.Health.Code, "failed refresh reports cached health");
            Equal(42.50m, cachedSnapshot.MiniCards.Single().Summary[0].Value.Decimal, "failed refresh keeps the cached amount visible");

            responseMode = "unavailable";
            var unavailable = client.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(ObserverFailureKind.BalanceUnavailable, unavailable.Failure, "provider is_available=false has an explicit failure kind");
            Equal(true, unavailable.IsCached, "an unavailable provider balance falls back to the last success");
            Equal(42.50m, unavailable.Snapshot?.TotalBalance, "an unavailable provider balance preserves the last successful amount");
            Equal(cachedPayload, File.ReadAllText(cachePath, Encoding.UTF8), "is_available=false never overwrites the successful balance cache");

            foreach (var forbiddenField in new[] { "authorization", "api_key", "prompt" })
            {
                var unsafeCache = Encoding.UTF8.GetBytes($$"""
                    {
                      "schema_version": 2,
                      "source": "deepseek-harness",
                      "provider": "deepseek-official",
                      "credential_fingerprint": "{{credentialFingerprint}}",
                      "observed_at": "{{now:O}}",
                      "is_available": true,
                      "currency": "CNY",
                      "total_balance": "42.50",
                      "topped_up_balance": "40.00",
                      "granted_balance": "2.50",
                      "{{forbiddenField}}": "must-not-survive"
                    }
                    """);
                Throws<InvalidDataException>(
                    () => AiGatewayObserverClient.ParseCache(unsafeCache, credentialFingerprint),
                    $"sanitized cache rejects the extra {forbiddenField} field");
            }

            const string switchedKey = "deepseek-second-account-secret";
            expectedKey = switchedKey;
            File.WriteAllText(
                Path.Combine(harnessHome, ".credentials.yaml"),
                $"{AiGatewayObserverClient.DefaultCredentialReference}: \"{switchedKey}\"\n",
                new UTF8Encoding(false));
            responseMode = "unauthorized";
            var switchedAccount = client.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(false, switchedAccount.IsCached, "a different Harness account cannot reuse the prior account cache");
            Equal<DeepSeekBalanceSnapshot?>(null, switchedAccount.Snapshot, "account switch never displays another account's amount");
            var requestsBeforeMissing = requests;
            File.Delete(Path.Combine(harnessHome, ".credentials.yaml"));
            Equal(false, AiGatewayObserverClient.HasLocalCredentials(harnessHome), "local probe reports missing Harness credentials");
            var missingCredential = client.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(ObserverFailureKind.MissingCredentials, missingCredential.Failure, "missing Harness credentials remain a configuration state");
            Equal(false, missingCredential.IsCached, "missing credentials cannot reveal a previous account cache");
            Equal(requestsBeforeMissing, requests, "missing-credential handling performs no provider request");
            expectedKey = key;
            File.WriteAllText(
                Path.Combine(harnessHome, ".credentials.yaml"),
                $"{AiGatewayObserverClient.DefaultCredentialReference}: \"{key}\"\n",
                new UTF8Encoding(false));

            var usd = AiGatewayObserverClient.Parse(
                """
                {
                  "is_available": true,
                  "balance_infos": [
                    {
                      "currency": "USD",
                      "total_balance": "7.25",
                      "topped_up_balance": "7.00",
                      "granted_balance": "0.25"
                    }
                  ]
                }
                """u8,
                now);
            Equal("USD", usd.Currency, "a single USD balance is selected when CNY is absent");
            Equal(7.25m, usd.TotalBalance, "USD balance keeps its exact amount");
            Throws<InvalidDataException>(
                () => AiGatewayObserverClient.Parse(
                    """
                    {
                      "is_available": true,
                      "balance_infos": [
                        { "currency": "EUR", "total_balance": "1", "topped_up_balance": "1", "granted_balance": "0" },
                        { "currency": "JPY", "total_balance": "2", "topped_up_balance": "2", "granted_balance": "0" }
                      ]
                    }
                    """u8,
                    now),
                "ambiguous non-preferred currencies are rejected instead of relabeled");

            var customHarnessHome = Path.Combine(dataRoot, "custom-harness");
            Directory.CreateDirectory(customHarnessHome);
            File.WriteAllText(
                Path.Combine(customHarnessHome, "settings.yaml"),
                "llm-deepseek:\n  apiKeyEnv: CUSTOM_DEEPSEEK_KEY\n",
                new UTF8Encoding(false));
            File.WriteAllText(
                Path.Combine(customHarnessHome, ".credentials.yaml"),
                "DEEPSEEK_API_KEY: default-value\nCUSTOM_DEEPSEEK_KEY: custom-value\n",
                new UTF8Encoding(false));
            Equal(
                "custom-value",
                AiGatewayObserverClient.ResolveHarnessCredential(customHarnessHome),
                "Harness provider apiKeyEnv selects its managed credential by reference");

            var paddedYamlHarnessHome = Path.Combine(dataRoot, "padded-yaml-harness");
            Directory.CreateDirectory(paddedYamlHarnessHome);
            File.WriteAllText(
                Path.Combine(paddedYamlHarnessHome, ".credentials.yaml"),
                "DEEPSEEK_API_KEY: \"  sk-valid  \"\n",
                new UTF8Encoding(false));
            Equal(
                "sk-valid",
                AiGatewayObserverClient.ResolveHarnessCredential(paddedYamlHarnessHome),
                "quoted Harness YAML credential values are trimmed before use");

            var paddedDotEnvHarnessHome = Path.Combine(dataRoot, "padded-dotenv-harness");
            Directory.CreateDirectory(paddedDotEnvHarnessHome);
            File.WriteAllText(
                Path.Combine(paddedDotEnvHarnessHome, ".env"),
                "DEEPSEEK_API_KEY=\"  sk-dotenv-valid  \"\n",
                new UTF8Encoding(false));
            Equal(
                "sk-dotenv-valid",
                AiGatewayObserverClient.ResolveHarnessCredential(paddedDotEnvHarnessHome),
                "quoted Harness dotenv credential values are trimmed before use");

            Equal(
                "lowercase-env-value",
                AiGatewayObserverClient.ParseDotEnv(
                    "deepseek_api_key=lowercase-env-value\n"u8,
                    AiGatewayObserverClient.DefaultCredentialReference),
                "Windows Harness .env credential references match without case sensitivity");
            Throws<InvalidDataException>(
                () => AiGatewayObserverClient.ParseDotEnv(
                    "DEEPSEEK_API_KEY=first-value\ndeepseek_api_key=second-value\n"u8,
                    AiGatewayObserverClient.DefaultCredentialReference),
                "Windows Harness .env rejects credential keys duplicated with different casing");

            foreach (var nonStringScalar in new[] { "true", "false", "null", "~", "123", "1.25" })
            {
                var credentialsYaml = Encoding.UTF8.GetBytes(
                    $"DEEPSEEK_API_KEY: {nonStringScalar}\n");
                Throws<InvalidDataException>(
                    () => AiGatewayObserverClient.ParseCredentialsDocument(
                        credentialsYaml,
                        AiGatewayObserverClient.DefaultCredentialReference),
                    $"Harness credentials reject the unquoted non-string YAML scalar {nonStringScalar}");
            }

            Equal(
                "single-quoted-value",
                AiGatewayObserverClient.ParseCredentialsDocument(
                    "'DEEPSEEK_API_KEY': 'single-quoted-value'\n"u8,
                    AiGatewayObserverClient.DefaultCredentialReference),
                "Harness credentials accept a legal single-quoted YAML key");
            Equal(
                "double-quoted-value",
                AiGatewayObserverClient.ParseCredentialsDocument(
                    "\"DEEPSEEK_API_KEY\": \"double-quoted-value\"\n"u8,
                    AiGatewayObserverClient.DefaultCredentialReference),
                "Harness credentials accept a legal double-quoted YAML key");
            Throws<InvalidDataException>(
                () => AiGatewayObserverClient.ParseCredentialsDocument(
                    "DEEPSEEK_API_KEY: valid-value\nBROKEN: [not-a-string]\n"u8,
                    AiGatewayObserverClient.DefaultCredentialReference),
                "an invalid unrelated entry makes the Harness-managed credential document fail closed");

            var emptyHarnessHome = Path.Combine(dataRoot, "empty-harness");
            Directory.CreateDirectory(emptyHarnessHome);
            var noKeyRequests = 0;
            using var noKeyHttp = new HttpClient(new RecordingHandler(_ =>
            {
                noKeyRequests++;
                return JsonResponse("{}");
            }));
            using var noKeyClient = new AiGatewayObserverClient(
                noKeyHttp,
                new Uri(AiGatewayObserverClient.OfficialBalanceEndpoint),
                TimeSpan.FromSeconds(1),
                emptyHarnessHome,
                Path.Combine(dataRoot, "no-key-cache.json"));
            var missing = noKeyClient.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();
            Equal(0, noKeyRequests, "missing Harness credentials never start a provider request");
            Equal(ObserverFailureKind.MissingCredentials, missing.Failure, "missing Harness credentials have a deterministic failure kind");
            Equal<DeepSeekBalanceSnapshot?>(null, missing.Snapshot, "missing Harness credentials do not fabricate an amount");

            using var malformedHttp = new HttpClient(new RecordingHandler(_ => JsonResponse(
                """
                {
                  "is_available": true,
                  "balance_infos": [
                    { "currency": "CNY", "total_balance": "99", "topped_up_balance": "1", "granted_balance": "2" }
                  ]
                }
                """)));
            using var malformedClient = new AiGatewayObserverClient(
                malformedHttp,
                new Uri(AiGatewayObserverClient.OfficialBalanceEndpoint),
                TimeSpan.FromSeconds(1),
                harnessHome,
                Path.Combine(dataRoot, "malformed-cache.json"));
            Equal(
                ObserverFailureKind.InvalidResponse,
                malformedClient.FetchAsync(CancellationToken.None).GetAwaiter().GetResult().Failure,
                "malformed provider balances are rejected safely");

            using var oversizedHttp = new HttpClient(new RecordingHandler(_ => new HttpResponseMessage(HttpStatusCode.OK)
            {
                Content = new ByteArrayContent(new byte[AiGatewayObserverClient.MaximumResponseBytes + 1]),
            }));
            using var oversizedClient = new AiGatewayObserverClient(
                oversizedHttp,
                new Uri(AiGatewayObserverClient.OfficialBalanceEndpoint),
                TimeSpan.FromSeconds(1),
                harnessHome,
                Path.Combine(dataRoot, "oversized-cache.json"));
            Equal(
                ObserverFailureKind.InvalidResponse,
                oversizedClient.FetchAsync(CancellationToken.None).GetAwaiter().GetResult().Failure,
                "oversized provider responses are rejected before parsing");

            using var timeoutHttp = new HttpClient(new AsyncRecordingHandler(async (_, cancellationToken) =>
            {
                await Task.Delay(Timeout.InfiniteTimeSpan, cancellationToken).ConfigureAwait(false);
                return JsonResponse("{}");
            }));
            using var timeoutClient = new AiGatewayObserverClient(
                timeoutHttp,
                new Uri(AiGatewayObserverClient.OfficialBalanceEndpoint),
                TimeSpan.FromMilliseconds(20),
                harnessHome,
                Path.Combine(dataRoot, "timeout-cache.json"));
            Equal(
                ObserverFailureKind.Timeout,
                timeoutClient.FetchAsync(CancellationToken.None).GetAwaiter().GetResult().Failure,
                "provider timeouts are classified without exposing credentials");

            Throws<ArgumentException>(
                () => new AiGatewayObserverClient(
                    new HttpClient(new RecordingHandler(_ => JsonResponse("{}"))),
                    new Uri("https://api.deepseek.com/user/balance?redirect=1"),
                    harnessHome: harnessHome,
                    cachePath: cachePath),
                "provider endpoint rejects query-bearing overrides");
        }
        finally
        {
            if (Directory.Exists(dataRoot)) Directory.Delete(dataRoot, recursive: true);
        }

        var coordinatorConstructors = typeof(QuotaCoordinator).GetConstructors(
            System.Reflection.BindingFlags.Public | System.Reflection.BindingFlags.Instance);
        Equal(
            false,
            coordinatorConstructors.SelectMany(constructor => constructor.GetParameters())
                .Any(parameter => parameter.Name?.Contains("gateway", StringComparison.OrdinalIgnoreCase) == true),
            "core coordinator remains decoupled from DeepSeek Harness transport details");
    }

    static HttpResponseMessage JsonResponse(string body) => new(HttpStatusCode.OK)
    {
        Content = new StringContent(body, Encoding.UTF8, "application/json"),
    };

    static void TestClaudeRetryAfterBackoff()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-claude-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        var previousConfigDirectory = Environment.GetEnvironmentVariable("CLAUDE_CONFIG_DIR");
        try
        {
            var credentialPath = Path.Combine(directory, ".credentials.json");
            WriteCredential(credentialPath, "token-a");
            Environment.SetEnvironmentVariable("CLAUDE_CONFIG_DIR", directory);

            using var handler = new ClaudeRateLimitHandler();
            using var client = new HttpClient(handler);
            var service = new ClaudeQuotaService(client);
            var first = service.FetchAsync(new AppSettings(), CancellationToken.None).GetAwaiter().GetResult();
            Equal(false, first.Health.Connected, "rate-limited Claude is disconnected");
            Equal(true, first.Health.Detail.Contains("Retry in 30m", StringComparison.Ordinal), "Retry-After is visible");

            var second = service.FetchAsync(new AppSettings(), CancellationToken.None).GetAwaiter().GetResult();
            Equal(false, second.Health.Connected, "active backoff remains disconnected");
            Equal(1, handler.Calls, "active Retry-After skips another HTTP request");

            WriteCredential(credentialPath, "token-b");
            var recovered = service.FetchAsync(new AppSettings(), CancellationToken.None).GetAwaiter().GetResult();
            Equal(true, recovered.Health.Connected, "updated credential bypasses stale backoff");
            Equal(2, handler.Calls, "updated credential retries HTTP request");
            Equal(true, handler.SawNoCache, "Claude usage requests bypass HTTP caches");
        }
        finally
        {
            Environment.SetEnvironmentVariable("CLAUDE_CONFIG_DIR", previousConfigDirectory);
            Directory.Delete(directory, true);
        }
    }

    static void TestClaudeExplicitOAuthRefresh()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-claude-refresh-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        var previousConfigDirectory = Environment.GetEnvironmentVariable("CLAUDE_CONFIG_DIR");
        try
        {
            var credentialPath = Path.Combine(directory, ".credentials.json");
            WriteCredential(credentialPath, "token-a", DateTimeOffset.UtcNow.AddHours(-1));
            Environment.SetEnvironmentVariable("CLAUDE_CONFIG_DIR", directory);

            using var handler = new ClaudeOAuthRefreshHandler();
            using var client = new HttpClient(handler);
            var service = new ClaudeQuotaService(client);
            var result = service.FetchAsync(
                new AppSettings { AutoRefreshClaudeOAuth = false },
                CancellationToken.None,
                allowOAuthRefresh: true).GetAwaiter().GetResult();

            Equal(true, result.Health.Connected, "explicit refresh recovers expired Claude OAuth");
            Equal(1, handler.RefreshCalls, "explicit refresh rotates OAuth once");
            Equal(1, handler.UsageCalls, "explicit refresh requests usage once");
            Equal(true, handler.SawRefreshedToken, "usage request uses refreshed OAuth token");
            Equal(
                38d,
                result.Cards.Single().Windows.Single(window => window.Label == "Fable").UsedPercent,
                "live Claude card exposes Fable quota");
            using var saved = JsonDocument.Parse(File.ReadAllText(credentialPath));
            var savedOAuth = saved.RootElement.ObjectProperty("claudeAiOauth")!.Value;
            Equal("token-b", savedOAuth.StringProperty("accessToken"), "refreshed access token is persisted");
            Equal("refresh-b", savedOAuth.StringProperty("refreshToken"), "rotating refresh token is persisted");
        }
        finally
        {
            Environment.SetEnvironmentVariable("CLAUDE_CONFIG_DIR", previousConfigDirectory);
            Directory.Delete(directory, true);
        }
    }

    static void WriteCredential(
        string path,
        string accessToken,
        DateTimeOffset? expiresAt = null)
    {
        File.WriteAllText(path, JsonSerializer.Serialize(new
        {
            claudeAiOauth = new
            {
                accessToken,
                refreshToken = "refresh",
                subscriptionType = "max",
                rateLimitTier = "default_claude_max_20x",
                expiresAt = (expiresAt ?? DateTimeOffset.UtcNow.AddHours(1)).ToUnixTimeMilliseconds(),
            },
        }));
    }
}
