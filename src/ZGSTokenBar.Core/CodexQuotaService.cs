using System.Globalization;
using System.Net;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace ZGSTokenBar.Core;

public sealed class CodexQuotaService
{
    private const int MaximumAccounts = 64;
    private const int MaxConcurrentAccountFetches = 4;
    private const long MaximumRegistryBytes = 1 * 1024 * 1024;
    private const string DefaultBaseUrl = "https://chatgpt.com/backend-api";
    private const string TokenUrl = "https://auth.openai.com/oauth/token";
    internal const string DefaultClientId = "app_EMoamEEZ73f0CkXaXp7hrann";
    private readonly HttpClient _httpClient;
    private readonly string? _cockpitHome;
    private readonly string? _interactiveRegistryPath;
    private readonly ImportedCodexStore? _imports;
    private readonly Func<IReadOnlyList<string>, DateTimeOffset, IReadOnlySet<string>> _interactiveActiveHomes;

    public CodexQuotaService(HttpClient httpClient)
        : this(httpClient, new ImportedCodexStore(new AppSettingsStore().DataDirectory))
    {
    }

    public static CodexQuotaService ForDataDirectory(HttpClient httpClient, string? dataDirectory) =>
        new(httpClient, new ImportedCodexStore(
            string.IsNullOrWhiteSpace(dataDirectory) ? new AppSettingsStore().DataDirectory : dataDirectory));

    internal CodexQuotaService(HttpClient httpClient, ImportedCodexStore imports)
        : this(httpClient, null, InteractiveCodexHomes.RegistryPath, imports: imports) { }

    internal CodexQuotaService(
        HttpClient httpClient,
        string? cockpitHome,
        string? interactiveRegistryPath = null,
        Func<IReadOnlyList<string>, DateTimeOffset, IReadOnlySet<string>>? interactiveActiveHomes = null,
        ImportedCodexStore? imports = null)
    {
        _httpClient = httpClient;
        _cockpitHome = cockpitHome;
        _interactiveRegistryPath = interactiveRegistryPath;
        _imports = imports;
        _interactiveActiveHomes = interactiveActiveHomes ?? ((homes, now) => InteractiveCodexHomes.ActiveHomes(homes, now));
    }

    public static bool HasLocalCredentials()
    {
        var imports = new ImportedCodexStore(new AppSettingsStore().DataDirectory);
        if (imports.Exists && imports.TryRead(out var imported) && imported.Count > 0) return true;
        if (ReadCredentials().Count > 0) return true;
        if (ReadInteractiveCredentials(InteractiveCodexHomes.RegistryPath, DateTimeOffset.UtcNow, (homes, now) => InteractiveCodexHomes.ActiveHomes(homes, now)).Count > 0) return true;
        return CockpitCodexQuotaReader.Read(CockpitCodexQuotaReader.DefaultHome(), DateTimeOffset.UtcNow)
            .Any(account => account.Active && !string.IsNullOrWhiteSpace(account.AccessToken));
    }

    public static bool HasRegisteredInteractiveHomes() =>
        InteractiveCodexHomes.Read(InteractiveCodexHomes.RegistryPath).Count > 0;

    public Task<ProviderResult> FetchAsync(CancellationToken cancellationToken) =>
        FetchAsync(cancellationToken, interactiveOnly: false);

