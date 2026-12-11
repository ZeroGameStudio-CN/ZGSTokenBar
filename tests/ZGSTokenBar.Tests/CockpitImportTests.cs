using System.Drawing;
using System.Net;
using System.Text;
using System.Text.Json;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;

internal static class CockpitImportTests
{
    internal static void Run()
    {
        var root = Directory.CreateTempSubdirectory("zgstokenbar-cockpit-import-fixture-").FullName;
        var previousHome = Environment.GetEnvironmentVariable("CODEX_HOME");
        var previousDisable = Environment.GetEnvironmentVariable("ZTB_DISABLE_REFRESH");
        try
        {
            var home = Path.Combine(root, "codex");
            var data = Path.Combine(root, "tokenbar");
            Directory.CreateDirectory(home);
            Environment.SetEnvironmentVariable("CODEX_HOME", home);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", null);
            var exported = Path.Combine(root, "cockpit.json");
            var single = Path.Combine(root, "auth.json");
            var exportedAt = DateTimeOffset.UtcNow.AddDays(-1);
            File.WriteAllText(exported, JsonSerializer.Serialize(new object[]
            {
                new { type = "codex", account_id = "idle", email = "idle@example.test", plan_type = "plus",
                    access_token = "fixture-old", refresh_token = "first-renewal", last_refresh = exportedAt,
                    subscription_active_until = "2020-01-01", account_password = "discard-this-field" },
                new { type = "codex", account_id = "excluded", access_token = "excluded-access", refresh_token = "excluded-refresh" },
                new { auth_mode = "apikey", OPENAI_API_KEY = "ignored-key" },
            }));
            File.WriteAllText(single, """{"tokens":{"account_id":"active","access_token":"fixture-active","refresh_token":"fixture-renew-active"}}""");
            var store = new ImportedCodexStore(data);
            var draft = new CockpitAccountImport(data);
            var invalid = Path.Combine(root, "invalid.json");
            File.WriteAllText(invalid, "{");
            try { draft.ReadExports([exported, invalid]); throw new InvalidOperationException("Invalid export was accepted."); }
            catch (JsonException) { Check(draft.Choices.Count == 0, "invalid batch leaves preview untouched"); }
            Check(draft.ReadExports([exported, single, single]) == 1 && draft.Choices.Count == 3, "batch formats, excluded type and deduplication");
            Check(!store.Exists && draft.Choices.All(row => !row.AlreadyImported), "preview and cancellation do not write credentials");
            Check(!draft.HasChanges(new HashSet<string>()), "no import until an account is selected");
            draft.Save(["idle", "active"]);
            Check(store.Read().Keys.Order().SequenceEqual(new[] { "active", "idle" }), "only explicit selections reach the store");
            var disk = Encoding.UTF8.GetString(File.ReadAllBytes(Directory.GetFiles(data, "*.dpapi").Single()));
            Check(!disk.Contains("fixture-old") && !disk.Contains("renewal") && !disk.Contains("example.test"), "encrypted storage");
            var reopened = new CockpitAccountImport(data);
            Check(reopened.Choices.Count == 2 && reopened.Choices.All(row => row.AlreadyImported), "saved selection after restart");
            var inputs = File.ReadAllText(exported);
            File.Delete(exported);
            File.Delete(single);

            using var handler = new QuotaHandler();
            using var http = new HttpClient(handler);
            var absentCockpit = Path.Combine(root, "no-cockpit");
            var first = new CodexQuotaService(http, absentCockpit, imports: store).FetchAsync(default).GetAwaiter().GetResult();
            Check(first.Cards.Count == 2 && first.Cards.All(card => !card.Active), "unbound imported accounts survive without Cockpit or export files");
            Check(handler.Rotations == 1 && store.Read()["idle"].RefreshToken == "next-renewal", "independent renewal is persisted");
            Check(first.Cards.Any(card => card.Badge == "pro" && card.Windows[0].UsedPercent == 72), "live plan and quota take precedence over old export");
            Check(QuotaApplicationContext.QuotaProvidersForRefresh(new HashSet<ProviderKind>(), false, true).SetEquals([ProviderKind.Codex]),
                "periodic quota includes saved accounts without a running Codex client");

            File.WriteAllText(Path.Combine(home, "auth.json"), """{"tokens":{"account_id":"active","access_token":"fixture-active"}}""");
            var registry = Path.Combine(root, "instances.json");
            File.WriteAllText(registry, JsonSerializer.Serialize(new { instances = new[] { new { codexHome = home } } }));
            var service = new CodexQuotaService(http, absentCockpit, registry, (homes, _) => homes.ToHashSet(), new ImportedCodexStore(data));
            var calls = handler.UsageRequests;
            var result = service.FetchAsync(default).GetAwaiter().GetResult();
            Check(handler.Rotations == 1 && handler.UsageRequests == calls + 2, "restart uses rotated login and deduplicates active account");
            Check(result.Cards.Count == 2 && result.Cards.Count(card => card.Active) == 1, "only bound account is active");
            var snapshot = QuotaCoordinator.MergeResults([result], null, DateTimeOffset.UtcNow);
            using var bar = new BarForm(new AppSettings { EnableAnimations = false }, snapshot,
                renderOnly: true, renderDpi: 96, activeProviders: new HashSet<ProviderKind> { ProviderKind.Codex });
            int VisibleCount()
            {
                using var frame = new Bitmap(bar.Width, bar.Height);
                bar.DrawToBitmap(frame, new Rectangle(Point.Empty, frame.Size));
                return bar.VisibleCodexAccountCount;
            }
            Check(VisibleCount() == 1, "idle login is folded");
            Check(bar.ConfigureGlassOverflow(null) == ("collapsed", 1), "CLI reports the hidden account");
            Check(bar.ConfigureGlassOverflow(true) == ("expanded", 1) && VisibleCount() == 2, "+N reveals imported quota through the CLI action");
            Check(bar.ConfigureGlassOverflow(true).Mode == "expanded" && bar.ConfigureGlassOverflow(false).Mode == "collapsed",
                "explicit CLI expansion and collapse are idempotent");
            Check(bar.ConfigureGlassOverflow(true).Mode == "expanded", "re-expand before dropping overflow");
            var singleOnlySnapshot = snapshot with { Cards = snapshot.Cards.Where(card => card.Active).ToArray() };
            bar.SetSnapshot(singleOnlySnapshot, new Dictionary<string, QuotaPaceEstimate>());
            Check(bar.ConfigureGlassOverflow(null) == ("collapsed", 0), "overflow reports collapsed once no hidden rings remain");

            // Transient 5xx preserves cached quota for both all-idle tracked fetches and partial failures.
            handler.FailIdleServerError = true;
            var partialFailure = service.FetchAsync(default).GetAwaiter().GetResult();
            var partialMerged = QuotaCoordinator.MergeResults([partialFailure], snapshot, DateTimeOffset.UtcNow);
            Check(partialMerged.Cards.Count == 2 && partialMerged.Cards.All(card => card.Windows.Any(w => w.UsedPercent is not null)),
                "partial transient failure preserves tracked account cached quota");
            var idleOnlySnapshot = QuotaCoordinator.MergeResults([first], null, DateTimeOffset.UtcNow);
            handler.FailAllServerError = true;
            var allIdleFailure = new CodexQuotaService(http, absentCockpit, imports: store).FetchAsync(default).GetAwaiter().GetResult();
            Check(!allIdleFailure.ReplaceCachedCards, "transient failure on idle tracked accounts does not wipe cached cards");
            var allIdleMerged = QuotaCoordinator.MergeResults([allIdleFailure], idleOnlySnapshot, DateTimeOffset.UtcNow);
            Check(allIdleMerged.Cards.Count == 2 && allIdleMerged.Cards.All(card => card.Windows.Any(w => w.UsedPercent is not null)),
                "all-idle transient failure preserves tracked accounts' cached quota");
            handler.FailIdleServerError = false;
            handler.FailAllServerError = false;

            // interactiveOnly refreshes only the registered interactive account and preserves tracked cached cards.
            var beforeScopedCalls = handler.UsageRequests;
            var scopedResult = service.FetchAsync(default, interactiveOnly: true).GetAwaiter().GetResult();
            Check(handler.UsageRequests == beforeScopedCalls + 1 && scopedResult.PreserveTrackedCachedCards,
                "interactiveOnly skips idle tracked accounts during 1-minute interactive polls");
            var scopedMerged = QuotaCoordinator.MergeResults([scopedResult], snapshot, DateTimeOffset.UtcNow);
            Check(scopedMerged.Cards.Count == 2, "interactiveOnly merge retains tracked cached accounts");

            // Exhausted-provider backoff stays disabled when any Codex card lacks usage, and activates once all are exhausted.
            var nowExhausted = DateTimeOffset.UtcNow;
            var exhaustedCard = new QuotaCard("codex.ex1", ProviderKind.Codex, "Codex", "pro", "#10a37f", false,
                [new QuotaWindow("5h", 100, nowExhausted.AddHours(2), TimeSpan.FromHours(5))])
                { CapturedAt = nowExhausted.AddMinutes(-1), CodexImport = CodexImportState.Saved };
            var pendingCard = exhaustedCard with { Key = "codex.ex2", Windows = [new QuotaWindow("5h", null, null, TimeSpan.FromHours(5))] };
            Check(QuotaCoordinator.ShouldDeferProviderRefresh(new([exhaustedCard], [], nowExhausted), ProviderKind.Codex, nowExhausted, nowExhausted.AddMinutes(-1)),
                "fully exhausted tracked Codex accounts defer refreshes");
            Check(!QuotaCoordinator.ShouldDeferProviderRefresh(new([exhaustedCard, pendingCard], [], nowExhausted), ProviderKind.Codex, nowExhausted, nowExhausted.AddMinutes(-1)),
                "unobserved tracked Codex account prevents exhausted refresh deferral");

            // A Cockpit-linked row cannot be silently downgraded by a file import, while explicit sync upgrades a file import.
            var cockpitKey = new byte[32];
            System.Security.Cryptography.RandomNumberGenerator.Fill(cockpitKey);
            var syncCockpit = Path.Combine(root, "sync-cockpit");
            var syncAccountsDir = Path.Combine(syncCockpit, "codex_accounts");
            Directory.CreateDirectory(syncAccountsDir);
            var previousCockpitEnv = Environment.GetEnvironmentVariable("COCKPIT_TOOLS_DATA_DIR");
            Environment.SetEnvironmentVariable("COCKPIT_TOOLS_DATA_DIR", syncCockpit);
            try
            {
                File.WriteAllText(Path.Combine(syncCockpit, "secure-account-storage.key"), Convert.ToBase64String(cockpitKey));
                File.WriteAllText(Path.Combine(syncCockpit, "codex_accounts.json"),
                    """{"accounts":[{"id":"idle-row","plan_type":"pro"},{"id":"active-row","plan_type":"pro"}]}""");
                void WriteEncrypted(string fileName, string rowId, string accountId, string token)
                {
                    var plain = JsonSerializer.SerializeToUtf8Bytes(new
                    {
                        id = rowId, account_id = accountId, email = accountId + "@example.test", plan_type = "pro",
                        tokens = new { access_token = token, id_token = "id", refresh_token = "rt" },
                    });
                    var nonce = new byte[12];
                    var cipher = new byte[plain.Length];
                    var tag = new byte[16];
                    using var aes = new System.Security.Cryptography.AesGcm(cockpitKey, 16);
                    aes.Encrypt(nonce, plain, cipher, tag);
                    File.WriteAllText(Path.Combine(syncAccountsDir, fileName), JsonSerializer.Serialize(new
                    {
                        version = 1, kind = "codex", algorithm = "AES-256-GCM",
                        nonce = Convert.ToBase64String(nonce), ciphertext = Convert.ToBase64String([.. cipher, .. tag]),
                    }));
                }
                WriteEncrypted("idle.json", "idle-row", "idle", "cockpit-idle-token");
                WriteEncrypted("active.json", "active-row", "active", "cockpit-active-token");
                var upgraded = CodexAccountsCommands.Execute(data, new("sync", Ids: [CodexQuotaService.AccountSelector("active")]));
                Check(upgraded.Changed == 1 && store.Read()["active"].CockpitLinked && store.Read()["active"].RefreshToken.Length == 0,
                    "explicit sync upgrades an existing static file import to a Cockpit link");
                var linkedDraft = new CockpitAccountImport(data);
                linkedDraft.ReadCockpit();
                File.WriteAllText(single, """{"tokens":{"account_id":"active","access_token":"static-override","refresh_token":"static-rt"}}""");
                linkedDraft.ReadExports([single]);
                Check(!linkedDraft.HasChanges(new HashSet<string> { "active", "idle" }),
                    "loading a JSON backup matching an already-linked Cockpit account does not mark a downgrade change");
                var blockedDowngrade = CodexAccountsCommands.Execute(data, new("import", [single], All: true));
                Check(blockedDowngrade.Changed == 0 && store.Read()["active"].CockpitLinked,
                    "CLI import never silently downgrades a Cockpit-linked account to a static refresh token");
                handler.RejectActive = true;
                var nativeRejected = new CodexQuotaService(http, syncCockpit, registry, (homes, _) => homes.ToHashSet(), store)
                    .FetchAsync(default).GetAwaiter().GetResult();
                var activeCard = nativeRejected.Cards.Single(card => card.CodexAccountSelector == CodexQuotaService.AccountSelector("active"));
                Check(activeCard.CodexImport != CodexImportState.CockpitSignInRequired,
                    "native auth.json 401 is not misreported as CockpitSignInRequired when the account is also Cockpit-linked");
                handler.RejectActive = false;
            }
            finally
            {
                Environment.SetEnvironmentVariable("COCKPIT_TOOLS_DATA_DIR", previousCockpitEnv);
            }
            File.WriteAllText(exported, inputs);
            reopened.ReadExports([exported]);
            reopened.Save(["idle", "active"]);
            Check(store.Read()["idle"].RefreshToken == "next-renewal", "old backup cannot roll back rotated login");
            File.WriteAllText(exported, """{"type":"codex","account_id":"idle","access_token":"fixture-old","refresh_token":"first-renewal"}""");
            var retry = CodexAccountsCommands.Execute(data, new("import", [exported], All: true));
            Check(retry.Changed == 0 && store.Read()["idle"].RefreshToken == "next-renewal", "replayed undated CLI export preserves rotated login");
            handler.RejectIdle = true;
            var failed = service.FetchAsync(default).GetAwaiter().GetResult();
            Check(failed.Cards.Any(card => card.CodexImport == CodexImportState.SignInRequired && card.Windows.All(window => window.UsedPercent is null)),
                "a refused import remains identifiable without an invented quota");
            new CockpitAccountImport(data).Save(["active"]);
            Check(!store.Read().ContainsKey("idle"), "removing a saved login is local and durable");
            Check(store.SaveRotation("idle", "fixture-new", "next-renewal", "late-access", null) is null,
                "late refresh cannot resurrect a removed login");
            new CockpitAccountImport(data).Save([]);
            Check(!store.Exists, "last removal restores normal activity-based polling");
        }
        finally
        {
            Environment.SetEnvironmentVariable("CODEX_HOME", previousHome);
            Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", previousDisable);
            Directory.Delete(root, true);
        }
    }

