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
                .Any(parameter => parameter.ParameterType == typeof(AiGatewayConnectionStore)
                    || parameter.Name?.Contains("gateway", StringComparison.OrdinalIgnoreCase) == true),
            "core coordinator remains decoupled from DeepSeek Harness transport details");
    }

    static void TestAiGatewayPluginPackage(string packagePath, string sha256)
    {
        var dataRoot = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-deepseek-harness-package-{Guid.NewGuid():N}");
        var harnessHome = Path.Combine(dataRoot, "empty-harness");
        var originalDshHome = Environment.GetEnvironmentVariable("DSH_HOME");
        Directory.CreateDirectory(dataRoot);
        Directory.CreateDirectory(harnessHome);
        try
        {
            using (var archive = System.IO.Compression.ZipFile.OpenRead(packagePath))
            {
                Equal(
                    false,
                    archive.Entries.Any(entry => string.Equals(
                        entry.FullName,
                        "observer-endpoint.v1.json",
                        StringComparison.OrdinalIgnoreCase)),
                    "DeepSeek Harness package contains no private observer endpoint asset");
            }

            Environment.SetEnvironmentVariable("DSH_HOME", harnessHome);
            var manager = new PluginPackageManager(dataRoot);
            var installed = manager.EnsureInstalled(packagePath, sha256);
            Equal(PluginIdentity.Id, installed.PluginId, "package installs under the stable plugin ID");
            Equal(
                installed.Path,
                manager.EnsureInstalled(packagePath, sha256).Path,
                "verified bundled installation is idempotent for the same plugin version");
            var credentialBroker = new RecordingPluginCredentialBroker();
            var proxy = manager.LoadProcessPlugins(credentialBroker).OfType<ProcessPluginProxy>().Single();
            try
            {
                Equal("1.2.5", proxy.Manifest.Version, "package advertises the shared frame protocol implementation");
                Equal("DeepSeek Harness", proxy.Manifest.DisplayName, "package advertises the Harness provider name");
                Equal(2, proxy.Manifest.Capabilities.Count, "package declares balance and local-discovery capabilities");
                Equal(true, proxy.Manifest.Capabilities.Contains("balance"), "package declares generic balance data");
                Equal(true, proxy.Manifest.Capabilities.Contains("local-credentials"), "package declares its local-only discovery probe");
                Equal(0, proxy.Manifest.CredentialSlots.Count, "package declares no host credential slots");
                Equal(
                    false,
                    Directory.EnumerateFiles(installed.Path, "*", SearchOption.AllDirectories)
                        .Any(path => string.Equals(
                            Path.GetFileName(path),
                            "observer-endpoint.v1.json",
                            StringComparison.OrdinalIgnoreCase)),
                    "installed plugin contains no private observer endpoint asset");
                proxy.StartAsync(
                        new PluginStartContext(
                            "acceptance",
                            Path.Combine(dataRoot, "plugin-data"),
                            DateTimeOffset.UtcNow),
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                Equal(true, proxy.ProcessId is not null, "native plugin completes the verified process handshake");
                Equal(0, proxy.Settings.Count, "native plugin exposes no host settings through the protocol");
                Equal(
                    false,
                    proxy.HasLocalCredentialsAsync(CancellationToken.None).AsTask().GetAwaiter().GetResult(),
                    "verified process probe reports no credentials in an isolated Harness home");
                Equal(
                    "DeepSeek Harness",
                    proxy.ReadLocalization("en")["zgstokenbar.provider.ai-gateway.title"],
                    "package localization is integrity-checked and readable");
                var snapshot = proxy.RefreshAsync(
                        new PluginRefreshContext(DateTimeOffset.UtcNow, "acceptance", 0),
                        CancellationToken.None)
                    .AsTask()
                    .GetAwaiter()
                    .GetResult();
                Equal(PluginHealthCode.MissingCredentials, snapshot.Health.Code, "an isolated empty Harness home reports missing provider credentials");
                Equal(0, snapshot.MiniCards.Count, "package acceptance does not contact DeepSeek without Harness credentials");
                Equal(0, credentialBroker.ResolveCalls, "DeepSeek Harness never calls the host credential broker");
            }
            finally
            {
                proxy.DisposeAsync().AsTask().GetAwaiter().GetResult();
            }
        }
        finally
        {
            Environment.SetEnvironmentVariable("DSH_HOME", originalDshHome);
            if (Directory.Exists(dataRoot)) Directory.Delete(dataRoot, recursive: true);
        }
    }

    static void TestObserverCredentialFormat()
    {
        const string endpoint = "https://fixture.example";
        const string token = "fixture-token";
        var legacy = Encoding.UTF8.GetBytes("""{"version":1,"endpoint":"https://fixture.example/","token":"fixture-token"}""");
        Equal((endpoint, token), ObserverCredentialStore.Decode(legacy)!.Value, "Read the v1 credential blob");
        var encoded = Encoding.UTF8.GetString(ObserverCredentialStore.Encode(endpoint, token));
        Equal("""{"version":1,"endpoint":"https://fixture.example","token":"fixture-token"}""", encoded, "Write the existing v1 layout");
        Equal("ZGSTokenBar:ai-gateway-balance", AiGatewayConnectionStore.TargetName, "Gateway credential target");
        Equal("ZGSTokenBar:sub2api-pool", Sub2ApiPoolConnectionStore.TargetName, "Pool credential target");
    }

    static void TestAiGatewayBalance()
    {
        var fallbackProxy = new RecordingProxy(new Uri("http://proxy.invalid:8080"));
        var observerProxy = new PrivateObserverProxy(fallbackProxy);
        var publicGateway = new Uri("https://gateway.example.com/internal/v1/balance");
        Equal(true, observerProxy.IsBypassed(new Uri("http://127.0.0.1:9192/internal/v1/balance")), "loopback observer bypasses the system proxy");
        Equal(false, observerProxy.IsBypassed(publicGateway), "public HTTPS gateway keeps the system proxy");
        Equal(false, observerProxy.IsBypassed(new Uri("https://observer.example.com:9443/")), "remote HTTPS observers keep the system proxy");
        Equal(fallbackProxy.Proxy, observerProxy.GetProxy(publicGateway), "proxy lookup was delegated");
        Equal(2, fallbackProxy.IsBypassedCalls, "non-private bypass decisions were delegated");
        Equal(1, fallbackProxy.GetProxyCalls, "public proxy lookup was delegated exactly once");

        Equal(true, AiGatewayEndpoint.TryNormalize(
            "https://observer.example.com:9443/" ,
            out var privateEndpoint), "HTTPS observer endpoint is allowed");
        Equal(
            "https://observer.example.com:9443",
            privateEndpoint,
            "observer endpoint is normalized");
        Equal(false, AiGatewayEndpoint.TryNormalize("http://gateway.example.com:9192", out _), "public HTTP endpoint is blocked");
        Equal(false, AiGatewayEndpoint.TryNormalize("https://gateway.example.com/path", out _), "endpoint paths are blocked");

        var now = DateTimeOffset.Parse("2026-08-14T08:00:00Z", CultureInfo.InvariantCulture);
        var token = "observer-test-token";
        var handler = new RecordingHandler(request =>
        {
            Equal("GET", request.Method.Method, "balance uses GET");
            Equal("Bearer", request.Headers.Authorization?.Scheme, "observer uses bearer auth");
            Equal(token, request.Headers.Authorization?.Parameter, "observer token is sent only as auth");
            return JsonResponse($$"""
                {
                  "schema_version": 1,
                  "source": "zgs-ai-gateway",
                  "provider": "deepseek",
                  "currency": "CNY",
                  "status": "available",
                  "total_balance": "12.3400",
                  "topped_up_balance": "10",
                  "granted_balance": "2.34",
                  "observed_at": "{{now:O}}"
                }
                """);
        });
        using (var http = new HttpClient(handler))
        {
            var service = new AiGatewayBalanceService(
                http,
                new MemoryAiGatewayConnectionStore(
                    new AiGatewayConnection("http://127.0.0.1:9192", token)));
            var result = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.Current, result.Health.Code, "available balance is current");
            Equal(1, result.Cards.Count, "available balance creates one service card");
            Equal(AiGatewayBalanceStatus.Available, result.Cards[0].Balance?.Status, "balance status is parsed");
            Equal(12.34m, result.Cards[0].Balance?.TotalBalance, "decimal balance is parsed exactly");
            Equal("ai-gateway.balance", result.Cards[0].Key, "balance card key is stable");
        }

        var staleHandler = new RecordingHandler(_ => JsonResponse($$"""
            {
              "schema_version": 1,
              "source": "zgs-ai-gateway",
              "provider": "deepseek",
              "currency": "CNY",
              "status": "available",
              "total_balance": "1",
              "topped_up_balance": null,
              "granted_balance": null,
              "observed_at": "{{now.AddMinutes(-16):O}}"
            }
            """));
        using (var http = new HttpClient(staleHandler))
        {
            var service = new AiGatewayBalanceService(
                http,
                new MemoryAiGatewayConnectionStore(
                    new AiGatewayConnection("http://127.0.0.1:9192", token)));
            var result = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.Cached, result.Health.Code, "old observation is cached");
            Equal(AiGatewayBalanceStatus.Stale, result.Cards.Single().Balance?.Status, "old observation is stale");
        }

        var unknownHandler = new RecordingHandler(_ => JsonResponse("""
            {
              "schema_version": 1,
              "source": "zgs-ai-gateway",
              "provider": "deepseek",
              "currency": "CNY",
              "status": "unknown",
              "total_balance": null,
              "topped_up_balance": null,
              "granted_balance": null,
              "observed_at": null
            }
            """));
        using (var http = new HttpClient(unknownHandler))
        {
            var service = new AiGatewayBalanceService(
                http,
                new MemoryAiGatewayConnectionStore(
                    new AiGatewayConnection("http://127.0.0.1:9192", token)));
            var result = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(AiGatewayBalanceStatus.Unknown, result.Cards.Single().Balance?.Status, "unknown balance stays unknown without an observation");
        }

        var invalidHandler = new RecordingHandler(_ => JsonResponse("{\"schema_version\":1,\"unexpected\":true}"));
        using (var http = new HttpClient(invalidHandler))
        {
            var service = new AiGatewayBalanceService(
                http,
                new MemoryAiGatewayConnectionStore(
                    new AiGatewayConnection("http://127.0.0.1:9192", token)));
            var result = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.HttpError, result.Health.Code, "unexpected response schema is rejected");
            Equal(0, result.Cards.Count, "invalid response never becomes a card");
        }

        var previousCard = new QuotaCard(
            "ai-gateway.balance",
            ProviderKind.AiGateway,
            "AI 网关",
            null,
            "#8b5cf6",
            true,
            [new QuotaWindow("AI", null, null, TimeSpan.Zero)])
        {
            CapturedAt = now.AddMinutes(-1),
            IsService = true,
            Balance = new AiGatewayBalance(
                AiGatewayBalanceStatus.Available,
                "CNY",
                4m,
                3m,
                1m,
                now.AddMinutes(-1)),
        };
        var previous = new QuotaSnapshot(
            [previousCard],
            [new ProviderHealth(ProviderKind.AiGateway, true, "current", ProviderHealthCode.Current)],
            now.AddMinutes(-1));
        var usage = new AiGatewayUsageSummary(
            "CNY",
            AiGatewayBalanceStatus.Available,
            new AiGatewayUsagePeriod(8, 7_000, 1_500, 8_500, 5_600, 1_400, 0, 80m, 0.0043m),
            new AiGatewayUsagePeriod(91, 120_000, 24_000, 144_000, 98_000, 20_000, 2_000, 83.05m, 0.0723m),
            now);
        Equal("UTC 今日 8 次 · 8.50K Token", NativeText.For("zh-CN").AiGatewayTodayUsage(usage), "Chinese AI Gateway daily usage summary");
        Equal("UTC today 8 req · 8.50K tokens", NativeText.For("en").AiGatewayTodayUsage(usage), "English AI Gateway daily usage summary");
        Equal("成本 ¥0.0043 · 缓存 80.0%", NativeText.For("zh-CN").AiGatewayUsageDetail(usage), "Chinese AI Gateway cost and cache summary");
        Equal("Cost ¥0.0043 · Cache 80.0%", NativeText.For("en").AiGatewayUsageDetail(usage), "English AI Gateway cost and cache summary");
        Equal("¥0.0043", NativeText.FormatCnyCost(usage.Today.EstimatedCostCny), "small CNY cost remains visible");
        var merged = QuotaCoordinator.MergeResults(
            [new ProviderResult(
                ProviderKind.AiGateway,
                [],
                new ProviderHealth(
                    ProviderKind.AiGateway,
                    false,
                    "unavailable",
                    ProviderHealthCode.Timeout))],
            previous,
            now);
        Equal(AiGatewayBalanceStatus.Stale, merged.Cards.Single().Balance?.Status, "failed refresh preserves a stale balance card");

        var firstFailure = QuotaCoordinator.MergeResults(
            [new ProviderResult(
                ProviderKind.AiGateway,
                [],
                new ProviderHealth(
                    ProviderKind.AiGateway,
                    false,
                    "unavailable",
                    ProviderHealthCode.Timeout))],
            null,
            now);
        Equal(1, firstFailure.Cards.Count, "first AI Gateway failure keeps the DeepSeek service visible");
        Equal(true, firstFailure.Cards.Single().IsService, "AI Gateway failure fallback remains a service card");
        Equal(AiGatewayBalanceStatus.Unavailable, firstFailure.Cards.Single().Balance?.Status, "AI Gateway failure fallback is explicitly unavailable");
        Equal<decimal?>(null, firstFailure.Cards.Single().Balance?.TotalBalance, "AI Gateway failure fallback never invents a balance");

        var directory = Path.Combine(Path.GetTempPath(), $"wmt-ai-gateway-{Guid.NewGuid():N}");
        try
        {
            var store = new AppSettingsStore(directory, Path.Combine(directory, "legacy.json"));
            store.SaveCache(previous);
            var loaded = store.LoadCache(now.AddMinutes(20));
            Equal(AiGatewayBalanceStatus.Stale, loaded?.Cards.Single().Balance?.Status, "cached balance ages to stale");
        }
        finally
        {
            if (Directory.Exists(directory)) Directory.Delete(directory, true);
        }

        using var logo = new Bitmap(24, 24);
        using var resetClock = new Bitmap(11, 11);
        Equal(
            "deepseek-v4-flash · 只读",
            NativeText.For("zh-CN").AiGatewayModel,
            "AI Gateway hover identifies the current DeepSeek model");
        Equal(
            "deepseek-v4-flash · read-only",
            NativeText.For("en").AiGatewayModel,
            "English AI Gateway hover identifies the current DeepSeek model");
        foreach (var locale in new[] { "zh-CN", "en" })
        {
            foreach (var dpi in new[] { 96, 144, 192 })
            {
                using var popover = new QuotaPopoverForm();
                using var bitmap = popover.RenderForTest(
                    new QuotaPopoverContent(
                        previousCard,
                        previousCard.Windows.Single(),
                        null,
                        now,
                        null,
                        false,
                        usage),
                    NativeText.For(locale),
                    logo,
                    resetClock,
                    dpi,
                    now);
                Equal(true, bitmap.Width > 0 && bitmap.Height > 0, $"{locale} {dpi} DPI AI Gateway popover renders");
            }
        }
    }

    static void TestBuildIdentityPayloadFixtures()
    {
        var root = Path.Combine(Path.GetTempPath(), $"ztb-build-identity-{Guid.NewGuid():N}");
        var candidateDirectory = Path.Combine(root, "candidate");
        var runningDirectory = Path.Combine(root, "running");
        var copiedDirectory = Path.Combine(root, "copied");
        var fallbackDirectory = Path.Combine(root, "fallback");
        Directory.CreateDirectory(candidateDirectory);
        Directory.CreateDirectory(runningDirectory);
        Directory.CreateDirectory(copiedDirectory);
        Directory.CreateDirectory(fallbackDirectory);
        try
        {
            const string semanticVersion = "3.0.0";
            var candidatePayload = Encoding.UTF8.GetBytes($"version={semanticVersion}\nimplementation=candidate\n");
            var runningPayload = Encoding.UTF8.GetBytes($"version={semanticVersion}\nimplementation=running\n");
            File.WriteAllBytes(Path.Combine(candidateDirectory, "ZGSTokenBar.dll"), candidatePayload);
            File.WriteAllBytes(Path.Combine(candidateDirectory, "ZGSTokenBar.exe"), Encoding.UTF8.GetBytes("fallback decoy"));
            File.WriteAllBytes(Path.Combine(runningDirectory, "ZGSTokenBar.dll"), runningPayload);
            File.WriteAllBytes(Path.Combine(copiedDirectory, "ZGSTokenBar.dll"), candidatePayload);
            File.WriteAllBytes(Path.Combine(fallbackDirectory, "ZGSTokenBar.exe"), runningPayload);

            var candidateId = FixtureBuildId(candidateDirectory);
            var runningId = FixtureBuildId(runningDirectory);
            Equal(false, string.Equals(candidateId, runningId, StringComparison.Ordinal), "same semantic version has distinct payload identities");
            Equal(candidateId, FixtureBuildId(copiedDirectory), "same payload has the same build identity");
            Equal(true, candidateId is not null
                && candidateId.Length == 64
                && candidateId == candidateId.ToLowerInvariant(), "build identity is a full lowercase digest");
            Equal(".exe", Path.GetExtension(FixtureArtifact(fallbackDirectory)), "missing DLL uses the executable payload");
            Equal<string?>(null, FixtureBuildId(Path.Combine(root, "missing")), "missing payload has no build identity");
        }
        finally
        {
            if (Directory.Exists(root)) Directory.Delete(root, true);
        }

        static string FixtureArtifact(string directory)
        {
            var libraryPath = Path.Combine(directory, "ZGSTokenBar.dll");
            return File.Exists(libraryPath) ? libraryPath : Path.Combine(directory, "ZGSTokenBar.exe");
        }

        static string? FixtureBuildId(string directory)
        {
            try
            {
                using var stream = File.OpenRead(FixtureArtifact(directory));
                return Convert.ToHexString(SHA256.HashData(stream)).ToLowerInvariant();
            }
            catch (Exception exception) when (
                exception is IOException
                    or UnauthorizedAccessException
                    or ArgumentException
                    or NotSupportedException
                    or System.Security.SecurityException
                    or CryptographicException)
            {
                return null;
            }
        }
    }

    static void TestSub2ApiPool()
    {
        Equal(true, Sub2ApiPoolEndpoint.TryNormalize(
            "https://observer.example.com:9443/",
            out var privateEndpoint), "HTTPS aggregate observer endpoint is allowed");
        Equal(
            "https://observer.example.com:9443",
            privateEndpoint,
            "aggregate observer endpoint is normalized");
        Equal(false, Sub2ApiPoolEndpoint.TryNormalize("http://observer.example.com:9443", out _), "remote plaintext observer is blocked");
        Equal(true, Sub2ApiPoolEndpoint.TryNormalize("https://gateway.example.com:9443", out _), "remote HTTPS observer is allowed");

        var now = DateTimeOffset.Parse("2026-08-18T08:00:00Z", CultureInfo.InvariantCulture);
        var token = "sub2api-observer-test-token";
        var availableBody = $$"""
            {
              "schema_version": 1,
              "source": "zgs-sub2api",
              "status": "available",
              "available_accounts": 2,
              "total_accounts": 2,
              "rate_limited_accounts": 0,
              "error_accounts": 0,
              "free_concurrency": 4,
              "max_concurrency": 4,
              "observed_at": "{{now:O}}"
            }
            """;
        Sub2ApiPoolFetchResult availableResult;
        using (var http = new HttpClient(new RecordingHandler(request =>
        {
            Equal("GET", request.Method.Method, "Sub2API pool uses GET");
            Equal("/internal/v1/sub2api-pool", request.RequestUri?.AbsolutePath, "Sub2API uses only the observer pool route");
            Equal("Bearer", request.Headers.Authorization?.Scheme, "Sub2API observer uses bearer auth");
            Equal(token, request.Headers.Authorization?.Parameter, "Sub2API token is sent only as auth");
            return JsonResponse(availableBody);
        })))
        {
            var service = new Sub2ApiPoolService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(privateEndpoint, token)));
            availableResult = service.FetchAsync(now).GetAwaiter().GetResult();
        }
        Equal(ProviderHealthCode.Current, availableResult.Code, "available Sub2API pool is current");
        var pool = availableResult.Pool ?? throw new InvalidOperationException("available Sub2API pool is missing");
        Equal(Sub2ApiPoolStatus.Available, pool.Status, "Sub2API available state is parsed");
        Equal(2, pool.AvailableAccounts, "two schedulable accounts are preserved");
        Equal(2, pool.TotalAccounts, "two configured accounts are preserved");
        Equal("2/2", Sub2ApiPoolFormatting.AccountPair(pool), "two fully available accounts display as 2/2, not a summed percentage");
        Equal("4/4", Sub2ApiPoolFormatting.ConcurrencyPair(pool), "free concurrency is displayed as a pair");
        Equal("可用账号 2/2", NativeText.For("zh-CN").Sub2ApiPoolAvailableAccounts(pool), "Chinese pool label is concise");
        Equal("Available accounts 2/2", NativeText.For("en").Sub2ApiPoolAvailableAccounts(pool), "English pool label is concise");

        var usageBody = $$"""
            {
              "schema_version": 1,
              "source": "zgs-sub2api",
              "status": "available",
              "today_requests": 19,
              "today_input_tokens": 1200,
              "today_output_tokens": 340,
              "today_cache_creation_tokens": 0,
              "today_cache_read_tokens": 80,
              "today_tokens": 1540,
              "total_requests": 2430,
              "total_input_tokens": 120000,
              "total_output_tokens": 34000,
              "total_cache_creation_tokens": 0,
              "total_cache_read_tokens": 8000,
              "total_tokens": 154000,
              "observed_at": "{{now:O}}"
            }
            """;
        Sub2ApiUsageFetchResult usageResult;
        using (var http = new HttpClient(new RecordingHandler(request =>
        {
            Equal("GET", request.Method.Method, "Sub2API usage uses GET");
            Equal("/internal/v1/sub2api-usage", request.RequestUri?.AbsolutePath, "Sub2API uses only the observer usage route");
            Equal("Bearer", request.Headers.Authorization?.Scheme, "Sub2API usage uses bearer auth");
            Equal(token, request.Headers.Authorization?.Parameter, "Sub2API usage token is sent only as auth");
            return JsonResponse(usageBody);
        })))
        {
            var service = new Sub2ApiUsageService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(privateEndpoint, token)));
            usageResult = service.FetchAsync(now).GetAwaiter().GetResult();
        }
        Equal(ProviderHealthCode.Current, usageResult.Code, "available Sub2API usage is current");
        var usage = usageResult.Usage ?? throw new InvalidOperationException("available Sub2API usage is missing");
        Equal(Sub2ApiUsageStatus.Available, usage.Status, "Sub2API usage state is parsed");
        Equal(19L, usage.TodayRequests, "today request count is preserved");
        Equal(1540L, usage.TodayTokens, "today proxy tokens are preserved");
        Equal(2430L, usage.TotalRequests, "total request count is preserved");
        Equal(154000L, usage.TotalTokens, "total proxy tokens are preserved");
        Equal("1.54K", NativeText.For("zh-CN").Sub2ApiUsageCompact(usage), "Sub2API Mini displays today's token count");

        var quotaBody = $$"""
            {
              "schema_version": 1,
              "source": "zgs-sub2api",
              "status": "available",
              "account_count": 2,
              "five_hour_account_count": 2,
              "five_hour_remaining_percent": 65,
              "five_hour_remaining_account_equivalents": 1.3,
              "seven_day_account_count": 2,
              "seven_day_remaining_percent": 65,
              "seven_day_remaining_account_equivalents": 1.3,
              "observed_at": "{{now:O}}"
            }
            """;
        Sub2ApiQuotaFetchResult quotaResult;
        using (var http = new HttpClient(new RecordingHandler(request =>
        {
            Equal("GET", request.Method.Method, "Sub2API quota uses GET");
            Equal("/internal/v1/sub2api-quota", request.RequestUri?.AbsolutePath, "Sub2API uses only the observer quota route");
            Equal("Bearer", request.Headers.Authorization?.Scheme, "Sub2API quota uses bearer auth");
            Equal(token, request.Headers.Authorization?.Parameter, "Sub2API quota token is sent only as auth");
            return JsonResponse(quotaBody);
        })))
        {
            var service = new Sub2ApiQuotaService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(privateEndpoint, token)));
            quotaResult = service.FetchAsync(now).GetAwaiter().GetResult();
        }
        Equal(ProviderHealthCode.Current, quotaResult.Code, "available Sub2API quota is current");
        var quota = quotaResult.Quota ?? throw new InvalidOperationException("available Sub2API quota is missing");
        Equal(Sub2ApiQuotaStatus.Available, quota.Status, "Sub2API quota state is parsed");
        Equal(2, quota.AccountCount, "Sub2API quota keeps the de-duplicated account count");
        Equal(2, quota.SevenDayAccountCount, "Sub2API quota keeps seven-day coverage");
        Equal(65d, quota.SevenDayRemainingPercent, "Sub2API quota keeps normalized seven-day remaining percent");
        Equal(1.3d, quota.SevenDayRemainingAccountEquivalents, "Sub2API quota keeps account-equivalent capacity");
        Equal("65%", NativeText.For("zh-CN").Sub2ApiQuotaCompact(quota), "Sub2API Mini omits the aggregate quota window label");
        Equal(
            "7d 额度汇总 1.30/2 账号份额",
            NativeText.For("zh-CN").Sub2ApiQuotaWindowDetails(Sub2ApiQuotaFormatting.PreferredWindow(quota)!),
            "Sub2API quota detail shows the summed account-equivalent capacity");
        Equal(
            "可用账号 4/12 · 并发 4/4",
            NativeText.For("zh-CN").Sub2ApiUsagePool(pool with { AvailableAccounts = 4, TotalAccounts = 12 }),
            "Sub2API quota detail distinguishes pool availability from quota coverage");

        var accountAvailabilityBody = $$"""
            {
              "schema_version": 1,
              "source": "zgs-sub2api",
              "status": "available",
              "coverage": "complete",
              "eligible_account_count": 2,
              "readable_account_count": 2,
              "aggregate_remaining_percent": 65,
              "remaining_account_equivalents": 1.3,
              "accounts": [
                { "slot": 1, "state": "available", "remaining_percent": 80 },
                { "slot": 2, "state": "available", "remaining_percent": 50 }
              ],
              "observed_at": "{{now:O}}"
            }
            """;
        Sub2ApiAccountAvailabilityFetchResult accountAvailabilityResult;
        using (var http = new HttpClient(new RecordingHandler(request =>
        {
            Equal("GET", request.Method.Method, "Sub2API account availability uses GET");
            Equal(
                "/internal/v1/sub2api-account-availability",
                request.RequestUri?.AbsolutePath,
                "Sub2API uses only the anonymous account availability route");
            Equal("Bearer", request.Headers.Authorization?.Scheme, "Sub2API account availability uses bearer auth");
            Equal(token, request.Headers.Authorization?.Parameter, "Sub2API account availability token is sent only as auth");
            return JsonResponse(accountAvailabilityBody);
        })))
        {
            var service = new Sub2ApiAccountAvailabilityService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(privateEndpoint, token)));
            accountAvailabilityResult = service.FetchAsync(now).GetAwaiter().GetResult();
        }
        Equal(ProviderHealthCode.Current, accountAvailabilityResult.Code, "available Sub2API account availability is current");
        var accountAvailability = accountAvailabilityResult.Availability
            ?? throw new InvalidOperationException("available Sub2API account availability is missing");
        Equal(Sub2ApiQuotaStatus.Available, accountAvailability.Status, "Sub2API account availability state is parsed");
        Equal(2, accountAvailability.Accounts?.Count, "anonymous account count is preserved");
        Equal(1, accountAvailability.Accounts?[0].Slot, "first anonymous account slot is preserved");
        Equal(80d, accountAvailability.Accounts?[0].RemainingPercent, "first account availability is preserved");
        Equal(65d, Sub2ApiAccountAvailabilityFormatting.MeanRemainingPercent(accountAvailability), "account availability mean is normalized");
        Equal("65%", NativeText.For("zh-CN").Sub2ApiAccountAvailabilityCompact(accountAvailability), "Sub2API Mini displays current availability without a window label");

        var staleBody = $$"""
            {
              "schema_version": 1,
              "source": "zgs-sub2api",
              "status": "available",
              "available_accounts": 1,
              "total_accounts": 2,
              "rate_limited_accounts": 1,
              "error_accounts": 0,
              "free_concurrency": 1,
              "max_concurrency": 2,
              "observed_at": "{{now.AddMinutes(-16):O}}"
            }
            """;
        using (var http = new HttpClient(new RecordingHandler(_ => JsonResponse(staleBody))))
        {
            var service = new Sub2ApiPoolService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(privateEndpoint, token)));
            var stale = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.Cached, stale.Code, "old Sub2API observation is cached");
            Equal(Sub2ApiPoolStatus.Stale, stale.Pool?.Status, "old Sub2API observation is stale");
        }

        using (var http = new HttpClient(new RecordingHandler(_ => JsonResponse("{\"schema_version\":1,\"unexpected\":true}"))))
        {
            var service = new Sub2ApiPoolService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(privateEndpoint, token)));
            var invalid = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.HttpError, invalid.Code, "invalid Sub2API schema is rejected");
            Equal<Sub2ApiPoolAvailability?>(null, invalid.Pool, "invalid Sub2API schema never becomes a pool");
        }

        using (var http = new HttpClient(new RecordingHandler(_ => JsonResponse("{\"schema_version\":1,\"unexpected\":true}"))))
        {
            var service = new Sub2ApiUsageService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(privateEndpoint, token)));
            var invalid = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.HttpError, invalid.Code, "invalid Sub2API usage schema is rejected");
            Equal<Sub2ApiUsageSummary?>(null, invalid.Usage, "invalid Sub2API schema never becomes usage");
        }
        using (var http = new HttpClient(new RecordingHandler(_ => JsonResponse("{\"schema_version\":1,\"unexpected\":true}"))))
        {
            var service = new Sub2ApiQuotaService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(privateEndpoint, token)));
            var invalid = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.HttpError, invalid.Code, "invalid Sub2API quota schema is rejected");
            Equal<Sub2ApiQuotaSummary?>(null, invalid.Quota, "invalid Sub2API schema never becomes quota");
        }
        using (var http = new HttpClient(new RecordingHandler(_ => JsonResponse($$"""
            {
              "schema_version": 1,
              "source": "zgs-sub2api",
              "status": "available",
              "coverage": "complete",
              "eligible_account_count": 1,
              "readable_account_count": 1,
              "aggregate_remaining_percent": 65,
              "remaining_account_equivalents": 0.65,
              "accounts": [
                { "slot": 1, "state": "available", "remaining_percent": 65, "account_id": "must-not-leave-worker" }
              ],
              "observed_at": "{{now:O}}"
            }
            """))))
        {
            var service = new Sub2ApiAccountAvailabilityService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(privateEndpoint, token)));
            var invalid = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.HttpError, invalid.Code, "account identity is rejected from the anonymous availability schema");
            Equal<Sub2ApiAccountAvailabilitySummary?>(null, invalid.Availability, "identity-bearing data never becomes account availability");
        }

        var serviceCard = new QuotaCard(
            "codex.api-service",
            ProviderKind.Codex,
            "API · 1",
            "API key",
            "#10a37f",
            true,
            [new QuotaWindow("API", null, null, TimeSpan.Zero)])
        {
            CapturedAt = now,
            IsService = true,
            ServiceCount = 1,
            ServiceDisplayName = "sub2api",
        };
        var snapshot = new QuotaSnapshot(
            [serviceCard],
            [new ProviderHealth(ProviderKind.Codex, false, "API service", ProviderHealthCode.Unavailable)],
            now);
        var ordinarySnapshot = new QuotaSnapshot(
            [serviceCard with { IsService = false, ServiceDisplayName = null }],
            snapshot.Health,
            now);
        Equal(
            ordinarySnapshot,
            QuotaCoordinator.AttachSub2ApiPool(ordinarySnapshot, null, availableResult),
            "configured observer does not create a service card without an active API service");
        Equal(
            ordinarySnapshot,
            QuotaCoordinator.AttachSub2ApiUsage(ordinarySnapshot, null, usageResult),
            "observer usage remains hidden without an active API service");
        Equal(
            ordinarySnapshot,
            QuotaCoordinator.AttachSub2ApiQuota(ordinarySnapshot, null, quotaResult),
            "observer quota remains hidden without an active API service");
        Equal(
            ordinarySnapshot,
            QuotaCoordinator.AttachSub2ApiAccountAvailability(
                ordinarySnapshot,
                null,
                accountAvailabilityResult),
            "observer availability remains hidden without an active API service");
        var attached = QuotaCoordinator.AttachSub2ApiPool(snapshot, null, availableResult);
        Equal(pool, attached.Cards.Single().Sub2ApiPool, "pool attaches only to the existing sub2api service card");
        var attachedUsage = QuotaCoordinator.AttachSub2ApiUsage(attached, null, usageResult);
        Equal(usage, attachedUsage.Cards.Single().Sub2ApiUsage, "usage attaches to the existing sub2api service card");
        var attachedQuota = QuotaCoordinator.AttachSub2ApiQuota(attachedUsage, null, quotaResult);
        Equal(quota, attachedQuota.Cards.Single().Sub2ApiQuota, "quota attaches only to the existing sub2api service card");
        var attachedAccountAvailability = QuotaCoordinator.AttachSub2ApiAccountAvailability(
            attachedQuota,
            null,
            accountAvailabilityResult);
        Equal(
            accountAvailability,
            attachedAccountAvailability.Cards.Single().Sub2ApiAccountAvailability,
            "anonymous account availability attaches only to the existing sub2api service card");

        var staleAttached = QuotaCoordinator.AttachSub2ApiPool(
            snapshot,
            attached,
            new Sub2ApiPoolFetchResult(null, ProviderHealthCode.Timeout));
        Equal(Sub2ApiPoolStatus.Stale, staleAttached.Cards.Single().Sub2ApiPool?.Status, "temporary observer failure keeps only a stale pool snapshot");
        var staleUsageAttached = QuotaCoordinator.AttachSub2ApiUsage(
            attached,
            attachedUsage,
            new Sub2ApiUsageFetchResult(null, ProviderHealthCode.Timeout));
        Equal(Sub2ApiUsageStatus.Stale, staleUsageAttached.Cards.Single().Sub2ApiUsage?.Status, "temporary observer failure keeps only stale usage");
        var staleQuotaAttached = QuotaCoordinator.AttachSub2ApiQuota(
            attachedUsage,
            attachedQuota,
            new Sub2ApiQuotaFetchResult(null, ProviderHealthCode.Timeout));
        Equal(Sub2ApiQuotaStatus.Stale, staleQuotaAttached.Cards.Single().Sub2ApiQuota?.Status, "temporary observer failure keeps only stale quota");
        var staleAccountAvailabilityAttached = QuotaCoordinator.AttachSub2ApiAccountAvailability(
            attachedQuota,
            attachedAccountAvailability,
            new Sub2ApiAccountAvailabilityFetchResult(null, ProviderHealthCode.Timeout));
        Equal(
            Sub2ApiQuotaStatus.Stale,
            staleAccountAvailabilityAttached.Cards.Single().Sub2ApiAccountAvailability?.Status,
            "temporary observer failure keeps only stale account availability");

        using (var mini = new BarForm(
            new AppSettings { Locale = "zh-CN", EnableAnimations = false },
            attachedAccountAvailability,
            renderOnly: true,
            renderDpi: 96,
            activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex }))
        {
            mini.CreateControl();
            using var bitmap = new Bitmap(mini.ClientSize.Width, mini.ClientSize.Height, PixelFormat.Format32bppPArgb);
            mini.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
            Equal(TaskbarMiniLayoutMath.ServiceCardWidth, mini.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.Codex).Width, "Sub2API Mini retains compact service width");
            Equal(true, Enumerable.Range(0, bitmap.Width).Any(x => Enumerable.Range(0, bitmap.Height).Any(y => bitmap.GetPixel(x, y).A > 0)), "Sub2API Mini renders visible pixels");
        }

        var plusCard = new QuotaCard(
            "codex.plus",
            ProviderKind.Codex,
            "Codex · 1",
            "plus",
            "#10a37f",
            true,
            [new QuotaWindow("7d", 31, now.AddDays(4), TimeSpan.FromDays(7))]);
        var stackedSnapshot = new QuotaSnapshot(
            [plusCard, attachedAccountAvailability.Cards.Single()],
            [new ProviderHealth(ProviderKind.Codex, true, "current", ProviderHealthCode.Current)],
            now);

        using (var stackedMini = new BarForm(
            new AppSettings { Locale = "zh-CN", EnableAnimations = false },
            stackedSnapshot,
            renderOnly: true,
            renderDpi: 96,
            activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex }))
        {
            stackedMini.CreateControl();
            using var bitmap = new Bitmap(stackedMini.ClientSize.Width, stackedMini.ClientSize.Height, PixelFormat.Format32bppPArgb);
            stackedMini.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
            Equal(TaskbarMiniLayoutMath.CardWidth, stackedMini.GetMiniAreaStates().Single(area => area.AreaId == MiniAreaIds.Codex).Width, "stacked Codex Mini keeps a full-width service row");

            Equal(true, stackedMini.ClientSize.Width <= GlassDockLayout.Width, "stacked Codex stays inside the bounded dock");
            var quotaRingVisible = Enumerable.Range(0, bitmap.Width)
                .Any(x => Enumerable.Range(0, bitmap.Height)
                    .Select(y => bitmap.GetPixel(x, y))
                    .Any(pixel => pixel.G >= 140 && pixel.B >= 80));
            Equal(true, quotaRingVisible, "stacked Codex paints a quota ring inside the glass dock");
        }

        using var popover = new QuotaPopoverForm();
        using var providerLogo = new Bitmap(24, 24);
        using var resetClock = new Bitmap(10, 10);
        using var popoverBitmap = popover.RenderForTest(
            new QuotaPopoverContent(attachedAccountAvailability.Cards.Single(), serviceCard.Windows.Single(), null, now, null, false),
            NativeText.For("zh-CN"),
            providerLogo,
            resetClock,
            96,
            now);
        Equal(
            new Size(
                QuotaPopoverForm.LogicalBodyWidth,
                QuotaPopoverForm.AccountAvailabilityBodyHeight(2, includeProgressRail: true) + 8),
            popoverBitmap.Size,
            "Sub2API account availability popover retains deterministic dimensions");
    }

    static void TestSub2ApiAccountAvailabilityContract()
    {
        var now = DateTimeOffset.Parse("2026-08-18T08:00:00Z", CultureInfo.InvariantCulture);
        const string endpoint = "https://observer.example.com:9443";
        const string token = "synthetic-sub2api-observer-token";

        Equal(1, QuotaPopoverForm.AccountAvailabilityColumnCount(2), "two Sub2API accounts use one vertical column");
        Equal(2, QuotaPopoverForm.AccountAvailabilityColumnCount(6), "six Sub2API accounts use two columns");
        Equal(3, QuotaPopoverForm.AccountAvailabilityColumnCount(12), "twelve Sub2API accounts use three columns");

        static string JsonInt(int? value) => value?.ToString(CultureInfo.InvariantCulture) ?? "null";
        static string JsonDouble(double? value) => value?.ToString("0.####", CultureInfo.InvariantCulture) ?? "null";
        static string JsonTimestamp(DateTimeOffset? value) => value is { } timestamp
            ? JsonSerializer.Serialize(timestamp.ToUniversalTime().ToString("O", CultureInfo.InvariantCulture))
            : "null";
        static string Payload(
            string status,
            string coverage,
            int? eligible,
            int? readable,
            double? aggregate,
            double? equivalents,
            string accounts,
            DateTimeOffset? observedAt) => $$"""
            {
              "schema_version": 1,
              "source": "zgs-sub2api",
              "status": "{{status}}",
              "coverage": "{{coverage}}",
              "eligible_account_count": {{JsonInt(eligible)}},
              "readable_account_count": {{JsonInt(readable)}},
              "aggregate_remaining_percent": {{JsonDouble(aggregate)}},
              "remaining_account_equivalents": {{JsonDouble(equivalents)}},
              "accounts": {{accounts}},
              "observed_at": {{JsonTimestamp(observedAt)}}
            }
            """;

        Sub2ApiAccountAvailabilityFetchResult Fetch(string body)
        {
            using var http = new HttpClient(new RecordingHandler(request =>
            {
                Equal("GET", request.Method.Method, "anonymous availability uses GET");
                Equal(
                    "/internal/v1/sub2api-account-availability",
                    request.RequestUri?.AbsolutePath,
                    "anonymous availability uses only the v1 route");
                Equal("Bearer", request.Headers.Authorization?.Scheme, "anonymous availability uses bearer auth");
                Equal(token, request.Headers.Authorization?.Parameter, "anonymous availability keeps identity in auth only");
                return JsonResponse(body);
            }));
            var service = new Sub2ApiAccountAvailabilityService(
                http,
                new MemorySub2ApiPoolConnectionStore(new Sub2ApiPoolConnection(endpoint, token)));
            return service.FetchAsync(now).GetAwaiter().GetResult();
        }

        void Reject(string body, string label)
        {
            var result = Fetch(body);
            Equal(ProviderHealthCode.HttpError, result.Code, $"{label} is rejected");
            Equal<Sub2ApiAccountAvailabilitySummary?>(null, result.Availability, $"{label} yields no state");
        }

        var completeAccounts = "["
            + "{\"slot\":1,\"state\":\"available\",\"remaining_percent\":92},"
            + "{\"slot\":2,\"state\":\"available\",\"remaining_percent\":77},"
            + "{\"slot\":3,\"state\":\"available\",\"remaining_percent\":64},"
            + "{\"slot\":4,\"state\":\"available\",\"remaining_percent\":51},"
            + "{\"slot\":5,\"state\":\"available\",\"remaining_percent\":36}]";
        var complete = Fetch(Payload("available", "complete", 5, 5, 64, 3.2, completeAccounts, now));
        Equal(ProviderHealthCode.Current, complete.Code, "complete availability is current");
        var completeSummary = complete.Availability ?? throw new InvalidOperationException("complete state missing");
        Equal(Sub2ApiQuotaStatus.Available, completeSummary.Status, "freshness is separate from coverage");
        Equal(Sub2ApiAccountAvailabilityCoverage.Complete, completeSummary.Coverage, "five accounts are complete");
        Equal(5, completeSummary.EligibleAccountCount, "eligible count is preserved");
        Equal(5, completeSummary.ReadableAccountCount, "readable count is preserved");
        Equal(64d, completeSummary.AggregateRemainingPercent, "complete aggregate percent is preserved");
        Equal(3.2d, completeSummary.RemainingAccountEquivalents, "complete aggregate equivalents are preserved");
        Equal(5, completeSummary.Accounts?.Count, "all anonymous slots are preserved");
        Equal(Sub2ApiAccountAvailabilityState.Available, completeSummary.Accounts?[0].State, "slot state is preserved");
        Equal(92d, completeSummary.Accounts?[0].RemainingPercent, "readable slot percent is preserved");
        Equal(64d, Sub2ApiAccountAvailabilityFormatting.MeanRemainingPercent(completeSummary), "complete aggregate is renderable");
        Equal("64%", NativeText.For("zh-CN").Sub2ApiAccountAvailabilityCompact(completeSummary), "complete Mini uses the aggregate percent");

        var partialAccounts = "["
            + "{\"slot\":1,\"state\":\"available\",\"remaining_percent\":92},"
            + "{\"slot\":2,\"state\":\"available\",\"remaining_percent\":77},"
            + "{\"slot\":3,\"state\":\"available\",\"remaining_percent\":64},"
            + "{\"slot\":4,\"state\":\"available\",\"remaining_percent\":51},"
            + "{\"slot\":5,\"state\":\"unavailable\",\"remaining_percent\":null}]";
        var partial = Fetch(Payload("available", "partial", 5, 4, null, null, partialAccounts, now));
        Equal(ProviderHealthCode.Current, partial.Code, "partial availability is current");
        var partialSummary = partial.Availability ?? throw new InvalidOperationException("partial state missing");
        Equal(Sub2ApiAccountAvailabilityCoverage.Partial, partialSummary.Coverage, "four of five is partial");
        Equal(4, partialSummary.ReadableAccountCount, "partial readable count is preserved");
        Equal<double?>(null, partialSummary.AggregateRemainingPercent, "partial aggregate percent is null");
        Equal<double?>(null, partialSummary.RemainingAccountEquivalents, "partial aggregate equivalents are null");
        Equal(Sub2ApiAccountAvailabilityState.Unavailable, partialSummary.Accounts?[4].State, "unreadable slot is retained anonymously");
        Equal<double?>(null, partialSummary.Accounts?[4].RemainingPercent, "unreadable slot percent is null");
        Equal<double?>(null, Sub2ApiAccountAvailabilityFormatting.MeanRemainingPercent(partialSummary), "partial never fabricates a percent");
        Equal("4/5", NativeText.For("en").Sub2ApiAccountAvailabilityCompact(partialSummary), "partial Mini uses readable over eligible coverage");

        var knownNoneAccounts = "["
            + "{\"slot\":1,\"state\":\"unavailable\",\"remaining_percent\":null},"
            + "{\"slot\":2,\"state\":\"unavailable\",\"remaining_percent\":null},"
            + "{\"slot\":3,\"state\":\"unavailable\",\"remaining_percent\":null},"
            + "{\"slot\":4,\"state\":\"unavailable\",\"remaining_percent\":null},"
            + "{\"slot\":5,\"state\":\"unavailable\",\"remaining_percent\":null}]";
        var knownNone = Fetch(Payload("available", "none", 5, 0, null, null, knownNoneAccounts, now));
        Equal(ProviderHealthCode.Current, knownNone.Code, "known candidate list with no readable quotas is available");
        Equal(Sub2ApiAccountAvailabilityCoverage.None, knownNone.Availability?.Coverage, "all unreadable coverage is none");
        Equal(5, knownNone.Availability?.EligibleAccountCount, "known-none eligible count is preserved");
        Equal(0, knownNone.Availability?.ReadableAccountCount, "known-none readable count is zero");
        Equal(5, knownNone.Availability?.Accounts?.Count, "known-none retains every anonymous slot");
        Equal("0/5", NativeText.For("zh-CN").Sub2ApiAccountAvailabilityCompact(knownNone.Availability!), "known-none Mini never renders zero percent");

        var noCandidates = Fetch(Payload("available", "none", 0, 0, null, null, "[]", now));
        Equal(ProviderHealthCode.Current, noCandidates.Code, "empty candidate list is an available known-none state");
        Equal(0, noCandidates.Availability?.EligibleAccountCount, "empty candidate list has zero eligible accounts");
        Equal(0, noCandidates.Availability?.Accounts?.Count, "empty candidate list remains an empty array");

        var globalUnavailable = Fetch(Payload("unavailable", "none", null, null, null, null, "null", null));
        Equal(ProviderHealthCode.Unavailable, globalUnavailable.Code, "global observer failure is unavailable");
        Equal(Sub2ApiQuotaStatus.Unavailable, globalUnavailable.Availability?.Status, "global failure freshness is unavailable");
        Equal(Sub2ApiAccountAvailabilityCoverage.None, globalUnavailable.Availability?.Coverage, "global failure coverage is none");
        Equal<int?>(null, globalUnavailable.Availability?.EligibleAccountCount, "global failure hides eligible count");
        Equal<IReadOnlyList<Sub2ApiAccountAvailabilityEntry>?>(null, globalUnavailable.Availability?.Accounts, "global failure hides account slots");
        Equal("额度暂不可用", NativeText.For("zh-CN").Sub2ApiAccountAvailabilityCompact(globalUnavailable.Availability!), "unavailable Mini uses localized unavailable text");
        Equal("Quota unavailable", NativeText.For("en").Sub2ApiAccountAvailabilityCompact(globalUnavailable.Availability!), "unavailable Mini uses English unavailable text");

        var stale = Fetch(Payload("stale", "complete", 5, 5, 64, 3.2, completeAccounts, now.AddMinutes(-14.5)));
        Equal(ProviderHealthCode.Cached, stale.Code, "fresh stale snapshot remains cached");
        Equal(Sub2ApiQuotaStatus.Stale, stale.Availability?.Status, "stale freshness is preserved");
        Equal(Sub2ApiAccountAvailabilityCoverage.Complete, stale.Availability?.Coverage, "stale complete coverage is preserved");
        var expired = Fetch(Payload("stale", "complete", 5, 5, 64, 3.2, completeAccounts, now.AddMinutes(-15.01)));
        Equal(ProviderHealthCode.Unavailable, expired.Code, "expired stale snapshot is unavailable");
        Equal(Sub2ApiQuotaStatus.Unavailable, expired.Availability?.Status, "expired stale state hides old counts");
        Equal<int?>(null, expired.Availability?.EligibleAccountCount, "expired stale state has no fabricated counts");

        Reject(
            Payload("available", "complete", 5, 5, 64, 3.2, completeAccounts, now)
                .Replace("\"observed_at\"", "\"error\"", StringComparison.Ordinal),
            "unknown root field");
        Reject(
            Payload("available", "complete", 5, 5, 64, 3.2,
                "[{\"slot\":1,\"state\":\"available\",\"remaining_percent\":92,\"account_id\":\"private\"}]",
                now),
            "identity-bearing account field");
        Reject(
            Payload("available", "complete", 5, 5, 63.9, 3.2, completeAccounts, now),
            "aggregate mismatch");
        Reject(
            Payload("available", "partial", 5, 4, 64, null, partialAccounts, now),
            "partial aggregate");
        Reject(
            Payload("available", "complete", 5, 5, 64, 3.2,
                completeAccounts.Replace("\"slot\":2", "\"slot\":1", StringComparison.Ordinal),
                now),
            "non-contiguous duplicate slots");
        Reject(
            Payload("available", "partial", 5, 4, null, null,
                partialAccounts.Replace("\"remaining_percent\":null", "\"remaining_percent\":0", StringComparison.Ordinal),
                now),
            "unavailable slot percent");
        Reject(
            Payload("stale", "none", 5, 0, null, null, knownNoneAccounts, now),
            "stale known-none combination");
        Reject(
            Payload("unavailable", "none", 5, 0, null, null, "null", null),
            "unavailable counts");

        var serviceCard = new QuotaCard(
            "codex.sub2api",
            ProviderKind.Codex,
            "API",
            "API key",
            "#10a37f",
            true,
            [new QuotaWindow("API", null, null, TimeSpan.Zero)])
        {
            IsService = true,
            ServiceDisplayName = "sub2api",
            Sub2ApiQuota = new Sub2ApiQuotaSummary(
                Sub2ApiQuotaStatus.Available,
                5,
                null,
                null,
                null,
                5,
                60,
                3,
                now),
            Sub2ApiUsage = new Sub2ApiUsageSummary(
                Sub2ApiUsageStatus.Available,
                2,
                100,
                200,
                0,
                20,
                320,
                4,
                400,
                800,
                0,
                80,
                1280,
                now),
            Sub2ApiPool = new Sub2ApiPoolAvailability(
                Sub2ApiPoolStatus.Available,
                4,
                12,
                0,
                0,
                4,
                4,
                now),
        };
        var completeCard = serviceCard with { Sub2ApiAccountAvailability = completeSummary };
        Equal(
            Sub2ApiServicePresentationKind.CompleteAvailability,
            Sub2ApiServicePresentation.Resolve(completeCard, now).Kind,
            "resolver prefers complete availability");
        Equal(
            Sub2ApiServicePresentationKind.PartialAvailability,
            Sub2ApiServicePresentation.Resolve(
                serviceCard with { Sub2ApiAccountAvailability = partialSummary },
                now).Kind,
            "resolver prefers partial coverage");
        Equal(
            Sub2ApiServicePresentationKind.KnownNoneAvailability,
            Sub2ApiServicePresentation.Resolve(
                serviceCard with { Sub2ApiAccountAvailability = knownNone.Availability },
                now).Kind,
            "resolver prefers known-none coverage");
        Equal(
            Sub2ApiServicePresentationKind.LegacyAggregateQuota,
            Sub2ApiServicePresentation.Resolve(
                serviceCard with { Sub2ApiAccountAvailability = globalUnavailable.Availability },
                now).Kind,
            "resolver falls back to valid legacy aggregate quota");
        Equal(
            Sub2ApiServicePresentationKind.Unavailable,
            Sub2ApiServicePresentation.Resolve(serviceCard with
            {
                Sub2ApiAccountAvailability = globalUnavailable.Availability,
                Sub2ApiQuota = serviceCard.Sub2ApiQuota! with { SevenDayAccountCount = 4 },
                Sub2ApiUsage = null,
                Sub2ApiPool = null,
            }, now).Kind,
            "resolver rejects a legacy aggregate with incomplete account coverage");
        Equal(
            Sub2ApiServicePresentationKind.Usage,
            Sub2ApiServicePresentation.Resolve(serviceCard with
            {
                Sub2ApiAccountAvailability = globalUnavailable.Availability,
                Sub2ApiQuota = null,
            }, now).Kind,
            "resolver prefers explicit usage after quota sources");
        Equal(
            Sub2ApiServicePresentationKind.Pool,
            Sub2ApiServicePresentation.Resolve(serviceCard with
            {
                Sub2ApiAccountAvailability = globalUnavailable.Availability,
                Sub2ApiQuota = null,
                Sub2ApiUsage = null,
            }, now).Kind,
            "resolver prefers explicit pool after usage");
        Equal(
            Sub2ApiServicePresentationKind.Unavailable,
            Sub2ApiServicePresentation.Resolve(serviceCard with
            {
                Sub2ApiAccountAvailability = globalUnavailable.Availability,
                Sub2ApiQuota = null,
                Sub2ApiUsage = null,
                Sub2ApiPool = null,
            }, now).Kind,
            "resolver reports unavailable when no data remains");
        Equal(
            Sub2ApiServicePresentationKind.Unavailable,
            Sub2ApiServicePresentation.Resolve(
                serviceCard with { ServiceDisplayName = "other-api" },
                now).Kind,
            "resolver does not classify generic API services as Sub2API");
        Equal(
            "60%",
            NativeText.For("en").Sub2ApiLegacyQuotaCompact(Sub2ApiQuotaFormatting.PreferredWindow(serviceCard.Sub2ApiQuota!)!),
            "complete legacy aggregate keeps the preferred percent");
        Equal(
            "320",
            NativeText.For("en").Sub2ApiUsageCompact(serviceCard.Sub2ApiUsage!),
            "explicit usage keeps a truthful non-quota Mini value");
        Equal(
            "4/12",
            Sub2ApiPoolFormatting.AccountPair(serviceCard.Sub2ApiPool!),
            "explicit pool keeps a truthful available-account Mini value");
        Equal(
            "此服务不提供 Codex 订阅配额。",
            NativeText.For("zh-CN").ApiServiceNoQuota,
            "generic API service keeps the existing no-quota text");

        var completeSnapshot = new QuotaSnapshot([completeCard], [], now);
        var cacheDirectory = Path.Combine(Path.GetTempPath(), $"wmt-sub2api-cache-{Guid.NewGuid():N}");
        try
        {
            var store = new AppSettingsStore(cacheDirectory, Path.Combine(cacheDirectory, "legacy.json"));
            store.SaveCache(completeSnapshot with
            {
                Cards = [completeCard with { CapturedAt = now }],
            });
            var loaded = store.LoadCache(now.AddMinutes(16));
            Equal(
                Sub2ApiQuotaStatus.Unavailable,
                loaded?.Cards.Single().Sub2ApiAccountAvailability?.Status,
                "expired persisted account availability becomes unavailable");
            Equal<int?>(
                null,
                loaded?.Cards.Single().Sub2ApiAccountAvailability?.EligibleAccountCount,
                "expired persisted account availability hides old counts");
        }
        finally
        {
            if (Directory.Exists(cacheDirectory)) Directory.Delete(cacheDirectory, true);
        }

        var staleAttached = QuotaCoordinator.AttachSub2ApiAccountAvailability(
            completeSnapshot,
            completeSnapshot,
            new Sub2ApiAccountAvailabilityFetchResult(null, ProviderHealthCode.Timeout));
        Equal(Sub2ApiQuotaStatus.Stale, staleAttached.Cards.Single().Sub2ApiAccountAvailability?.Status, "temporary failure keeps a stale complete cache");
        Equal(Sub2ApiAccountAvailabilityCoverage.Complete, staleAttached.Cards.Single().Sub2ApiAccountAvailability?.Coverage, "stale cache keeps complete coverage");

        var partialCard = completeCard with { Sub2ApiAccountAvailability = partialSummary };
        var partialSnapshot = new QuotaSnapshot([partialCard], [], now);
        var stalePartial = QuotaCoordinator.AttachSub2ApiAccountAvailability(
            partialSnapshot,
            partialSnapshot,
            new Sub2ApiAccountAvailabilityFetchResult(null, ProviderHealthCode.Timeout));
        Equal(Sub2ApiQuotaStatus.Stale, stalePartial.Cards.Single().Sub2ApiAccountAvailability?.Status, "temporary failure keeps a stale partial cache");
        Equal(Sub2ApiAccountAvailabilityCoverage.Partial, stalePartial.Cards.Single().Sub2ApiAccountAvailability?.Coverage, "stale cache keeps partial coverage");

        var knownNoneCard = completeCard with { Sub2ApiAccountAvailability = knownNone.Availability };
        var knownNoneSnapshot = new QuotaSnapshot([knownNoneCard], [], now);
        var noCache = QuotaCoordinator.AttachSub2ApiAccountAvailability(
            knownNoneSnapshot,
            knownNoneSnapshot,
            new Sub2ApiAccountAvailabilityFetchResult(null, ProviderHealthCode.Timeout));
        Equal<Sub2ApiAccountAvailabilitySummary?>(null, noCache.Cards.Single().Sub2ApiAccountAvailability, "known-none is not fabricated after observer transport failure");

        var unavailableAttached = QuotaCoordinator.AttachSub2ApiAccountAvailability(
            completeSnapshot,
            completeSnapshot,
            globalUnavailable);
        Equal(Sub2ApiQuotaStatus.Unavailable, unavailableAttached.Cards.Single().Sub2ApiAccountAvailability?.Status, "explicit global unavailable replaces cached complete state");
        Equal<int?>(null, unavailableAttached.Cards.Single().Sub2ApiAccountAvailability?.EligibleAccountCount, "explicit global unavailable keeps counts null");
    }

    static void TestAiGatewayUsage()
    {
        var now = DateTimeOffset.Parse("2026-08-14T08:00:00Z", CultureInfo.InvariantCulture);
        const string token = "observer-test-token";
        var handler = new RecordingHandler(request =>
        {
            Equal("GET", request.Method.Method, "usage uses GET");
            Equal("/internal/v1/usage", request.RequestUri?.AbsolutePath, "usage endpoint is private");
            Equal("Bearer", request.Headers.Authorization?.Scheme, "usage uses bearer auth");
            Equal(token, request.Headers.Authorization?.Parameter, "usage token is sent only as auth");
            return JsonResponse($$"""
                {
                  "schema_version": 1,
                  "source": "zgs-ai-gateway",
                  "provider": "deepseek",
                  "currency": "CNY",
                  "status": "available",
                  "day_boundary": "UTC",
                  "observed_at": "{{now:O}}",
                  "today": {
                    "request_count": 3,
                    "prompt_tokens": 100,
                    "completion_tokens": 20,
                    "total_tokens": 120,
                    "cache_hit_tokens": 40,
                    "cache_miss_tokens": 60,
                    "cache_unknown_tokens": 0,
                    "cache_hit_rate_percent": "40",
                    "estimated_cost_cny": "0.0001008"
                  },
                  "total": {
                    "request_count": 18,
                    "prompt_tokens": 1000,
                    "completion_tokens": 200,
                    "total_tokens": 1200,
                    "cache_hit_tokens": 400,
                    "cache_miss_tokens": 600,
                    "cache_unknown_tokens": 0,
                    "cache_hit_rate_percent": "40",
                    "estimated_cost_cny": "0.001008"
                  }
                }
                """);
        });
        using (var http = new HttpClient(handler))
        {
            var service = new AiGatewayUsageService(
                http,
                new MemoryAiGatewayConnectionStore(
                    new AiGatewayConnection("http://127.0.0.1:9192", token)));
            var result = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.Current, result.Code, "usage is current");
            Equal("CNY", result.Summary?.Currency, "usage currency is CNY");
            Equal(3L, result.Summary?.Today.RequestCount, "today request count is parsed");
            Equal(120L, result.Summary?.Today.TotalTokens, "today total tokens are parsed");
            Equal(40L, result.Summary?.Today.CacheHitTokens, "today cache hit tokens are parsed");
            Equal(40m, result.Summary?.Today.CacheHitRatePercent, "today cache rate is parsed");
            Equal(18L, result.Summary?.Total.RequestCount, "total request count is parsed");
            Equal(0.001008m, result.Summary?.Total.EstimatedCostCny, "total cost is parsed exactly");
        }

        var staleHandler = new RecordingHandler(_ => JsonResponse($$"""
            {
              "schema_version": 1,
              "source": "zgs-ai-gateway",
              "provider": "deepseek",
              "currency": "CNY",
              "status": "available",
              "day_boundary": "UTC",
              "observed_at": "{{now.AddMinutes(-16):O}}",
              "today": {
                "request_count": 0,
                "prompt_tokens": 0,
                "completion_tokens": 0,
                "total_tokens": 0,
                "cache_hit_tokens": 0,
                "cache_miss_tokens": 0,
                "cache_unknown_tokens": 0,
                "cache_hit_rate_percent": null,
                "estimated_cost_cny": "0"
              },
              "total": {
                "request_count": 0,
                "prompt_tokens": 0,
                "completion_tokens": 0,
                "total_tokens": 0,
                "cache_hit_tokens": 0,
                "cache_miss_tokens": 0,
                "cache_unknown_tokens": 0,
                "cache_hit_rate_percent": null,
                "estimated_cost_cny": "0"
              }
            }
            """));
        using (var http = new HttpClient(staleHandler))
        {
            var service = new AiGatewayUsageService(
                http,
                new MemoryAiGatewayConnectionStore(
                    new AiGatewayConnection("http://127.0.0.1:9192", token)));
            var result = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(AiGatewayBalanceStatus.Stale, result.Summary?.Status, "old usage is stale");
        }

        var overflowHandler = new RecordingHandler(_ => JsonResponse($$"""
            {
              "schema_version": 1,
              "source": "zgs-ai-gateway",
              "provider": "deepseek",
              "currency": "CNY",
              "status": "available",
              "day_boundary": "UTC",
              "observed_at": "{{now:O}}",
              "today": {
                "request_count": 1,
                "prompt_tokens": 0,
                "completion_tokens": 0,
                "total_tokens": 0,
                "cache_hit_tokens": 9223372036854775807,
                "cache_miss_tokens": 9223372036854775807,
                "cache_unknown_tokens": 2,
                "cache_hit_rate_percent": "0",
                "estimated_cost_cny": "0"
              },
              "total": {
                "request_count": 1,
                "prompt_tokens": 0,
                "completion_tokens": 0,
                "total_tokens": 0,
                "cache_hit_tokens": 0,
                "cache_miss_tokens": 0,
                "cache_unknown_tokens": 0,
                "cache_hit_rate_percent": null,
                "estimated_cost_cny": "0"
              }
            }
            """));
        using (var http = new HttpClient(overflowHandler))
        {
            var service = new AiGatewayUsageService(
                http,
                new MemoryAiGatewayConnectionStore(
                    new AiGatewayConnection("http://127.0.0.1:9192", token)));
            var result = service.FetchAsync(now).GetAwaiter().GetResult();
            Equal(ProviderHealthCode.HttpError, result.Code, "overflowed usage counters fail closed");
            Equal<AiGatewayUsageSummary?>(null, result.Summary, "overflowed usage counters are discarded");
        }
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