    internal async Task<ProviderResult> FetchAsync(CancellationToken cancellationToken, bool interactiveOnly)
    {
        var now = DateTimeOffset.UtcNow;
        var cockpitHome = _cockpitHome ?? CockpitCodexQuotaReader.DefaultHome();
        var nativeCredentials = ReadCredentials();
        var interactiveCredentials = ReadInteractiveCredentials(_interactiveRegistryPath, now, _interactiveActiveHomes);
        var activeCockpitAccountIds = CockpitCodexInstanceActivity.ReadActiveAccountIds(cockpitHome);
        if (interactiveCredentials.Count > 0)
        {
            // Keep both identity and refresh path bound to the registered home's current account.
            // A generic "active" key must not carry another account's cached quota after a switch.
            nativeCredentials = interactiveCredentials;
        }
        else if (activeCockpitAccountIds is { Count: > 0 })
        {
            nativeCredentials = nativeCredentials
                .Where(credential => credential.AccountId is { Length: > 0 } accountId
                    && activeCockpitAccountIds.Contains(accountId))
                .ToArray();
        }
        var saved = new Dictionary<string, ImportedCodexLogin>(StringComparer.Ordinal);
        var scopedInteractiveOnly = interactiveOnly && interactiveCredentials.Count > 0;
        var importsUnavailable = !scopedInteractiveOnly && _imports is { Exists: true } && !_imports.TryRead(out saved);
        var linkedIds = saved.Values.Where(login => login.CockpitLinked).Select(login => login.AccountId).ToHashSet(StringComparer.Ordinal);
        var cockpitAccounts = scopedInteractiveOnly ? [] : CockpitCodexQuotaReader.Read(cockpitHome, now, linkedIds);
        var apiServices = cockpitAccounts
            .Where(account => account.IsApiService && account.Active)
            .ToArray();
        var cockpitCredentials = cockpitAccounts
            .Where(account => !account.IsApiService && !string.IsNullOrWhiteSpace(account.AccessToken))
            .Select(account => new CodexCredential(
                "",
                account.Key,
                "Codex",
                account.Plan,
                account.Active,
                account.AccessToken!,
                null,
                account.AccountId,
                account.Email,
                DefaultClientId,
                CredentialSupport.JwtExpiry(account.AccessToken)))
            .ToArray();
        var credentials = MergeLiveCredentials(nativeCredentials, cockpitCredentials, now, interactiveAuthoritative: interactiveCredentials.Count > 0).ToList();
        foreach (var login in saved.Values)
        {
            var imported = ImportedCredential(login);
            var index = credentials.FindIndex(account => SameIdentity(account, imported));
            if (index < 0)
            {
                credentials.Add(imported);
            }
            else if (login.CockpitLinked)
            {
                var current = credentials[index];
                credentials[index] = current with
                {
                    CockpitLinked = true,
                    Key = current.Path.Length == 0 ? imported.Key : current.Key,
                };
            }
            else if (!credentials[index].Active || string.IsNullOrEmpty(credentials[index].Path))
                credentials[index] = imported with { Active = credentials[index].Active };
        }
        if (credentials.Count == 0 && cockpitAccounts.Count == 0)
        {
            if (importsUnavailable) return Missing("Saved Codex sign-ins are unavailable.", ProviderHealthCode.Unavailable);
            return Missing(
                "Codex OAuth credentials were not found.",
                ProviderHealthCode.MissingCredentials);
        }

        var usageUrl = ResolveUsageUrl();
        AccountResult[] liveAccounts;
        if (credentials.Count == 0)
        {
            liveAccounts = [];
        }
        else if (usageUrl is null)
        {
            liveAccounts = credentials
                .Select((credential, index) => new AccountResult(
                    credential,
                    index,
                    null,
                    "The configured Codex usage endpoint is not allowed.",
                    ProviderHealthCode.EndpointBlocked,
                    null))
                .ToArray();
        }
        else
        {
            using var concurrency = new SemaphoreSlim(MaxConcurrentAccountFetches, MaxConcurrentAccountFetches);
            var tasks = credentials.Select(async (credential, index) =>
            {
                await concurrency.WaitAsync(cancellationToken).ConfigureAwait(false);
                try { return await FetchAccountAsync(credential, index, usageUrl, cancellationToken).ConfigureAwait(false); }
                finally { concurrency.Release(); }
            });
            liveAccounts = await Task.WhenAll(tasks);
        }

        var rejectedLinks = liveAccounts
            .Where(account => account.CockpitSignInRequired
                || account.Credential.Imported && account.HttpStatus is 401 or 403)
            .Select(account => account.Credential.AccountId)
            .ToHashSet(StringComparer.Ordinal);
        var cachedAccounts = cockpitAccounts
            .Where(account => account.Usage is not null && !rejectedLinks.Contains(account.AccountId))
            .Select((account, index) =>
            {
                var isLinked = account.AccountId is { } id && linkedIds.Contains(id);
                return new AccountResult(
                    new CodexCredential(
                        "",
                        isLinked ? "interactive:" + account.AccountId : account.Key,
                        "Codex",
                        account.Plan,
                        account.Active,
                        "",
                        null,
                        account.AccountId,
                        account.Email,
                        DefaultClientId,
                        null,
                        CockpitLinked: isLinked),
                    credentials.Count + index,
                    account.Usage!,
                    null,
                    ProviderHealthCode.Cached,
                    null,
                    false,
                    account.CapturedAt);
            })
            .ToArray();
        var accounts = liveAccounts.Concat(cachedAccounts)
            .Select(account =>
            {
                if (interactiveCredentials.Count == 0) return account;
                var interactiveActive = interactiveCredentials.Any(interactive =>
                    interactive.Active && SameIdentity(account.Credential, interactive));
                return account.Credential.Active == interactiveActive
                    ? account
                    : account with { Credential = account.Credential with { Active = interactiveActive } };
            })
            .ToArray();
        var visibleCandidates = accounts.Where(account => account.Credential.Tracked || liveAccounts.Any(live =>
                !string.IsNullOrWhiteSpace(live.Credential.AccessToken) && live.HttpStatus is not (401 or 403)
                && SameIdentity(live.Credential, account.Credential))
            || account.Credential.Active && (interactiveCredentials.Count == 0
                || interactiveCredentials.Any(interactive => SameIdentity(account.Credential, interactive)))).ToArray();
        var visibleAccounts = DistinctVisibleAccounts(visibleCandidates);
        var quotaCards = visibleAccounts
            .Select((account, visibleIndex) => ToCard(account, visibleAccounts.Length, visibleIndex))
            .ToArray();
        var cards = quotaCards
            .Concat(apiServices.Length == 0 ? [] : [ToServiceCard(apiServices)])
            .ToArray();

        var connected = visibleAccounts.Any(account => account.Usage is not null);
        if (!connected && apiServices.Length == 0 && quotaCards.Length == 0)
        {
            var preferred = accounts.FirstOrDefault(account => account.Credential.Active);
            cards = preferred is null
                ? []
                : [PlaceholderCard(preferred.Credential)];
        }

        var failure = accounts.FirstOrDefault(account => !string.IsNullOrWhiteSpace(account.Error));
        var hasLiveQuota = visibleAccounts.Any(account => account.Live && account.Usage is not null);
        var detail = connected
            ? hasLiveQuota ? "Codex quota is current." : "Codex quota is cached."
            : apiServices.Length > 0 ? "Codex API service is configured; quota is unavailable."
            : failure?.Error ?? "Codex quota is unavailable.";
        return new ProviderResult(
            ProviderKind.Codex,
            cards,
            new ProviderHealth(
                ProviderKind.Codex,
                connected,
                detail,
                connected
                    ? hasLiveQuota ? ProviderHealthCode.Current : ProviderHealthCode.Cached
                    : failure?.ErrorCode ?? ProviderHealthCode.Unavailable,
                failure?.HttpStatus))
        {
            CodexAccounts = BuildAccountQuotas(cockpitAccounts, accounts, now),
            CockpitHistoryIds = cockpitAccounts
                .Where(account => !account.IsApiService && !string.IsNullOrWhiteSpace(account.AccountId)
                    && account.Key.StartsWith("cockpit:", StringComparison.Ordinal))
                .GroupBy(account => AccountSelector(account.AccountId!), StringComparer.Ordinal)
                .Where(group => group.Count() == 1)
                .ToDictionary(group => group.Key, group => group.First().Key["cockpit:".Length..], StringComparer.Ordinal),
            CodexQuotaTokenCounters = visibleAccounts
                .Where(account => account.Live
                    && account.Usage is not null
                    && account.ProfileLifetimeTokens is { } lifetimeTokens
                    && lifetimeTokens >= 0)
                .Select(account => new CodexQuotaTokenCounter(
                    StableCardKey(account.Credential.Key),
                    account.CapturedAt ?? now,
                    account.ProfileLifetimeTokens!.Value,
                    account.ProfileRecentWeeklyAverageTokens))
                .GroupBy(counter => counter.CardKey, StringComparer.Ordinal)
                .Select(group => group.First())
                .ToArray(),
            CodexPlanObservations = BuildPlanObservations(visibleAccounts, now),
            ReplaceCachedCards = !importsUnavailable
                && !scopedInteractiveOnly
                && visibleAccounts.All(account => !account.Credential.Active && !account.Credential.Tracked)
                && accounts.All(account => !account.Credential.Active && !account.Credential.Tracked),
            PreserveTrackedCachedCards = importsUnavailable || scopedInteractiveOnly,
        };
    }

