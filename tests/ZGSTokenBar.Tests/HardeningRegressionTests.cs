using System.Drawing;
using System.Drawing.Imaging;
using System.Net;
using System.Net.Http.Headers;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Windows.Forms;
using ZGSTokenBar.App;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.Tests;

internal static class HardeningRegressionTests
{
    internal static void Run()
    {
        TestCodexExternalRefreshSerializesAndMerges();
        TestCodexExternalRefreshPreservesPeerRotation();
        TestClaudeExternalRefreshHonorsDisableFlagAndMerges();
        TestCodexReaderPartialTrailingLineNoDoubleCountOrLostSpend();
        TestCredentialSupportRotationAndRetryContention();
        TestLayeredTaskbarEmbedReattachAfterUpdateLayeredWindow();
        TestGlassDockPainterConcurrentWatermarkAndQuantizedFonts();
    }

    private static void TestCodexExternalRefreshSerializesAndMerges()
    {
        WithTempEnv(
            ["CODEX_HOME", "ZTB_DISABLE_REFRESH"],
            dir =>
            {
                Environment.SetEnvironmentVariable("CODEX_HOME", dir);
                Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", null);
                var authPath = Path.Combine(dir, "auth.json");
                var expiredJwt = FakeJwt(DateTimeOffset.UtcNow.AddMinutes(-10));
                var freshJwt = FakeJwt(DateTimeOffset.UtcNow.AddHours(2));
                File.WriteAllText(authPath, $$"""
                {
                  "tokens": {
                    "access_token": "{{expiredJwt}}",
                    "refresh_token": "rt-old",
                    "account_id": "acct-merge"
                  },
                  "custom_note": "before"
                }
                """);

                var tokenPosts = 0;
                var handler = new StubHandler(async (request, ct) =>
                {
                    if (request.RequestUri!.AbsoluteUri.Contains("/oauth/token", StringComparison.Ordinal))
                    {
                        Interlocked.Increment(ref tokenPosts);
                        // Simulate CLI updating an unrelated field while refresh POST is in flight.
                        await Task.Delay(80, ct);
                        var node = JsonNode.Parse(File.ReadAllText(authPath))!.AsObject();
                        node["custom_note"] = "updated-mid-refresh";
                        File.WriteAllText(authPath, node.ToJsonString());
                        return JsonResponse($$"""{"access_token":"{{freshJwt}}","refresh_token":"rt-new"}""");
                    }
                    return JsonResponse("""{"plan_type":"pro","rate_limit":{"primary_window":{"used_percent":12,"limit_window_seconds":18000,"reset_at":1893456000}}}""");
                });

                using var http = new HttpClient(handler);
                var empty = Path.Combine(dir, "empty");
                Directory.CreateDirectory(empty);
                var serviceA = new CodexQuotaService(http, empty, Path.Combine(empty, "missing.json"), imports: new ImportedCodexStore(empty));
                var serviceB = new CodexQuotaService(http, empty, Path.Combine(empty, "missing.json"), imports: new ImportedCodexStore(empty));
                Task.WhenAll(serviceA.FetchAsync(CancellationToken.None), serviceB.FetchAsync(CancellationToken.None)).GetAwaiter().GetResult();

                Check(tokenPosts == 1, $"Concurrent Codex external refreshes serialize to one POST (got {tokenPosts}).");
                var saved = JsonDocument.Parse(File.ReadAllText(authPath)).RootElement;
                Check(saved.GetProperty("tokens").GetProperty("access_token").GetString() == freshJwt,
                    "Codex rotated access_token is merged even after an unrelated field changed mid-refresh.");
                Check(saved.GetProperty("tokens").GetProperty("refresh_token").GetString() == "rt-new",
                    "Codex rotated refresh_token is persisted.");
                Check(saved.GetProperty("custom_note").GetString() == "updated-mid-refresh",
                    "Unrelated Codex auth.json field updated during refresh is preserved.");
            });
    }