    private static void Check(bool value, string name)
    {
        if (!value) throw new InvalidOperationException("Cockpit import fixture: " + name);
    }

    private sealed class QuotaHandler : HttpMessageHandler
    {
        internal int Rotations;
        internal int UsageRequests;
        internal bool RejectIdle;
        internal bool RejectActive;
        internal bool FailIdleServerError;
        internal bool FailAllServerError;

        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            if (request.Method == HttpMethod.Post && request.RequestUri?.Host == "auth.openai.com")
            {
                Interlocked.Increment(ref Rotations);
                var form = await request.Content!.ReadAsStringAsync(cancellationToken);
                return form.Contains("first-renewal", StringComparison.Ordinal) && !RejectIdle
                    ? Json("""{"access_token":"fixture-new","refresh_token":"next-renewal"}""")
                    : new(HttpStatusCode.Unauthorized);
            }
            if (request.RequestUri?.AbsolutePath.EndsWith("/wham/usage") != true) return new(HttpStatusCode.NotFound);
            Interlocked.Increment(ref UsageRequests);
            var id = request.Headers.GetValues("ChatGPT-Account-Id").Single();
            var token = request.Headers.Authorization?.Parameter;
            if (FailAllServerError || (id == "idle" && FailIdleServerError)) return new(HttpStatusCode.BadGateway);
            if (id == "active" && RejectActive) return new(HttpStatusCode.Unauthorized);
            if (id == "idle" && (token != "fixture-new" || RejectIdle)) return new(HttpStatusCode.Unauthorized);
            Check(id == "idle" || id == "active" && token == "fixture-active", "correct credential for account");
            return Json(JsonSerializer.Serialize(new { plan_type = "pro", rate_limit = new { primary_window = new
            { used_percent = id == "idle" ? 72 : 14, limit_window_seconds = 18000, reset_at = DateTimeOffset.UtcNow.AddHours(3).ToUnixTimeSeconds() } } }));
        }

        private static HttpResponseMessage Json(string body) => new(HttpStatusCode.OK)
            { Content = new StringContent(body, Encoding.UTF8, "application/json") };
    }
}