    private async Task<AccountResult> FetchAccountAsync(
        CodexCredential credential,
        int displayIndex,
        Uri usageUrl,
        CancellationToken cancellationToken)
    {
        if (credential.CockpitLinked && credential.Path.Length == 0
            && (credential.AccessToken.Length == 0 || credential.ExpiresAt <= DateTimeOffset.UtcNow))
        {
            return new(credential, displayIndex, null, "Cockpit sign-in needs renewal.", ProviderHealthCode.OAuthExpired, 401);
        }
        try
        {
            if (!RefreshDisabled()
                && credential.ExpiresAt is { } expiry
                && expiry <= DateTimeOffset.UtcNow.AddSeconds(60)
                && !string.IsNullOrWhiteSpace(credential.RefreshToken))
            {
                credential = await RefreshAsync(credential, cancellationToken) ?? credential;
            }

            var response = await GetUsageAsync(credential, usageUrl, cancellationToken);
            if (!RefreshDisabled()
                && response.StatusCode == HttpStatusCode.Unauthorized
                && !string.IsNullOrWhiteSpace(credential.RefreshToken))
            {
                var refreshed = await RefreshAsync(credential, cancellationToken);
                if (refreshed is not null)
                {
                    credential = refreshed;
                    response.Dispose();
                    response = await GetUsageAsync(credential, usageUrl, cancellationToken);
                }
            }

            using (response)
            {
                if (!response.IsSuccessStatusCode)
                {
                    return new AccountResult(
                        credential,
                        displayIndex,
                        null,
                        $"Codex API returned HTTP {(int)response.StatusCode}.",
                        response.StatusCode == HttpStatusCode.Unauthorized
                            ? ProviderHealthCode.OAuthRefreshFailed
                            : ProviderHealthCode.HttpError,
                        (int)response.StatusCode);
                }

                var json = await response.Content.ReadAsStringAsync(cancellationToken);
                var usage = CodexUsageParser.Parse(json);
                if (usage.ResetCreditsAvailable is > 0)
                {
                    var credits = await TryFetchResetCreditsAsync(credential, usageUrl, usage.ResetCreditsAvailable.Value, cancellationToken);
                    if (credits is not null)
                        usage = usage with
                        {
                            ResetCreditsAvailable = credits.Count,
                            ApplicableResetCredits = usage.ApplicableResetCredits > credits.Count ? null : usage.ApplicableResetCredits,
                            ResetCreditBatches = credits.Batches,
                        };
                }
                var profileTokens = await TryFetchProfileTokenStatsAsync(
                    credential,
                    usageUrl,
                    cancellationToken);
                var capturedAt = DateTimeOffset.UtcNow;
                return new AccountResult(
                    credential,
                    displayIndex,
                    usage,
                    null,
                    ProviderHealthCode.Current,
                    null,
                    true,
                    capturedAt,
                    profileTokens?.LifetimeTokens,
                    profileTokens?.RecentWeeklyAverageTokens);
            }
        }
        catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested)
        {
            return new AccountResult(
                credential,
                displayIndex,
                null,
                "Codex API request timed out.",
                ProviderHealthCode.Timeout,
                null);
        }
        catch (Exception exception) when (exception is HttpRequestException or JsonException or IOException)
        {
            return new AccountResult(
                credential,
                displayIndex,
                null,
                $"Codex quota unavailable: {exception.Message}",
                ProviderHealthCode.Unavailable,
                null);
        }
    }

    private async Task<ProfileTokenStats?> TryFetchProfileTokenStatsAsync(
        CodexCredential credential,
        Uri usageUrl,
        CancellationToken cancellationToken)
    {
        try
        {
            using var response = await SendGetAsync(
                credential,
                ProfileUrl(usageUrl),
                cancellationToken);
            if (!response.IsSuccessStatusCode) return null;

            var json = await response.Content.ReadAsStringAsync(cancellationToken);
            return ParseProfileTokenStats(json, DateOnly.FromDateTime(DateTime.UtcNow));
        }
        catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested)
        {
            return null;
        }
        catch (Exception) when (!cancellationToken.IsCancellationRequested)
        {
            return null;
        }
    }

    private Task<HttpResponseMessage> GetUsageAsync(
        CodexCredential credential,
        Uri usageUrl,
        CancellationToken cancellationToken) =>
        SendGetAsync(credential, usageUrl, cancellationToken);

    private sealed record ResetCreditDetails(int Count, IReadOnlyList<CodexResetCreditBatch> Batches);

    private async Task<ResetCreditDetails?> TryFetchResetCreditsAsync(
        CodexCredential credential, Uri usageUrl, int availableCount, CancellationToken cancellationToken)
    {
        try
        {
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
            timeout.CancelAfter(TimeSpan.FromSeconds(5));
            // Match the upstream backend client's read route; never call the consume endpoint.
            using var response = await SendGetAsync(credential, new Uri(usageUrl, "rate-limit-reset-credits"),
                timeout.Token, HttpCompletionOption.ResponseHeadersRead);
            if (!response.IsSuccessStatusCode) return null;
            using var document = JsonDocument.Parse(await BoundedHttpBodyReader.ReadAsync(response, timeout.Token));
            var root = document.RootElement;
            if (root.ArrayProperty("credits") is null) return null;
            var rawCount = root.NumberProperty("available_count");
            var count = rawCount is >= 0 and <= int.MaxValue && rawCount == Math.Truncate(rawCount.Value)
                ? (int)rawCount : availableCount;
            return new(count, CockpitCodexQuotaReader.ReadResetCreditBatches(root, DateTimeOffset.UtcNow, count));
        }
        catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested) { return null; }
        catch (Exception exception) when (exception is HttpRequestException or JsonException or IOException or InvalidDataException) { return null; }
    }

    private async Task<HttpResponseMessage> SendGetAsync(
        CodexCredential credential,
        Uri url,
        CancellationToken cancellationToken,
        HttpCompletionOption completion = HttpCompletionOption.ResponseContentRead)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, url);
        request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", credential.AccessToken);
        request.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/json"));
        request.Headers.CacheControl = new CacheControlHeaderValue { NoCache = true };
        request.Headers.Pragma.ParseAdd("no-cache");
        request.Headers.UserAgent.ParseAdd("codex-cli");
        if (!string.IsNullOrWhiteSpace(credential.AccountId))
        {
            request.Headers.TryAddWithoutValidation("ChatGPT-Account-Id", credential.AccountId);
        }

        return await _httpClient.SendAsync(request, completion, cancellationToken);
    }

    private static Uri ProfileUrl(Uri usageUrl)
    {
        const string usageSuffix = "/usage";
        var absolute = usageUrl.AbsoluteUri;
        return absolute.EndsWith(usageSuffix, StringComparison.Ordinal)
            ? new Uri(absolute[..^usageSuffix.Length] + "/profiles/me")
            : new Uri(usageUrl, "profiles/me");
    }

    private static ProfileTokenStats? ParseProfileTokenStats(string json, DateOnly today)
    {
        using var document = JsonDocument.Parse(json);
        var root = document.RootElement;
        var stats = root.ObjectProperty("stats");
        if (stats is null
            || stats.Value.ValueKind != JsonValueKind.Object
            || !stats.Value.TryGetProperty("lifetime_tokens", out var lifetimeTokens)
            || lifetimeTokens.ValueKind != JsonValueKind.Number
            || !lifetimeTokens.TryGetInt64(out var parsed)
            || parsed < 0)
        {
            return null;
        }

        var recentWeeklyAverageTokens = stats.Value.TryGetProperty(
                "daily_usage_buckets",
                out var dailyUsageBuckets)
            ? ParseRecentWeeklyAverageTokens(dailyUsageBuckets, today)
            : null;
        return new ProfileTokenStats(parsed, recentWeeklyAverageTokens);
    }

    private static long? ParseRecentWeeklyAverageTokens(JsonElement dailyUsageBuckets, DateOnly today)
    {
        if (dailyUsageBuckets.ValueKind != JsonValueKind.Array) return null;

        var dates = new HashSet<DateOnly>();
        long sum = 0;
        var firstDate = today.DayNumber < 27
            ? (DateOnly?)null
            : DateOnly.FromDayNumber(today.DayNumber - 27);
        foreach (var bucket in dailyUsageBuckets.EnumerateArray())
        {
            if (bucket.ValueKind != JsonValueKind.Object) return null;

            DateOnly? date = null;
            long? tokens = null;
            foreach (var property in bucket.EnumerateObject())
            {
                switch (property.Name)
                {
                    case "start_date":
                        if (date is not null
                            || property.Value.ValueKind != JsonValueKind.String
                            || !TryParseDailyUsageDate(property.Value.GetString(), out var parsedDate))
                        {
                            return null;
                        }

                        date = parsedDate;
                        break;
                    case "tokens":
                        if (tokens is not null
                            || property.Value.ValueKind != JsonValueKind.Number
                            || !property.Value.TryGetInt64(out var parsedTokens)
                            || parsedTokens < 0)
                        {
                            return null;
                        }

                        tokens = parsedTokens;
                        break;
                }
            }

            if (date is null || tokens is null) return null;
            if (!dates.Add(date.Value)) return null;
            if (firstDate is { } startDate
                && date.Value >= startDate
                && date.Value <= today)
            {
                try
                {
                    sum = checked(sum + tokens.Value);
                }
                catch (OverflowException)
                {
                    return null;
                }
            }
        }

        return (long)decimal.Round(sum / 4m, 0, MidpointRounding.AwayFromZero);
    }

    private static bool TryParseDailyUsageDate(string? value, out DateOnly date)
    {
        if (value is null
            || value.Length != 10
            || value[4] != '-'
            || value[7] != '-'
            || !DateOnly.TryParseExact(
                value,
                "yyyy-MM-dd",
                CultureInfo.InvariantCulture,
                DateTimeStyles.None,
                out date))
        {
            date = default;
            return false;
        }

        return date.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture) == value;
    }

    private async Task<CodexCredential?> RefreshAsync(CodexCredential credential, CancellationToken cancellationToken)
    {
        try
        {
            using var lease = credential.Imported ? _imports!.AcquireRefreshLease(credential.AccountId!) : null;
            using var externalGate = credential.Imported
                ? null
                : string.IsNullOrWhiteSpace(credential.Path)
                    ? null
                    : await CredentialSupport.TryAcquireRefreshGateAsync(credential.Path, cancellationToken);
            if (credential.Imported)
            {
                if (!_imports!.Read().TryGetValue(credential.AccountId!, out var current)) return null;
                if (credential.AccessToken != current.AccessToken || credential.RefreshToken != current.RefreshToken)
                    return ImportedCredential(current) with { Active = credential.Active };
            }
            else
            {
                if (string.IsNullOrWhiteSpace(credential.Path)) return null;
                if (externalGate is null)
                {
                    var reloaded = ReloadExternalCredential(credential);
                    return reloaded is not null
                        && (!string.Equals(reloaded.AccessToken, credential.AccessToken, StringComparison.Ordinal)
                            || !string.Equals(reloaded.RefreshToken, credential.RefreshToken, StringComparison.Ordinal))
                        ? reloaded
                        : null;
                }
                var current = ReloadExternalCredential(credential);
                if (current is null) return null;
                if (!string.Equals(current.AccessToken, credential.AccessToken, StringComparison.Ordinal)
                    || !string.Equals(current.RefreshToken, credential.RefreshToken, StringComparison.Ordinal))
                {
                    return current;
                }
            }
            using var request = new HttpRequestMessage(HttpMethod.Post, TokenUrl)
            {
                Content = new FormUrlEncodedContent(new Dictionary<string, string>
                {
                    ["grant_type"] = "refresh_token",
                    ["refresh_token"] = credential.RefreshToken!,
                    ["client_id"] = credential.ClientId,
                }),
            };
            request.Headers.UserAgent.ParseAdd("codex-cli");
            using var response = await _httpClient.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancellationToken);
            if (!response.IsSuccessStatusCode) return null;
            var json = await CredentialSupport.ReadResponseWithGraceAsync(response.Content);
            var refreshed = JsonNode.Parse(json)?.AsObject();
            var accessToken = refreshed?["access_token"]?.GetValue<string>();
            if (string.IsNullOrWhiteSpace(accessToken)) return null;
            var rotatingRefreshToken = refreshed?["refresh_token"]?.GetValue<string>();
            if (string.IsNullOrWhiteSpace(rotatingRefreshToken)) rotatingRefreshToken = null;
            if (credential.Imported)
            {
                var updated = _imports!.SaveRotation(credential.AccountId!, credential.AccessToken, credential.RefreshToken!,
                    accessToken, rotatingRefreshToken);
                return updated is null ? null : ImportedCredential(updated) with { Active = credential.Active };
            }

            var idToken = refreshed?["id_token"]?.GetValue<string>();
            var saved = CredentialSupport.TryAtomicUpdateWithRetry(
                credential.Path,
                currentContents =>
                {
                    if (string.IsNullOrWhiteSpace(currentContents)) return (null, 2);
                    JsonObject? root;
                    JsonObject? tokens;
                    try
                    {
                        root = JsonNode.Parse(currentContents)?.AsObject();
                        tokens = root?["tokens"]?.AsObject();
                    }
                    catch (Exception error) when (error is JsonException or InvalidOperationException)
                    {
                        return (null, 2);
                    }
                    if (root is null || tokens is null) return (null, 2);
                    var currentAccessToken = tokens["access_token"]?.GetValue<string>();
                    var currentRefreshToken = tokens["refresh_token"]?.GetValue<string>();
                    if (!CredentialSupport.ShouldWriteRotatedTokens(
                        currentAccessToken,
                        currentRefreshToken,
                        credential.AccessToken,
                        credential.RefreshToken!,
                        rotatingRefreshToken))
                    {
                        return (null, 1);
                    }
                    tokens["access_token"] = accessToken;
                    if (!string.IsNullOrWhiteSpace(rotatingRefreshToken)) tokens["refresh_token"] = rotatingRefreshToken;
                    if (!string.IsNullOrWhiteSpace(idToken)) tokens["id_token"] = idToken;
                    root["last_refresh"] = DateTimeOffset.UtcNow.ToString("O");
                    return (root.ToJsonString(CredentialSupport.IndentedJsonOptions), 0);
                },
                out var outcome);
            if (saved && outcome == 1) return ReloadExternalCredential(credential);
            if (saved && outcome == 2) return null;

            return credential with
            {
                AccessToken = accessToken,
                RefreshToken = rotatingRefreshToken ?? credential.RefreshToken,
                ExpiresAt = CredentialSupport.JwtExpiry(accessToken),
            };
        }
        catch
        {
            return null;
        }
    }

    private static IReadOnlyList<CodexCredential> ReadInteractiveCredentials(
        string? registryPath,
        DateTimeOffset now,
        Func<IReadOnlyList<string>, DateTimeOffset, IReadOnlySet<string>> activeHomesSelector)
    {
        var homes = InteractiveCodexHomes.Read(registryPath);
        if (homes.Count == 0) return [];
        var activeHomes = activeHomesSelector(homes, now);
        var hasActivitySignal = activeHomes.Count > 0;
        var credentials = new List<CodexCredential>();
        foreach (var home in homes)
        {
            var path = Path.Combine(home, "auth.json");
            try
            {
                var auth = new FileInfo(path);
                if (!auth.Exists || auth.Length is <= 0 or > MaximumRegistryBytes) continue;
                var active = !hasActivitySignal || activeHomes.Contains(home);
                var credential = ReadCredential(path, "home:" + home, "Codex", null, null, null, active);
                if (credential is null || string.IsNullOrWhiteSpace(credential.AccountId)) continue;
                // The account identity survives profile relocation and duplicate registered homes.
                credential = credential with { Key = "interactive:" + credential.AccountId };
                var existingIndex = credentials.FindIndex(existing => SameIdentity(existing, credential));
                if (existingIndex < 0) credentials.Add(credential);
                else if (credential.Active && !credentials[existingIndex].Active)
                    credentials[existingIndex] = credentials[existingIndex] with { Active = true };
            }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException) { }
        }
        return credentials;
    }

    private static IReadOnlyList<CodexCredential> ReadCredentials()
    {
        var home = CodexHome();
        var rootCredential = ReadCredential(
            Path.Combine(home, "auth.json"),
            "active",
            "Codex",
            null,
            null,
            null,
            true);
        var registryPath = Path.Combine(home, "accounts", "registry.json");
        try
        {
            if (new FileInfo(registryPath).Length > MaximumRegistryBytes)
            {
                throw new InvalidDataException("Codex account registry exceeds the size limit.");
            }
            using var document = JsonDocument.Parse(File.ReadAllText(registryPath));
            var root = document.RootElement;
            if (!root.TryGetProperty("accounts", out var accounts) || accounts.ValueKind != JsonValueKind.Array)
            {
                return rootCredential is null ? [] : [rootCredential];
            }
            if (accounts.GetArrayLength() > MaximumAccounts)
            {
                throw new InvalidDataException("Codex account registry exceeds the account limit.");
            }

            var activeKey = root.StringProperty("active_account_key");
            var credentials = new List<CodexCredential>();
            var seen = new HashSet<string>(StringComparer.Ordinal);
            var index = 0;
            var rootMatched = false;
            foreach (var account in accounts.EnumerateArray())
            {
                var key = account.StringProperty("account_key");
                if (string.IsNullOrWhiteSpace(key) || !seen.Add(key)) continue;
                var label = account.StringProperty("alias", "account_name", "email") ?? $"Codex {index + 1}";
                var plan = account.StringProperty("plan");
                var accountId = account.StringProperty("chatgpt_account_id");
                var accountEmail = account.StringProperty("email");
                var matchesRoot = rootCredential is not null
                    && !rootMatched
                    && ((!string.IsNullOrWhiteSpace(accountId)
                            && string.Equals(rootCredential.AccountId, accountId, StringComparison.Ordinal))
                        || (!string.IsNullOrWhiteSpace(accountEmail)
                            && string.Equals(rootCredential.Email, accountEmail, StringComparison.OrdinalIgnoreCase)));
                var active = rootCredential is null
                    ? string.Equals(activeKey, key, StringComparison.Ordinal)
                    : matchesRoot;
                CodexCredential? credential = null;
                if (matchesRoot)
                {
                    credential = rootCredential! with
                    {
                        Key = key,
                        Label = label,
                        Plan = plan,
                        Active = true,
                        AccountId = rootCredential.AccountId ?? accountId,
                        Email = rootCredential.Email ?? accountEmail,
                    };
                    rootMatched = true;
                }
                else
                {
                    var authName = Base64Url(key) + ".auth.json";
                    credential = ReadCredential(
                        Path.Combine(home, "accounts", authName),
                        key,
                        label,
                        plan,
                        accountId,
                        accountEmail,
                        active);
                }

                if (credential is not null) credentials.Add(credential);
                index++;
            }

            if (rootCredential is not null && !rootMatched) credentials.Insert(0, rootCredential);
            return credentials.Count > 0
                ? credentials
                : rootCredential is null ? [] : [rootCredential];
        }
        catch
        {
            return rootCredential is null ? [] : [rootCredential];
        }
    }

    private static CodexCredential? ReadCredential(
        string path,
        string key,
        string label,
        string? plan,
        string? fallbackAccountId,
        string? fallbackEmail,
        bool active)
    {
        try
        {
            using var document = JsonDocument.Parse(File.ReadAllText(path));
            var root = document.RootElement;
            var tokens = root.ObjectProperty("tokens");
            if (tokens is null) return null;
            var accessToken = tokens.Value.StringProperty("access_token");
            if (string.IsNullOrWhiteSpace(accessToken)) return null;
            var idToken = tokens.Value.StringProperty("id_token");
            var accountId = tokens.Value.StringProperty("account_id")
                ?? root.StringProperty("account_id")
                ?? OpenAiAccountId(idToken)
                ?? OpenAiAccountId(accessToken)
                ?? fallbackAccountId;
            var email = tokens.Value.StringProperty("email")
                ?? root.StringProperty("email")
                ?? CredentialSupport.JwtString(idToken, "email")
                ?? CredentialSupport.JwtString(accessToken, "email")
                ?? fallbackEmail;
            var clientId = CredentialSupport.JwtAudience(idToken);
            if (string.IsNullOrWhiteSpace(clientId) || !clientId.StartsWith("app_", StringComparison.Ordinal))
            {
                clientId = DefaultClientId;
            }

            return new CodexCredential(
                path,
                key,
                label,
                plan,
                active,
                accessToken,
                tokens.Value.StringProperty("refresh_token"),
                accountId,
                email,
                clientId,
                CredentialSupport.JwtExpiry(accessToken));
        }
        catch
        {
            return null;
        }
    }

    internal static string? OpenAiAccountId(string? token) =>
        CredentialSupport.JwtNestedString(token, "https://api.openai.com/auth", "chatgpt_account_id")
        ?? CredentialSupport.JwtString(
            token,
            "chatgpt_account_id",
            "https://api.openai.com/auth.chatgpt_account_id");

    private static Uri? ResolveUsageUrl()
    {
        var baseUrl = DefaultBaseUrl;
        var configPath = Path.Combine(CodexHome(), "config.toml");
        try
        {
            foreach (var rawLine in File.ReadLines(configPath))
            {
                var line = rawLine.Split('#', 2)[0].Trim();
                if (!line.StartsWith("chatgpt_base_url", StringComparison.Ordinal) || !line.Contains('=')) continue;
                baseUrl = line[(line.IndexOf('=') + 1)..].Trim().Trim('"', '\'');
                break;
            }
        }
        catch
        {
            // The official endpoint remains the safe default.
        }

        if (!Uri.TryCreate(baseUrl.TrimEnd('/'), UriKind.Absolute, out var baseUri)
            || baseUri.Scheme != Uri.UriSchemeHttps
            || baseUri.Host is not ("chatgpt.com" or "chat.openai.com"))
        {
            return null;
        }

        var normalized = baseUri.AbsoluteUri.TrimEnd('/');
        if (!normalized.Contains("/backend-api", StringComparison.Ordinal)) normalized += "/backend-api";
        if (!normalized.EndsWith("/wham/usage", StringComparison.Ordinal)) normalized += "/wham/usage";
        return new Uri(normalized);
    }

    internal static string CodexHome()
    {
        var configured = Environment.GetEnvironmentVariable("CODEX_HOME");
        return string.IsNullOrWhiteSpace(configured)
            ? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".codex")
            : Path.GetFullPath(configured);
    }

    private static CodexCredential? ReloadExternalCredential(CodexCredential credential) =>
        ReadCredential(
            credential.Path,
            credential.Key,
            credential.Label,
            credential.Plan,
            credential.AccountId,
            credential.Email,
            credential.Active);

    private static bool RefreshDisabled() => CredentialSupport.RefreshDisabled();

    private static string Base64Url(string value) => Convert.ToBase64String(Encoding.UTF8.GetBytes(value))
        .TrimEnd('=')
        .Replace('+', '-')
        .Replace('/', '_');

    internal static string AccountSelector(string accountId) => StableCardKey("interactive:" + accountId);

    internal static string StableCardKey(string key)
    {
        var digest = SHA256.HashData(Encoding.UTF8.GetBytes(key));
        return $"codex.{Convert.ToHexString(digest)[..10].ToLowerInvariant()}";
    }

    private static IReadOnlyList<CodexCredential> MergeLiveCredentials(
        IReadOnlyList<CodexCredential> nativeCredentials,
        IReadOnlyList<CodexCredential> cockpitCredentials,
        DateTimeOffset now,
        bool interactiveAuthoritative = false)
    {
        var merged = nativeCredentials.ToList();
        foreach (var credential in cockpitCredentials)
        {
            var duplicateIndex = merged.FindIndex(existing =>
                string.Equals(existing.AccessToken, credential.AccessToken, StringComparison.Ordinal)
                || SameIdentity(existing, credential));
            if (duplicateIndex < 0)
            {
                merged.Add(credential);
            }
            else if (!interactiveAuthoritative && credential.Active && !merged[duplicateIndex].Active)
            {
                merged[duplicateIndex] = credential;
            }
            else if (merged[duplicateIndex].Path.Length == 0 && credential.Path.Length == 0
                     && merged[duplicateIndex].Active == credential.Active
                     && PreferIncomingCockpitCredential(merged[duplicateIndex], credential, now))
            {
                merged[duplicateIndex] = credential;
            }
            else if ((credential.Active || (interactiveAuthoritative && string.IsNullOrWhiteSpace(merged[duplicateIndex].Plan)))
                     && !string.IsNullOrWhiteSpace(credential.Plan))
            {
                merged[duplicateIndex] = merged[duplicateIndex] with { Plan = credential.Plan };
            }
        }
        return merged;
    }

    private static bool PreferIncomingCockpitCredential(CodexCredential existing, CodexCredential incoming, DateTimeOffset now)
    {
        var existingExpired = existing.ExpiresAt is { } oldExpiry && oldExpiry <= now;
        var incomingExpired = incoming.ExpiresAt is { } newExpiry && newExpiry <= now;
        if (existingExpired != incomingExpired) return existingExpired;
        return existing.ExpiresAt is { } e && incoming.ExpiresAt is { } i && i > e;
    }

    private static IReadOnlyList<CodexPlanObservation> BuildPlanObservations(
        IReadOnlyList<AccountResult> accounts,
        DateTimeOffset now)
    {
        var byAccount = new Dictionary<string, CodexPlanObservation>(StringComparer.Ordinal);
        foreach (var account in accounts)
        {
            var accountId = account.Credential.AccountId;
            if (!CodexPlanChangeHistory.IsStableAccountId(accountId)) continue;
            var plan = CodexPlanNormalization.Normalize(account.Usage?.Plan)
                ?? CodexPlanNormalization.Normalize(account.Credential.Plan);
            var observation = new CodexPlanObservation(
                accountId!.Trim(),
                account.CapturedAt ?? now,
                plan,
                account.Usage?.Windows);
            if (!byAccount.TryGetValue(observation.AccountId, out var existing)
                || existing.Plan is null && plan is not null
                || plan is not null && observation.ObservedAt >= existing.ObservedAt)
            {
                byAccount[observation.AccountId] = observation;
            }
        }

        return byAccount.Values.ToArray();
    }

    private static IReadOnlyList<CodexAccountQuota> BuildAccountQuotas(
        IReadOnlyList<CockpitCodexQuotaAccount> cockpitAccounts,
        IReadOnlyList<AccountResult> accounts,
        DateTimeOffset now)
    {
        return cockpitAccounts
            .Where(account => !account.IsApiService && !string.IsNullOrWhiteSpace(account.AccountId))
            .Select(account =>
            {
                var result = accounts
                    .Where(candidate =>
                        string.Equals(candidate.Credential.Key, account.Key, StringComparison.Ordinal)
                        || !string.IsNullOrWhiteSpace(account.AccessToken)
                            && string.Equals(
                                candidate.Credential.AccessToken,
                                account.AccessToken,
                                StringComparison.Ordinal)
                        || SameAccountMetadata(candidate.Credential, account))
                    .OrderByDescending(candidate => candidate.Usage is not null)
                    .ThenByDescending(candidate => candidate.Live)
                    .FirstOrDefault();
                var rejected = result?.CockpitSignInRequired == true
                    || (result is { Credential.Imported: true, HttpStatus: 401 or 403 });
                var usage = rejected ? null : result?.Usage ?? account.Usage;
                var creditCount = usage?.ResetCreditsAvailable ?? account.ResetCreditsAvailable;
                var applicableCredits = result is { Live: true, Usage: not null }
                    ? result.Usage.ApplicableResetCredits : account.ApplicableResetCredits;
                if (applicableCredits > creditCount) applicableCredits = null;
                return new CodexAccountQuota(
                    account.Key["cockpit:".Length..],
                    usage?.Windows ?? [],
                    usage is null
                        ? account.CapturedAt
                        : result?.Usage is not null
                            ? result.CapturedAt ?? now
                            : account.CapturedAt ?? now,
                    result?.Error)
                {
                    CardKey = result is null
                        ? null
                        : StableCardKey(result.Credential.Key),
                    QuotaIdentity = StableCardKey($"strategy:{account.AccountId}"),
                    SubscriptionActiveUntil = account.SubscriptionActiveUntil,
                    ResetCreditsAvailable = creditCount,
                    ApplicableResetCredits = applicableCredits,
                    NextResetCreditExpiry = usage?.ResetCreditBatches is { } batches
                        ? batches.FirstOrDefault()?.ExpiresAt : account.NextResetCreditExpiry,
                    NextResetCreditCoversMainQuota = usage?.ResetCreditBatches is { } scoped
                        ? scoped.FirstOrDefault()?.CoversMainQuota == true : account.NextResetCreditCoversMainQuota,
                    ResetCreditBatches = usage?.ResetCreditBatches ?? account.ResetCreditBatches,
                };
            })
            .ToArray();
    }

    private static bool SameAccountMetadata(
        CodexCredential credential,
        CockpitCodexQuotaAccount account)
    {
        if (!string.IsNullOrWhiteSpace(credential.AccountId)
            && !string.IsNullOrWhiteSpace(account.AccountId))
        {
            return string.Equals(credential.AccountId, account.AccountId, StringComparison.Ordinal);
        }

        return !string.IsNullOrWhiteSpace(credential.Email)
            && !string.IsNullOrWhiteSpace(account.Email)
            && string.Equals(credential.Email, account.Email, StringComparison.OrdinalIgnoreCase);
    }

    private static AccountResult[] DistinctVisibleAccounts(IEnumerable<AccountResult> accounts)
    {
        var source = accounts.ToArray();
        var distinct = new List<AccountResult>();
        foreach (var account in source
                     .OrderByDescending(account => account.Usage is not null)
                     .ThenByDescending(account => account.Live)
                     .ThenByDescending(account => account.Credential.Active)
                     .ThenBy(account => account.DisplayIndex))
        {
            if (distinct.Any(existing => SameIdentity(existing.Credential, account.Credential))) continue;
            // Quota availability chooses the reading; current bindings choose account identity.
            // A cached reading must not turn an actively bound account into an idle one.
            var identity = source.Where(candidate => SameIdentity(candidate.Credential, account.Credential))
                .OrderByDescending(candidate => candidate.Credential.Active)
                .ThenByDescending(candidate => !string.IsNullOrWhiteSpace(candidate.Credential.AccessToken))
                .ThenBy(candidate => candidate.DisplayIndex).First();
            distinct.Add(account with { Credential = identity.Credential });
        }

        return distinct
            .OrderBy(account => account.Credential.AccountId ?? account.Credential.Key, StringComparer.Ordinal)
            .ToArray();
    }

    private static bool SameIdentity(CodexCredential left, CodexCredential right)
    {
        if (!string.IsNullOrWhiteSpace(left.AccountId)
            && !string.IsNullOrWhiteSpace(right.AccountId))
        {
            return string.Equals(left.AccountId, right.AccountId, StringComparison.Ordinal);
        }

        if (!string.IsNullOrWhiteSpace(left.Email)
            && !string.IsNullOrWhiteSpace(right.Email))
        {
            return string.Equals(left.Email, right.Email, StringComparison.OrdinalIgnoreCase);
        }

        return string.Equals(left.Key, right.Key, StringComparison.Ordinal);
    }

    private static QuotaCard ToCard(AccountResult account, int visibleAccountCount, int visibleIndex)
    {
        if (account.Usage is null)
        {
            return PlaceholderCard(account.Credential, visibleAccountCount, visibleIndex) with
            {
                CodexImport = account.CockpitSignInRequired ? CodexImportState.CockpitSignInRequired
                    : account.Credential.Imported && account.HttpStatus is 401 or 403 ? CodexImportState.SignInRequired
                    : account.Credential.Tracked ? CodexImportState.Saved : null,
            };
        }

        var usage = account.Usage;
        var card = new QuotaCard(
            StableCardKey(account.Credential.Key),
            ProviderKind.Codex,
            CodexDisplayFormatting.AccountLabel(visibleAccountCount, visibleIndex),
            (account.Credential.Tracked ? usage.Plan : null) ?? account.Credential.Plan ?? usage.Plan ?? (account.Credential.Active ? "Active" : null),
            "#10a37f",
            account.Credential.Active,
            usage.Windows)
        {
            AccountHint = CodexAccountFormatting.MaskEmail(account.Credential.Email),
            CodexAccountSelector = account.Credential.AccountId is { Length: > 0 } id ? AccountSelector(id) : null,
            HasAccountIdentity = !string.IsNullOrWhiteSpace(account.Credential.AccountId),
            CodexImport = account.Credential.Tracked ? CodexImportState.Saved : null,
            Credits = usage.Credits,
        };
        return account.CapturedAt is { } capturedAt
            ? card with { CapturedAt = capturedAt }
            : card;
    }

    private static string? ApiServiceDisplayName(
        IReadOnlyList<CockpitCodexQuotaAccount> services)
    {
        if (services.Count != 1 || string.IsNullOrWhiteSpace(services[0].ApiProviderName)) return null;
        var name = string.Join(
            " ",
            services[0].ApiProviderName!.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));
        return name.Length <= 64 ? name : name[..64];
    }

    private static QuotaCard ToServiceCard(
        IReadOnlyList<CockpitCodexQuotaAccount> services) => new(
        StableCardKey(string.Join('\0', services.Select(service => service.Key).Order(StringComparer.Ordinal))),
        ProviderKind.Codex,
        CodexDisplayFormatting.ApiServiceLabel(services.Count),
        "API key",
        "#64748b",
        true,
        [new QuotaWindow("API", null, null, TimeSpan.Zero)])
    {
        IsService = true,
        ServiceCount = services.Count,
        ServiceDisplayName = ApiServiceDisplayName(services),
    };

    private static QuotaCard PlaceholderCard(
        CodexCredential credential,
        int accountCount = 1,
        int displayIndex = 0) => new(
        StableCardKey(credential.Key),
        ProviderKind.Codex,
        CodexDisplayFormatting.AccountLabel(accountCount, displayIndex),
        credential.Plan,
        "#10a37f",
        credential.Active,
        [
            new QuotaWindow("5h", null, null, TimeSpan.FromHours(5)),
            new QuotaWindow("1w", null, null, TimeSpan.FromDays(7)),
        ])
        {
            AccountHint = CodexAccountFormatting.MaskEmail(credential.Email),
            CodexAccountSelector = credential.AccountId is { Length: > 0 } id ? AccountSelector(id) : null,
            HasAccountIdentity = !string.IsNullOrWhiteSpace(credential.AccountId),
        };

    private static ProviderResult Missing(string detail, ProviderHealthCode code) => new(
        ProviderKind.Codex,
        [PlaceholderCard(new CodexCredential("", "codex", "Codex", null, true, "", null, null, null, DefaultClientId, null))],
        new ProviderHealth(ProviderKind.Codex, false, detail, code))
        { ReplaceCachedCards = code == ProviderHealthCode.MissingCredentials };

    private static CodexCredential ImportedCredential(ImportedCodexLogin login) =>
        new("", "interactive:" + login.AccountId, "Codex", login.Plan, false, login.AccessToken,
            login.CockpitLinked ? null : login.RefreshToken, login.AccountId, login.Email, login.ClientId,
            CredentialSupport.JwtExpiry(login.AccessToken), Imported: !login.CockpitLinked, CockpitLinked: login.CockpitLinked);

    private sealed record CodexCredential(
        string Path,
        string Key,
        string Label,
        string? Plan,
        bool Active,
        string AccessToken,
        string? RefreshToken,
        string? AccountId,
        string? Email,
        string ClientId,
        DateTimeOffset? ExpiresAt,
        bool Imported = false,
        bool CockpitLinked = false)
    {
        public bool Tracked => Imported || CockpitLinked;
    }

    private sealed record ProfileTokenStats(
        long LifetimeTokens,
        long? RecentWeeklyAverageTokens);

    private sealed record AccountResult(
        CodexCredential Credential,
        int DisplayIndex,
        CodexUsageData? Usage,
        string? Error,
        ProviderHealthCode ErrorCode,
        int? HttpStatus,
        bool Live = true,
        DateTimeOffset? CapturedAt = null,
        long? ProfileLifetimeTokens = null,
        long? ProfileRecentWeeklyAverageTokens = null)
    {
        public bool CockpitSignInRequired => Credential.CockpitLinked && Credential.Path.Length == 0 && Live
            && (HttpStatus is 401 or 403 || Credential.AccessToken.Length == 0);
    }
}