    private static void TestCodexExternalRefreshPreservesPeerRotation()
    {
        WithTempEnv(
            ["CODEX_HOME", "ZTB_DISABLE_REFRESH"],
            dir =>
            {
                Environment.SetEnvironmentVariable("CODEX_HOME", dir);
                Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", null);
                var authPath = Path.Combine(dir, "auth.json");
                var expiredJwt = FakeJwt(DateTimeOffset.UtcNow.AddMinutes(-10));
                var peerJwt = FakeJwt(DateTimeOffset.UtcNow.AddHours(3));
                var oursJwt = FakeJwt(DateTimeOffset.UtcNow.AddHours(2));
                File.WriteAllText(authPath, $$"""
                {
                  "tokens": {
                    "access_token": "{{expiredJwt}}",
                    "refresh_token": "rt-old",
                    "account_id": "acct-peer"
                  }
                }
                """);

                string? seenUsageAuth = null;
                var handler = new StubHandler((request, _) =>
                {
                    if (request.RequestUri!.AbsoluteUri.Contains("/oauth/token", StringComparison.Ordinal))
                    {
                        File.WriteAllText(authPath, $$"""
                        {
                          "tokens": {
                            "access_token": "{{peerJwt}}",
                            "refresh_token": "rt-peer",
                            "account_id": "acct-peer"
                          }
                        }
                        """);
                        return Task.FromResult(JsonResponse($$"""{"access_token":"{{oursJwt}}","refresh_token":"rt-ours"}"""));
                    }
                    seenUsageAuth = request.Headers.Authorization?.Parameter;
                    return Task.FromResult(JsonResponse("""{"plan_type":"pro","rate_limit":{"primary_window":{"used_percent":10,"limit_window_seconds":18000,"reset_at":1893456000}}}"""));
                });

                using var http = new HttpClient(handler);
                var empty = Path.Combine(dir, "empty");
                Directory.CreateDirectory(empty);
                var service = new CodexQuotaService(http, empty, Path.Combine(empty, "missing.json"), imports: new ImportedCodexStore(empty));
                service.FetchAsync(CancellationToken.None).GetAwaiter().GetResult();

                var saved = JsonDocument.Parse(File.ReadAllText(authPath)).RootElement.GetProperty("tokens");
                Check(saved.GetProperty("refresh_token").GetString() == "rt-peer"
                    && saved.GetProperty("access_token").GetString() == peerJwt,
                    "External CLI refresh_token rotation wins over an overlapping in-flight refresh.");
                Check(seenUsageAuth == peerJwt, "Usage request adopts the peer-rotated access token reloaded from disk.");
            });
    }

    private static void TestClaudeExternalRefreshHonorsDisableFlagAndMerges()
    {
        WithTempEnv(
            ["CLAUDE_CONFIG_DIR", "ZTB_DISABLE_REFRESH"],
            dir =>
            {
                Environment.SetEnvironmentVariable("CLAUDE_CONFIG_DIR", dir);
                var credPath = Path.Combine(dir, ".credentials.json");
                var expiredMs = DateTimeOffset.UtcNow.AddMinutes(-5).ToUnixTimeMilliseconds();
                File.WriteAllText(credPath, $$"""
                {
                  "claudeAiOauth": {
                    "accessToken": "cl-old",
                    "refreshToken": "cl-rt-old",
                    "expiresAt": {{expiredMs}}
                  },
                  "extra": "keep-me"
                }
                """);

                var tokenPosts = 0;
                var handler = new StubHandler(async (request, ct) =>
                {
                    if (request.RequestUri!.AbsoluteUri.Contains("/oauth/token", StringComparison.Ordinal))
                    {
                        Interlocked.Increment(ref tokenPosts);
                        await Task.Delay(80, ct);
                        var node = JsonNode.Parse(File.ReadAllText(credPath))!.AsObject();
                        node["extra"] = "updated-by-cli";
                        File.WriteAllText(credPath, node.ToJsonString());
                        return JsonResponse("""{"access_token":"cl-new","refresh_token":"cl-rt-new","expires_in":3600}""");
                    }
                    return JsonResponse("""{"five_hour":{"utilization":20,"resets_at":"2030-01-01T00:00:00Z"}}""");
                });

                using var http = new HttpClient(handler);
                var settings = new AppSettings { AutoRefreshClaudeOAuth = true };
                Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", "1");
                new ClaudeQuotaService(http).FetchAsync(settings, CancellationToken.None, allowOAuthRefresh: true).GetAwaiter().GetResult();
                Check(tokenPosts == 0, "Claude refresh respects ZTB_DISABLE_REFRESH=1.");

                Environment.SetEnvironmentVariable("ZTB_DISABLE_REFRESH", null);
                var a = new ClaudeQuotaService(http).FetchAsync(settings, CancellationToken.None);
                var b = new ClaudeQuotaService(http).FetchAsync(settings, CancellationToken.None);
                Task.WhenAll(a, b).GetAwaiter().GetResult();

                Check(tokenPosts == 1, $"Concurrent Claude refreshes serialize to one POST (got {tokenPosts}).");
                var saved = JsonDocument.Parse(File.ReadAllText(credPath)).RootElement;
                Check(saved.GetProperty("claudeAiOauth").GetProperty("accessToken").GetString() == "cl-new"
                    && saved.GetProperty("claudeAiOauth").GetProperty("refreshToken").GetString() == "cl-rt-new"
                    && saved.GetProperty("extra").GetString() == "updated-by-cli",
                    "Claude refresh merges rotated tokens while retaining unrelated field updates.");
            });
    }

