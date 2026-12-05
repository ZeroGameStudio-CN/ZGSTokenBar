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
            if (id == "idle" && (token != "fixture-new" || RejectIdle)) return new(HttpStatusCode.Unauthorized);
            Check(id == "idle" || id == "active" && token == "fixture-active", "correct credential for account");
            return Json(JsonSerializer.Serialize(new { plan_type = "pro", rate_limit = new { primary_window = new
            { used_percent = id == "idle" ? 72 : 14, limit_window_seconds = 18000, reset_at = DateTimeOffset.UtcNow.AddHours(3).ToUnixTimeSeconds() } } }));
        }

        private static HttpResponseMessage Json(string body) => new(HttpStatusCode.OK)
            { Content = new StringContent(body, Encoding.UTF8, "application/json") };
    }
}