    private static string FakeJwt(DateTimeOffset expiresAt)
    {
        static string Encode(string json) => Convert.ToBase64String(Encoding.UTF8.GetBytes(json))
            .TrimEnd('=').Replace('+', '-').Replace('/', '_');
        return $"{Encode("""{"alg":"none"}""")}.{Encode($$"""{"exp":{{expiresAt.ToUnixTimeSeconds()}}}""")}.sig";
    }

    private static HttpResponseMessage JsonResponse(string json) => new(HttpStatusCode.OK)
    {
        Content = new StringContent(json, Encoding.UTF8, new MediaTypeHeaderValue("application/json")),
    };

    private static void WithTempEnv(string[] names, Action<string> body)
    {
        var saved = names.ToDictionary(name => name, Environment.GetEnvironmentVariable, StringComparer.Ordinal);
        var dir = Path.Combine(Path.GetTempPath(), $"zgstokenbar-oauth-hardening-{Guid.NewGuid():N}");
        Directory.CreateDirectory(dir);
        try { body(dir); }
        finally
        {
            foreach (var pair in saved) Environment.SetEnvironmentVariable(pair.Key, pair.Value);
            try { Directory.Delete(dir, recursive: true); } catch { }
        }
    }

    private static void Check(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }

    private static void TestCodexReaderPartialTrailingLineNoDoubleCountOrLostSpend()
    {
        var dir = Path.Combine(Path.GetTempPath(), $"zgstokenbar-partial-line-{Guid.NewGuid():N}");
        var sessions = Path.Combine(dir, "sessions", "2026", "12", "10");
        Directory.CreateDirectory(sessions);
        try
        {
            var now = new DateTimeOffset(2026, 12, 10, 10, 0, 0, TimeSpan.Zero);
            var ts1 = now.AddMinutes(-5).ToString("O");
            var ts2 = now.AddMinutes(-1).ToString("O");
            static string Line(string ts, long total, long input, long output, long lastTotal, long lastInput, long lastOutput) =>
                JsonSerializer.Serialize(new
                {
                    timestamp = ts,
                    type = "event_msg",
                    payload = new
                    {
                        type = "token_count",
                        info = new
                        {
                            total_token_usage = new { total_tokens = total, input_tokens = input, cached_input_tokens = 0, output_tokens = output },
                            last_token_usage = new { total_tokens = lastTotal, input_tokens = lastInput, cached_input_tokens = 0, output_tokens = lastOutput },
                        },
                    },
                });

            // Case A: 2 lines where line 2 initially lacks trailing '\n'; completing line 2 must not double-count.
            var twoLinePath = Path.Combine(sessions, "rollout-2026-12-10T09-55-00-00000000-0000-0000-0000-000000000001.jsonl");
            var line1 = Line(ts1, 600, 400, 200, 600, 400, 200);
            var line2 = Line(ts2, 1000, 700, 300, 400, 300, 100);
            File.WriteAllText(twoLinePath, line1 + "\n" + line2);

            var readerA = new CodexTokenUsageReader();
            var pass1A = readerA.Refresh(dir, now);
            Check(pass1A.Summary is { LocalTokens: 1000, TodayTokens: 1000 },
                $"Case A pass 1 expected 1000/1000, got {pass1A.Summary?.LocalTokens}/{pass1A.Summary?.TodayTokens}.");

            File.AppendAllText(twoLinePath, "\n");
            var pass2A = new CodexTokenUsageReader(pass1A.Index).Refresh(dir, now.AddSeconds(10));
            Check(pass2A.Summary is { LocalTokens: 1000, TodayTokens: 1000 },
                $"Case A pass 2 must not double-count trailing line (got {pass2A.Summary?.LocalTokens}/{pass2A.Summary?.TodayTokens}).");
            var spendA = pass2A.Index.Files.Single(f => f.Key == CodexTokenUsageReader.SessionFileKey(Path.GetFileName(twoLinePath)))
                .DailyModelUsage?.Sum(u => u.InputTokens + u.OutputTokens + u.UnattributedTokens) ?? 0;
            Check(spendA == 1000, $"Case A spend total should be 1000, got {spendA}.");

            // Case B: single line initially lacking '\n' (SpendScannedLength == 0); appending '\n' must record spend without double-counting total.
            var oneLinePath = Path.Combine(sessions, "rollout-2026-12-10T09-56-00-00000000-0000-0000-0000-000000000002.jsonl");
            var onlyLine = Line(ts2, 500, 300, 200, 500, 300, 200);
            File.WriteAllText(oneLinePath, onlyLine);

            var pass1B = new CodexTokenUsageReader().Refresh(dir, now);
            Check(pass1B.Summary is { LocalTokens: 1500, TodayTokens: 1500 },
                $"Case B pass 1 expected 1500/1500, got {pass1B.Summary?.LocalTokens}/{pass1B.Summary?.TodayTokens}.");
            File.AppendAllText(oneLinePath, "\n");
            var pass2B = new CodexTokenUsageReader(pass1B.Index).Refresh(dir, now.AddSeconds(10));
            Check(pass2B.Summary is { LocalTokens: 1500, TodayTokens: 1500 },
                $"Case B pass 2 must not double-count single line (got {pass2B.Summary?.LocalTokens}/{pass2B.Summary?.TodayTokens}).");
            var spendB = pass2B.Index.Files.Single(f => f.Key == CodexTokenUsageReader.SessionFileKey(Path.GetFileName(oneLinePath)))
                .DailyModelUsage?.Sum(u => u.InputTokens + u.OutputTokens + u.UnattributedTokens) ?? 0;
            Check(spendB == 500, $"Case B spend total must not drop line 1 (got {spendB}).");
        }
        finally
        {
            try { Directory.Delete(dir, recursive: true); } catch { }
        }
    }

    private static void TestLayeredTaskbarEmbedReattachAfterUpdateLayeredWindow()
    {
        using var parent = new Form
        {
            FormBorderStyle = FormBorderStyle.None,
            ShowInTaskbar = false,
            StartPosition = FormStartPosition.Manual,
            Bounds = new Rectangle(-30000, -30000, 600, 48),
            Opacity = 0,
        };
        using var child = new LayeredFixtureForm();
        parent.Show();
        child.Show();
        Application.DoEvents();
        using var frame = new Bitmap(120, 44, PixelFormat.Format32bppPArgb);
        Check(LayeredWindow.Update(child.Handle, frame, resetStyle: false),
            "Top-level layered fixture accepts UpdateLayeredWindow.");
        child.Hide();
        var original = TaskbarEmbedding.Attach(child.Handle, parent.Handle, out var failure);
        Check(original is not null && TaskbarEmbedding.ParentOf(child.Handle) == parent.Handle
            && TaskbarEmbedding.IsChild(child.Handle),
            $"Attach succeeds on previously updated WS_EX_LAYERED window (failure='{failure}').");
        TaskbarEmbedding.Detach(child.Handle, original!.Value);
        Check(!TaskbarEmbedding.IsChild(child.Handle) && TaskbarEmbedding.ParentOf(child.Handle) != parent.Handle,
            "Detach restores top-level window cleanly.");
        Check(LayeredWindow.Update(child.Handle, frame, resetStyle: true),
            "Detached window renders layered frame again.");
        child.Hide();
        var reattached = TaskbarEmbedding.Attach(child.Handle, parent.Handle, out var reattachFailure);
        Check(reattached is not null && TaskbarEmbedding.ParentOf(child.Handle) == parent.Handle,
            $"Re-attach after top-level layered frame succeeds without error 87 (failure='{reattachFailure}').");
        TaskbarEmbedding.Detach(child.Handle, reattached!.Value);
    }

    private static void TestGlassDockPainterConcurrentWatermarkAndQuantizedFonts()
    {
        using var icon = new Bitmap(32, 32, PixelFormat.Format32bppArgb);
        using (var g = Graphics.FromImage(icon))
        {
            g.Clear(Color.FromArgb(255, 20, 30, 40));
            using var b = new SolidBrush(Color.White);
            g.FillEllipse(b, 8, 8, 16, 16);
        }
        var results = new Bitmap[8];
        Parallel.For(0, results.Length, i =>
        {
            results[i] = GlassDockPainter.BakedIcon(icon, 24, 1f, 1f);
        });
        Check(results[0].Width == 24 && results[0].Height == 24
            && results.All(bitmap => ReferenceEquals(bitmap, results[0])),
            "BakedIcon returns the same cached 24x24 bitmap safely under concurrency.");
    }

    private static void TestCredentialSupportRotationAndRetryContention()
    {
        Check(!CredentialSupport.ShouldWriteRotatedTokens("peer-access", "same-refresh", "old-access", "same-refresh", "same-refresh"),
            "Echoing the unchanged refresh token does not overwrite a peer-refreshed access token.");
        Check(CredentialSupport.ShouldWriteRotatedTokens("peer-access", "same-refresh", "old-access", "same-refresh", "rotated-refresh"),
            "A genuinely rotated refresh token may update disk when the on-disk refresh token still matches.");

        var root = Directory.CreateTempSubdirectory("zgstokenbar-lock-retry-");
        try
        {
            var target = Path.Combine(root.FullName, "auth.json");
            var lockPath = Path.Combine(root.FullName, ".auth.json.wmt.lock");
            using var held = new FileStream(lockPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
            var updated = CredentialSupport.TryAtomicUpdateWithRetry(
                target,
                _ => ("{}", true),
                out var result,
                attempts: 1);
            Check(!updated && !result && !File.Exists(target),
                "TryAtomicUpdateWithRetry returns false without throwing when the final attempt hits IOException.");
        }
        finally
        {
            try { root.Delete(true); } catch { }
        }
    }

    private sealed class LayeredFixtureForm : Form
    {
        public LayeredFixtureForm()
        {
            FormBorderStyle = FormBorderStyle.None;
            ShowInTaskbar = false;
            StartPosition = FormStartPosition.Manual;
            Bounds = new Rectangle(-29800, -30000, 120, 44);
        }

        protected override CreateParams CreateParams
        {
            get
            {
                var p = base.CreateParams;
                p.ExStyle |= LayeredWindow.ExStyle | 0x00000080 | 0x08000000;
                return p;
            }
        }
    }

    private sealed class StubHandler(Func<HttpRequestMessage, CancellationToken, Task<HttpResponseMessage>> send) : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken) =>
            send(request, cancellationToken);
    }
}
