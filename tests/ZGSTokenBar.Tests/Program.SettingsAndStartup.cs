using System.Drawing;
using System.Diagnostics;
using System.Globalization;
using System.Net;
using System.Text.Json;
using System.Text.Json.Nodes;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;

internal partial class Program
{
    static void TestSettingsNormalization()
    {
        var settings = new AppSettings
        {
            EnabledProviders = ["codex", "codex", "unknown"],
            RefreshMinutes = 99,
            TaskbarPosition = 1.5,
            TaskbarMonitor = "  \\\\.\\DISPLAY2  ",
            TaskbarPositions = new Dictionary<string, double>
            {
                [" DISPLAY2 "] = 1.5,
                ["DISPLAY3"] = double.NaN,
            },
        };
        settings.Normalize();
        Equal(1, settings.EnabledProviders.Length, "deduplicated providers");
        Equal("codex", settings.EnabledProviders[0], "provider");
        Equal(60, settings.RefreshMinutes, "refresh clamp");
        Equal(1d, settings.TaskbarPosition, "taskbar position upper clamp");
        Equal(@"\\.\DISPLAY2", settings.TaskbarMonitor, "taskbar monitor trims whitespace");
        Equal(1d, settings.TaskbarPositions[@"DISPLAY2"], "per-monitor taskbar position clamps");
        Equal(false, settings.TaskbarPositions.ContainsKey("DISPLAY3"), "invalid per-monitor position is removed");
        Equal(true, new AppSettings().AutoRefreshClaudeOAuth, "Claude OAuth refresh defaults on");
        Equal("midnight", new AppSettings().BackgroundPalette, "original background palette defaults on");
        var noProviders = new AppSettings { EnabledProviders = [] };
        noProviders.Normalize();
        Equal(0, noProviders.EnabledProviders.Length, "an explicit empty provider list remains independently disabled");

        var disabledSystemMetrics = new AppSettings
        {
            PluginEnabled = new(StringComparer.Ordinal) { ["zgstokenbar.metrics.system"] = false },
        };
        disabledSystemMetrics.Normalize();
        Equal(false, disabledSystemMetrics.PluginEnabled["zgstokenbar.metrics.system"], "system metrics can be disabled independently");

        var codexDependencies = new AppSettings
        {
            EnabledProviders = ["claude"],
            EnableSub2ApiPool = true,
            PluginEnabled = new(StringComparer.Ordinal) { ["zgstokenbar.usage.codex-local"] = true },
        };
        codexDependencies.Normalize();
        Equal(false, codexDependencies.EnableSub2ApiPool, "Sub2API is disabled when Codex is disabled");
        Equal(false, codexDependencies.PluginEnabled["zgstokenbar.usage.codex-local"], "local Codex usage is disabled when Codex is disabled");

        var palette = new AppSettings { BackgroundPalette = " NAVY " };
        palette.Normalize();
        Equal("navy", palette.BackgroundPalette, "background palette normalizes case and whitespace");
        palette.BackgroundPalette = "custom-bright";
        palette.Normalize();
        Equal("midnight", palette.BackgroundPalette, "unknown background palette restores the safe default");

        var legacyRadar = JsonSerializer.Deserialize<AppSettings>("""
            {"EnableRadar":true,"EnableRadarAlerts":true,"RadarModelGroups":{"gpt":true},
             "PluginEnabled":{"zgstokenbar.intelligence.radar":true,"zgstokenbar.metrics.system":true},
             "PluginEnablementDecisions":["zgstokenbar.intelligence.radar"],
             "AutoEnabledPlugins":["zgstokenbar.intelligence.radar"]}
            """)!;
        legacyRadar.Normalize();
        Equal(false, legacyRadar.PluginEnabled.ContainsKey("zgstokenbar.intelligence.radar"), "retired Radar plugin state is dropped from old settings");
        Equal(true, legacyRadar.PluginEnabled["zgstokenbar.metrics.system"], "old Radar keys do not disturb other plugin state");
        Equal(0, legacyRadar.PluginEnablementDecisions.Length + legacyRadar.AutoEnabledPlugins.Length, "retired Radar decisions are dropped");

        var invalidTaskbarPosition = new AppSettings { TaskbarPosition = double.NaN };
        invalidTaskbarPosition.Normalize();
        Equal<double?>(null, invalidTaskbarPosition.TaskbarPosition, "invalid taskbar position reset");

        var mixedCase = new AppSettings
        {
            EnabledProviders = [" CODEX ", "Claude", "codex", null!],
        };
        mixedCase.Normalize();
        Equal(2, mixedCase.EnabledProviders.Length, "case-insensitive provider normalization count");
        Equal("codex", mixedCase.EnabledProviders[0], "normalized Codex provider");
        Equal("claude", mixedCase.EnabledProviders[1], "normalized Claude provider");

        var nullProviders = new AppSettings { EnabledProviders = null! };
        nullProviders.Normalize();
        Equal(0, nullProviders.EnabledProviders.Length, "an invalid null provider list normalizes to empty");

        var collapsedGroups = new AppSettings
        {
            CollapsedMiniGroups =
            [
                " CLAUDE:QUOTA:0 ",
                "codex:quota:0",
                "codex:quota:0",
                "codex:account@example.test:0",
                "unknown:quota:0",
            ],
        };
        collapsedGroups.Normalize();
        Equal(true, collapsedGroups.MiniAreaLayouts[MiniAreaIds.Claude].Collapsed, "legacy Claude collapse migrates to its area");
        Equal(true, collapsedGroups.MiniAreaLayouts[MiniAreaIds.Codex].Collapsed, "legacy Codex collapse migrates to its area");
        Equal(false, collapsedGroups.MiniProviderAreaCollapsed, "legacy global collapse flag is cleared after migration");
        Equal(0, collapsedGroups.CollapsedMiniGroups.Length, "legacy per-card keys are removed after migration");

        var legacyAiGatewayCollapse = new AppSettings { AiGatewayMiniCollapsed = true };
        legacyAiGatewayCollapse.Normalize();
        Equal(true, legacyAiGatewayCollapse.MiniAreaLayouts[MiniAreaIds.AiGateway].Collapsed, "legacy AI Gateway collapse migrates to its area");
        Equal(false, legacyAiGatewayCollapse.AiGatewayMiniCollapsed, "legacy AI Gateway flag is cleared after migration");

        var legacyGlobalCollapse = new AppSettings { MiniProviderAreaCollapsed = true };
        legacyGlobalCollapse.Normalize();
        Equal(true, legacyGlobalCollapse.MiniAreaLayouts[MiniAreaIds.Claude].Collapsed, "legacy global collapse seeds Claude");
        Equal(true, legacyGlobalCollapse.MiniAreaLayouts[MiniAreaIds.Codex].Collapsed, "legacy global collapse seeds Codex");
        Equal(true, legacyGlobalCollapse.MiniAreaLayouts[MiniAreaIds.AiGateway].Collapsed, "legacy global collapse seeds AI Gateway");

        var systemAreaLayout = new AppSettings
        {
            MiniAreaLayouts = new(StringComparer.Ordinal)
            {
                [MiniAreaIds.SystemMetrics] = new(true, 120),
            },
        };
        systemAreaLayout.Normalize();
        Equal(true, systemAreaLayout.MiniAreaLayouts[MiniAreaIds.SystemMetrics].Collapsed, "system collapse survives settings normalization");
        Equal(120, systemAreaLayout.MiniAreaLayouts[MiniAreaIds.SystemMetrics].Width, "system width survives settings normalization");

        var miniAreaOrder = new AppSettings
        {
            MiniAreaOrder = [" zgstokenbar.provider.codex ", "zgstokenbar.provider.codex", "invalid..id", "plugin.future"],
        };
        miniAreaOrder.Normalize();
        Equal(
            true,
            miniAreaOrder.MiniAreaOrder.SequenceEqual([MiniAreaIds.Codex, "plugin.future"], StringComparer.Ordinal),
            "Mini area order keeps valid future modules and removes duplicates");
    }

    static void TestLegacyCodexDisplayModeKeyIgnored()
    {
        // Round 19 removed the account/pool display mode; an old settings.json must still load cleanly
        // and the retired key disappears on the next save.
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-legacy-codex-mode-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var store = new AppSettingsStore(directory);
            File.WriteAllText(store.SettingsPath, """
                { "schemaVersion": 2, "codexMiniDisplayMode": "pool", "locale": "en", "refreshMinutes": 7 }
                """);
            var loaded = store.Load();
            Equal("en", loaded.Locale, "a legacy display-mode key does not break settings load");
            Equal(7, loaded.RefreshMinutes, "settings beside the legacy key are preserved");
            store.Save(loaded);
            using var document = JsonDocument.Parse(File.ReadAllBytes(store.SettingsPath));
            Equal(false, document.RootElement.TryGetProperty("codexMiniDisplayMode", out _), "the retired key is dropped on save");
        }
        finally
        {
            Directory.Delete(directory, recursive: true);
        }
    }

    static void TestRefreshScheduler()
    {
        var now = new DateTime(2026, 11, 12, 6, 0, 0, DateTimeKind.Utc);
        using var scheduler = new RefreshScheduler(() => now);
        var quotaRuns = 0;
        var routerRuns = 0;
        var routerOk = false;
        scheduler.Add("quota", () => TimeSpan.FromMinutes(5), () => { quotaRuns++; return Task.FromResult(true); });
        scheduler.Add("router", () => TimeSpan.FromSeconds(2), () => { routerRuns++; return Task.FromResult(routerOk); },
            maxBackoff: TimeSpan.FromSeconds(16));
        scheduler.RunDue();
        Equal(0, quotaRuns + routerRuns, "nothing runs before its first interval");
        now = now.AddSeconds(2);
        scheduler.RunDue();
        Equal(1, routerRuns, "the router runs on its own 2 s interval");
        Equal(0, quotaRuns, "the quota source keeps its own 5 min interval");
        Equal(now.AddSeconds(4), scheduler.DueTimes["router"], "a failed read backs off to 4 s");
        now = now.AddSeconds(4);
        scheduler.RunDue();
        Equal(now.AddSeconds(8), scheduler.DueTimes["router"], "backoff doubles");
        now = now.AddSeconds(8); scheduler.RunDue();
        now = now.AddSeconds(16); scheduler.RunDue();
        Equal(now.AddSeconds(16), scheduler.DueTimes["router"], "backoff is capped at 16 s");
        routerOk = true;
        now = now.AddSeconds(16); scheduler.RunDue();
        Equal(0, scheduler.Failures("router"), "success resets the backoff");
        Equal(now.AddSeconds(2), scheduler.DueTimes["router"], "after success the router is back to 2 s");
        now = now.AddMinutes(5);
        scheduler.RunDue();
        Equal(1, quotaRuns, "the quota source runs once per interval");
        scheduler.Reschedule("quota");
        Equal(now.AddMinutes(5), scheduler.DueTimes["quota"], "rescheduling restarts the countdown");
        scheduler.Remove("router");
        Equal(false, scheduler.DueTimes.ContainsKey("router"), "a removed source no longer runs");
        var slow = new TaskCompletionSource<bool>();
        var slowRuns = 0;
        scheduler.Add("slow", () => TimeSpan.FromSeconds(1), () => { slowRuns++; return slow.Task; });
        now = now.AddSeconds(1); scheduler.RunDue();
        now = now.AddSeconds(1); scheduler.RunDue();
        Equal(1, slowRuns, "a run still in flight is not started twice");
        slow.SetResult(true);
    }

    static void TestWindowsStartupRegistrationPolicy()
    {
        const string executablePath = @"C:\Program Files\ZGSTokenBar\ZGSTokenBar.exe";
        Equal<string?>(
            null,
            StartupManager.BuildCommand(executablePath, openAtLogin: false),
            "disabled startup removes the Run command");
        Equal(
            $"\"{executablePath}\"",
            StartupManager.BuildCommand(executablePath, openAtLogin: true),
            "ordinary startup launches the quoted executable directly");
        Equal(
            StartupRegistrationAction.None,
            StartupManager.RequiredAction(null, null),
            "missing disabled startup remains untouched");
        Equal(
            StartupRegistrationAction.None,
            StartupManager.RequiredAction($"\"{executablePath}\"", $"\"{executablePath}\""),
            "matching startup command is not rewritten");
        Equal(
            StartupRegistrationAction.Set,
            StartupManager.RequiredAction(
                "\"C:\\Old\\ZGSTokenBar.exe\"",
                $"\"{executablePath}\""),
            "an upgraded executable path replaces the startup command");
        Equal(
            StartupRegistrationAction.Delete,
            StartupManager.RequiredAction($"\"{executablePath}\"", null),
            "disabling startup removes an existing command");

        var directory = Path.Combine(Path.GetTempPath(), $"zgs-retired-watchdog-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            File.WriteAllText(
                Path.Combine(directory, "settings.json"),
                """
                {
                  "schemaVersion": 3,
                  "openAtLogin": false,
                  "keepRunning": true,
                  "refreshMinutes": 10
                }
                """);
            var migrated = new AppSettingsStore(directory).Load();
            Equal(false, migrated.OpenAtLogin, "retired keepRunning does not enable login startup");
            Equal(10, migrated.RefreshMinutes, "other settings survive the retired field");
        }
        finally
        {
            Directory.Delete(directory, recursive: true);
        }
    }

    static void TestHostJobLifetimeIsolationPolicy()
    {
        var terminatingJob = HostJobLifetimeIsolation.KillOnJobClose;
        Equal(
            true,
            HostJobLifetimeIsolation.ShouldRelaunch(false, false, true, terminatingJob),
            "a normal app detaches from a terminating host job");
        Equal(
            false,
            HostJobLifetimeIsolation.ShouldRelaunch(true, false, true, terminatingJob),
            "an isolated data root remains owned by its launcher");
        Equal(
            false,
            HostJobLifetimeIsolation.ShouldRelaunch(false, true, true, terminatingJob),
            "a completed shell-parent attempt cannot relaunch recursively");
        Equal(
            false,
            HostJobLifetimeIsolation.ShouldRelaunch(false, false, false, terminatingJob),
            "a process outside a job starts directly");
        Equal(
            true,
            HostJobLifetimeIsolation.ShouldRelaunch(false, false, true, 0),
            "a nearest job without kill limits cannot prove its outer jobs are safe");
        Equal(
            "\"C:\\Program Files\\ZGS\\ZGSTokenBar.exe\" \"--settings\" \"value with spaces\" \"quoted\\\"value\" \"trailing\\\\\"",
            HostJobLifetimeIsolation.BuildCommandLine(
                @"C:\Program Files\ZGS\ZGSTokenBar.exe",
                ["--settings", "value with spaces", "quoted\"value", @"trailing\"]),
            "the shell-parent child receives Windows-safe executable and argument quoting");
        Equal(
            "\"C:\\Windows\\System32\\cmd.exe\" /d /s /v:off /c \"\"C:\\Program Files\\ZGS\\ZGSTokenBar.exe\" \"--settings\"\"",
            HostJobLifetimeIsolation.BuildBrokerCommandLine(
                @"C:\Windows\System32\cmd.exe",
                "\"C:\\Program Files\\ZGS\\ZGSTokenBar.exe\" \"--settings\""),
            "the hidden desktop-shell broker executes one complete application command");
        Equal(
            true,
            ZGSTokenBar.App.Program.RelaunchArguments(["--settings", "ignored", "settings"])
                .SequenceEqual(["--settings", "settings"]),
            "the production broker forwards only supported default-root arguments");

        var currentJobReadable = HostJobLifetimeIsolation.TryReadCurrentJob(
            out var currentIsInJob,
            out var currentFlags);
        using var currentProcess = Process.GetCurrentProcess();
        var desktopShellAvailable = Process.GetProcessesByName("explorer")
            .Any(process =>
            {
                using (process)
                {
                    try { return process.SessionId == currentProcess.SessionId; }
                    catch (InvalidOperationException) { return false; }
                }
            });
        if (!currentJobReadable
            || !currentIsInJob
            || (currentFlags & HostJobLifetimeIsolation.KillOnJobClose) == 0
            || !desktopShellAvailable)
        {
            return;
        }

        var probePath = Path.Combine(
            Path.GetTempPath(),
            $"zgstokenbar-job-lifetime-{Guid.NewGuid():N}.txt");
        try
        {
            using var probe = Process.Start(new ProcessStartInfo(
                Environment.ProcessPath!,
                $"--host-job-lifetime-probe \"{probePath}\"")
            {
                UseShellExecute = false,
            }) ?? throw new InvalidOperationException("Could not start the host-job lifetime probe.");
            Equal(
                true,
                SpinWait.SpinUntil(() => File.Exists(probePath), TimeSpan.FromSeconds(10)),
                "the detached probe completes through the current host job chain");
            // The file appears before the probe has finished writing/closing it: read once it is complete.
            var fields = Array.Empty<string>();
            SpinWait.SpinUntil(() =>
            {
                try { fields = File.ReadAllText(probePath).Split('|'); return fields.Length == 3; }
                catch (IOException) { return false; }
            }, TimeSpan.FromSeconds(10));
            Equal(3, fields.Length, "the detached probe reports a complete job state");
            Equal(true, bool.Parse(fields[0]), "the detached probe can query its final job state");
            var finalIsInJob = bool.Parse(fields[1]);
            var finalFlags = uint.Parse(fields[2], CultureInfo.InvariantCulture);
            Equal(
                false,
                finalIsInJob,
                "the desktop-shell child inherits no Codex host job");
            Equal(0u, finalFlags, "an out-of-job child reports no inherited job limits");
        }
        finally
        {
            if (File.Exists(probePath)) File.Delete(probePath);
        }
    }

    static void TestSettingsDataDirectoryOverride()
    {
        var variable = AppSettingsStore.DataDirectoryEnvironmentVariable;
        var previous = Environment.GetEnvironmentVariable(variable);
        var configured = Path.Combine(Path.GetTempPath(), $"zgs-settings-env-{Guid.NewGuid():N}");
        var explicitDirectory = Path.Combine(Path.GetTempPath(), $"zgs-settings-explicit-{Guid.NewGuid():N}");
        try
        {
            Environment.SetEnvironmentVariable(variable, configured);
            Equal(configured, new AppSettingsStore().DataDirectory, "environment selects the data directory");
            Equal(
                configured,
                ZGSTokenBar.App.Program.ResolveDataDirectoryOverride(["--settings"]),
                "environment data roots are explicit application isolation overrides");
            Equal(
                explicitDirectory,
                new AppSettingsStore(explicitDirectory).DataDirectory,
                "explicit data directory wins over the environment");
            Equal(
                explicitDirectory,
                ZGSTokenBar.App.Program.ResolveDataDirectoryOverride(
                    ["--data-directory", explicitDirectory]),
                "explicit application roots win over the environment override");
            Equal(
                explicitDirectory,
                ZGSTokenBar.App.Program.ResolveDataDirectoryArgument(
                    ["--settings", "--data-directory", explicitDirectory]),
                "application launch accepts an explicit fully-qualified data directory");
            Equal(
                null,
                ZGSTokenBar.App.Program.ResolveDataDirectoryArgument(["--settings"]),
                "application launch keeps the normal data-directory resolution by default");
            Throws<ArgumentException>(
                () => ZGSTokenBar.App.Program.ResolveDataDirectoryArgument(
                    ["--data-directory", "relative"]),
                "application launch rejects a relative data directory");
            Environment.SetEnvironmentVariable(variable, "relative");
            Equal(
                null,
                ZGSTokenBar.App.Program.ResolveDataDirectoryOverride(["--settings"]),
                "relative environment roots cannot disable normal process supervision");
        }
        finally
        {
            Environment.SetEnvironmentVariable(variable, previous);
        }
    }

    static void TestReleaseUpdateDiscovery()
    {
        static JsonDocument Release(string tag, string page, bool includePackage = true, bool includeChecksums = true)
        {
            var version = tag.TrimStart('v', 'V');
            var assets = new List<object>();
            if (includePackage)
            {
                assets.Add(new
                {
                    name = $"ZGSTokenBar-Portable-v{version}.zip",
                    browser_download_url = $"https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/download/{tag}/ZGSTokenBar-Portable-v{version}.zip",
                });
            }
            if (includeChecksums)
            {
                assets.Add(new
                {
                    name = $"ZGSTokenBar-v{version}-SHA256.txt",
                    browser_download_url = $"https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/download/{tag}/ZGSTokenBar-v{version}-SHA256.txt",
                });
            }
            return JsonDocument.Parse(JsonSerializer.Serialize(new { tag_name = tag, html_url = page, assets }));
        }

        using (var document = Release(
            "v3.0.1",
            "https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/tag/v3.0.1"))
        {
            var update = ReleaseUpdateChecker.Parse(document.RootElement, new Version(3, 0, 0));
            Equal(new Version(3, 0, 1), update?.Version, "newer complete release is discovered");
            Equal("github.com", update?.PageUri.Host, "release page stays on GitHub");
        }
        using (var document = Release(
            "v3.0.0",
            "https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/tag/v3.0.0"))
        {
            Equal<ReleaseUpdateInfo?>(
                null,
                ReleaseUpdateChecker.Parse(document.RootElement, new Version(3, 0, 0)),
                "current release does not notify");
        }
        using (var document = Release(
            "v3.0.1",
            "https://github.com/ZeroGameStudio-CN/ZGSTokenBar/releases/tag/v3.0.1",
            includeChecksums: false))
        {
            Equal<ReleaseUpdateInfo?>(
                null,
                ReleaseUpdateChecker.Parse(document.RootElement, new Version(3, 0, 0)),
                "release without checksums fails closed");
        }

        var untrustedRejected = false;
        try
        {
            using var document = Release("v3.0.1", "https://example.com/releases/tag/v3.0.1");
            ReleaseUpdateChecker.Parse(document.RootElement, new Version(3, 0, 0));
        }
        catch (JsonException)
        {
            untrustedRejected = true;
        }
        Equal(true, untrustedRejected, "untrusted release page is rejected");
        Equal(false, ReleaseUpdateChecker.TryParseTag("3.0.1", out _), "version tag requires v prefix");
        Equal(false, ReleaseUpdateChecker.TryParseTag("v3.0.1-beta", out _), "prerelease tag is rejected");

        var handler = new RecordingHandler(request =>
        {
            Equal("api.github.com", request.RequestUri?.Host, "update check uses GitHub API");
            Equal(true, request.Headers.UserAgent.Any(), "update check identifies the product");
            return new HttpResponseMessage(HttpStatusCode.NotFound);
        });
        using var checker = new ReleaseUpdateChecker(new HttpClient(handler));
        Equal<ReleaseUpdateInfo?>(
            null,
            checker.CheckAsync(new Version(3, 0, 0), CancellationToken.None).GetAwaiter().GetResult(),
            "missing latest release is a normal no-update result");
    }

    static void TestPositionPersistence()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"ztb-position-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var topology = DisplayTopology.CreateSnapshot(
                "console",
                [new DisplayTopologySource(
                    @"\\.\DISPLAY2",
                    "path:monitor-b",
                    true,
                    new Rectangle(0, 0, 1920, 1080),
                    new Rectangle(0, 0, 1920, 1032))]);
            var monitorKey = topology.Primary.MonitorKey;
            var store = new AppSettingsStore(directory);
            store.Save(new AppSettings
            {
                TaskbarDocked = false,
                WindowX = 281,
                WindowY = 173,
                TaskbarPosition = .42,
                TaskbarMonitor = @"\\.\DISPLAY2",
                TaskbarPositions = new Dictionary<string, double>
                {
                    [@"\\.\DISPLAY1"] = .18,
                    [@"\\.\DISPLAY2"] = .42,
                },
                PlacementMigrationSeed = new PlacementMigrationSeed
                {
                    TaskbarDocked = true,
                    TaskbarMonitor = @"\\.\DISPLAY2",
                    TaskbarPosition = .42,
                    TaskbarPositions = new Dictionary<string, double>
                    {
                        [@"\\.\DISPLAY2"] = .42,
                    },
                },
                PlacementProfiles = new Dictionary<string, WindowPlacementProfile>
                {
                    [topology.Key] = new()
                    {
                        IsDocked = true,
                        DockedMonitorKey = monitorKey,
                        TaskbarPositions = new Dictionary<string, double> { [monitorKey] = .42 },
                        FloatingMonitorKey = monitorKey,
                        FloatingX = .2,
                        FloatingY = .3,
                    },
                },
            });

            var restarted = store.Load();
            Equal(false, restarted.TaskbarDocked, "floating mode persists");
            Equal(281, restarted.WindowX, "floating window X persists");
            Equal(173, restarted.WindowY, "floating window Y persists");
            Equal(.42, restarted.TaskbarPosition, "taskbar fallback position persists");
            Equal(@"\\.\DISPLAY2", restarted.TaskbarMonitor, "selected taskbar monitor persists");
            Equal(.18, restarted.TaskbarPositions[@"\\.\DISPLAY1"], "primary monitor position persists");
            Equal(.42, restarted.TaskbarPositions[@"\\.\DISPLAY2"], "secondary monitor position persists");
            Equal(@"\\.\DISPLAY2", restarted.PlacementMigrationSeed?.TaskbarMonitor, "placement migration seed persists");
            Equal(.42, restarted.PlacementProfiles[topology.Key].TaskbarPositions[monitorKey], "topology profile persists");

            var invalidTopology = DisplayTopology.CreateSnapshot(
                "rdp",
                [new DisplayTopologySource(
                    @"\\.\DISPLAY1",
                    "gdi:remote",
                    true,
                    new Rectangle(0, 0, 1280, 720),
                    new Rectangle(0, 0, 1280, 680))]);
            var profiles = new JsonObject
            {
                [topology.Key] = JsonSerializer.SerializeToNode(restarted.PlacementProfiles[topology.Key]),
                [invalidTopology.Key] = new JsonObject { ["floatingX"] = "damaged" },
            };
            File.WriteAllText(store.SettingsPath, new JsonObject
            {
                ["locale"] = "en",
                ["placementSchemaVersion"] = 1,
                ["placementProfiles"] = profiles,
            }.ToJsonString());
            var tolerant = store.Load();
            Equal(1, tolerant.PlacementProfiles.Count, "one damaged profile is isolated");
            Equal(true, tolerant.PlacementProfiles.ContainsKey(topology.Key), "valid profile survives damaged sibling");
        }
        finally
        {
            if (Directory.Exists(directory)) Directory.Delete(directory, true);
        }
    }

    static void TestDisplayTopologyIdentity()
    {
        DisplayTopologySource[] localSources =
        [
            new(@"\\.\DISPLAY1", "path:monitor-a", false, new Rectangle(-1920, 0, 1920, 1080), new Rectangle(-1920, 0, 1920, 1032)),
            new(@"\\.\DISPLAY2", "path:monitor-b", true, new Rectangle(0, 0, 1920, 1080), new Rectangle(0, 0, 1920, 1032)),
            new(@"\\.\DISPLAY3", "path:monitor-c", false, new Rectangle(1920, 0, 1707, 960), new Rectangle(1920, 0, 1707, 912)),
        ];
        var local = DisplayTopology.CreateSnapshot("console", localSources);
        var reordered = DisplayTopology.CreateSnapshot(
            "console",
            [
                new(@"\\.\DISPLAY9", "path:monitor-c", true, new Rectangle(0, -2160, 3840, 2160), new Rectangle(0, -2160, 3840, 2100)),
                new(@"\\.\DISPLAY8", "path:monitor-a", false, new Rectangle(-2560, 0, 2560, 1440), new Rectangle(-2560, 0, 2560, 1400)),
                new(@"\\.\DISPLAY7", "path:monitor-b", false, new Rectangle(0, 0, 2560, 1440), new Rectangle(0, 0, 2500, 1440)),
            ]);
        Equal(local.Key, reordered.Key, "topology key ignores GDI numbering, order, geometry, resolution, primary, and work area");
        Equal(false, string.Equals(local.IdentitySignature, reordered.IdentitySignature, StringComparison.Ordinal), "settle signature retains GDI mapping changes");

        var resized = DisplayTopology.CreateSnapshot("console", localSources.Select(source => source with
        {
            Bounds = new Rectangle(source.Bounds.Location, new Size(1280, 720)),
        }));
        Equal(local.Key, resized.Key, "resolution changes retain the saved placement profile");
        Equal(false, local.IdentitySignature == resized.IdentitySignature, "resolution changes must settle before placement is activated");
        var workAreaChanged = DisplayTopology.CreateSnapshot("console", localSources.Select(source => source with
        {
            WorkingArea = Rectangle.Inflate(source.WorkingArea, 0, -12),
        }));
        Equal(local.Key, workAreaChanged.Key, "taskbar geometry changes retain the saved profile");
        Equal(false, local.IdentitySignature == workAreaChanged.IdentitySignature, "taskbar geometry participates in settling");

        var remote = DisplayTopology.CreateSnapshot("rdp", localSources);
        Equal(false, string.Equals(local.Key, remote.Key, StringComparison.Ordinal), "console and RDP topologies are isolated");
        var single = DisplayTopology.CreateSnapshot("console", [localSources[1]]);
        Equal(false, string.Equals(local.Key, single.Key, StringComparison.Ordinal), "single and multi display topologies are isolated");
        var clone = DisplayTopology.CreateSnapshot(
            "console",
            [new DisplayTopologySource(
                @"\\.\DISPLAY1",
                "path:monitor-a\0path:monitor-b",
                true,
                new Rectangle(0, 0, 1920, 1080),
                new Rectangle(0, 0, 1920, 1032))]);
        Equal(false, string.Equals(local.Key, clone.Key, StringComparison.Ordinal), "clone and extended desktop views are isolated");
        Equal(true, PlacementKey.IsTopology(local.Key), "topology key uses the persisted v1 hash format");
        Equal(true, local.Screens.All(screen => PlacementKey.IsMonitor(screen.MonitorKey)), "monitor keys use the persisted v1 hash format");
    }

    static void TestTopologyPlacementIsolation()
    {
        var local = DisplayTopology.CreateSnapshot(
            "console",
            [
                new(@"\\.\DISPLAY1", "path:monitor-a", true, new Rectangle(0, 0, 1920, 1080), new Rectangle(0, 0, 1920, 1032)),
                new(@"\\.\DISPLAY2", "path:monitor-b", false, new Rectangle(1920, 0, 1920, 1080), new Rectangle(1920, 0, 1920, 1032)),
            ]);
        var remote = DisplayTopology.CreateSnapshot(
            "rdp",
            [new(@"\\.\DISPLAY1", "gdi:remote-primary", true, new Rectangle(0, 0, 1280, 720), new Rectangle(0, 0, 1280, 680))]);
        var localSingle = DisplayTopology.CreateSnapshot(
            "console",
            [new(@"\\.\DISPLAY2", "path:monitor-b", true, new Rectangle(0, 0, 1920, 1080), new Rectangle(0, 0, 1920, 1032))]);
        var localB = local.FindByGdiName(@"\\.\DISPLAY2")!;
        var localA = local.FindByGdiName(@"\\.\DISPLAY1")!;
        var settings = new AppSettings
        {
            PlacementProfiles = new Dictionary<string, WindowPlacementProfile>
            {
                [local.Key] = new()
                {
                    IsDocked = true,
                    DockedMonitorKey = localB.MonitorKey,
                    TaskbarPositions = new Dictionary<string, double>
                    {
                        [localA.MonitorKey] = .12,
                        [localB.MonitorKey] = .04,
                    },
                    FloatingMonitorKey = localB.MonitorKey,
                    FloatingX = .2,
                    FloatingY = .3,
                },
            },
        };
        var coordinator = new WindowPlacementCoordinator(settings);
        var localActivation = coordinator.Activate(local, new Size(400, 40));
        Equal(localB.MonitorKey, localActivation.Profile.DockedMonitorKey, "local multi display restores its desired monitor");
        Equal(.12, coordinator.PositionForResolvedMonitor(local, localActivation.Profile, @"\\.\DISPLAY1", .04), "fallback uses resolved monitor position");
        Equal(localB.MonitorKey, coordinator.ActiveProfile?.DockedMonitorKey, "resolved fallback does not mutate desired monitor");
        Equal(.04, coordinator.ActiveProfile!.TaskbarPositions[localB.MonitorKey], "resolved fallback does not mutate desired position");

        var remoteActivation = coordinator.Activate(remote, new Size(400, 40));
        Equal<WindowPlacementCommit?>(null, remoteActivation.MigrationCommit, "new remote topology projection is not persisted automatically");
        var remoteCommit = coordinator.CommitDocked(@"\\.\DISPLAY1", .77, new Size(400, 40));
        Equal(true, remoteCommit is not null, "remote placement commit is accepted");

        var restoredLocal = coordinator.Activate(local, new Size(400, 40));
        Equal(localB.MonitorKey, restoredLocal.Profile.DockedMonitorKey, "returning local topology restores monitor B");
        Equal(.04, restoredLocal.Profile.TaskbarPositions[localB.MonitorKey], "returning local topology restores 0.04");

        _ = coordinator.Activate(localSingle, new Size(400, 40));
        _ = coordinator.CommitDocked(@"\\.\DISPLAY2", .33, new Size(400, 40));
        Equal(.04, coordinator.Activate(local, new Size(400, 40)).Profile.TaskbarPositions[localB.MonitorKey], "local single profile does not overwrite local multi profile");
        Equal(.77, coordinator.Activate(remote, new Size(400, 40)).Profile.TaskbarPositions[remote.Primary.MonitorKey], "remote profile restores independently");
        Equal(.33, coordinator.Activate(localSingle, new Size(400, 40)).Profile.TaskbarPositions[localSingle.Primary.MonitorKey], "local single profile restores independently");

        _ = coordinator.Activate(local, new Size(400, 40));
        var floatingCommit = coordinator.CommitFloating(new Rectangle(2300, 500, 400, 40));
        Equal(true, floatingCommit?.Profile.IsDocked == false, "floating commit changes only the active mode");
        Equal(.04, floatingCommit!.Profile.TaskbarPositions[localB.MonitorKey], "floating commit retains the last docked position");
        var floatingX = floatingCommit.Profile.FloatingX;
        var floatingY = floatingCommit.Profile.FloatingY;
        var dockedAgain = coordinator.CommitDocked(@"\\.\DISPLAY2", .09, new Size(400, 40));
        Equal(true, dockedAgain?.Profile.IsDocked == true, "docked commit restores docked mode");
        Equal(floatingX, dockedAgain!.Profile.FloatingX, "docked commit retains the last floating X");
        Equal(floatingY, dockedAgain.Profile.FloatingY, "docked commit retains the last floating Y");
    }

    static void TestTopologyPlacementMigration()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"ztb-topology-migration-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var store = new AppSettingsStore(directory);
            File.WriteAllText(
                store.SettingsPath,
                """{"taskbarDocked":true,"taskbarMonitor":"\\\\.\\DISPLAY2","taskbarPosition":0.04,"taskbarPositions":{"\\\\.\\DISPLAY2":0.04,"\\\\.\\DISPLAY3":0.23},"windowX":154,"windowY":152}""");
            var settings = store.Load();
            Equal(@"\\.\DISPLAY2", settings.PlacementMigrationSeed?.TaskbarMonitor, "legacy target is frozen before mirrors can change");

            settings.TaskbarMonitor = @"\\.\DISPLAY1";
            settings.TaskbarPosition = .77;
            store.Save(settings);
            var mirrored = store.Load();
            Equal(@"\\.\DISPLAY2", mirrored.PlacementMigrationSeed?.TaskbarMonitor, "migration seed stays immutable after legacy mirror changes");

            var remote = DisplayTopology.CreateSnapshot(
                "rdp",
                [new(@"\\.\DISPLAY1", "gdi:remote", true, new Rectangle(0, 0, 1280, 720), new Rectangle(0, 0, 1280, 680))]);
            var local = DisplayTopology.CreateSnapshot(
                "console",
                [
                    new(@"\\.\DISPLAY1", "path:monitor-a", false, new Rectangle(-1920, 0, 1920, 1080), new Rectangle(-1920, 0, 1920, 1032)),
                    new(@"\\.\DISPLAY2", "path:monitor-b", true, new Rectangle(0, 0, 1920, 1080), new Rectangle(0, 0, 1920, 1032)),
                    new(@"\\.\DISPLAY3", "path:monitor-c", false, new Rectangle(1920, 0, 1707, 960), new Rectangle(1920, 0, 1707, 912)),
                ]);
            var coordinator = new WindowPlacementCoordinator(mirrored);
            var remoteActivation = coordinator.Activate(remote, new Size(400, 40));
            Equal<WindowPlacementCommit?>(null, remoteActivation.MigrationCommit, "missing legacy DISPLAY2 is not impersonated by RDP primary");
            _ = coordinator.CommitDocked(@"\\.\DISPLAY1", .77, new Size(400, 40));

            var localActivation = coordinator.Activate(local, new Size(400, 40));
            Equal(true, localActivation.MigrationCommit?.IsMigration == true, "local topology migrates later from immutable seed");
            var display2 = local.FindByGdiName(@"\\.\DISPLAY2")!;
            var display3 = local.FindByGdiName(@"\\.\DISPLAY3")!;
            Equal(display2.MonitorKey, localActivation.Profile.DockedMonitorKey, "legacy DISPLAY2 maps exactly");
            Equal(.04, localActivation.Profile.TaskbarPositions[display2.MonitorKey], "legacy DISPLAY2 position migrates");
            Equal(.23, localActivation.Profile.TaskbarPositions[display3.MonitorKey], "legacy DISPLAY3 position migrates");
            Equal(.77, coordinator.Activate(remote, new Size(400, 40)).Profile.TaskbarPositions[remote.Primary.MonitorKey], "RDP commit survives later local migration");
        }
        finally
        {
            if (Directory.Exists(directory)) Directory.Delete(directory, true);
        }
    }

    static void TestFloatingPlacementNormalization()
    {
        var cases = new[]
        {
            (Area: new Rectangle(-1920, 0, 1920, 1032), Window: new Size(400, 40), Location: new Point(-1700, 600)),
            (Area: new Rectangle(0, 0, 1280, 680), Window: new Size(520, 60), Location: new Point(700, 510)),
            (Area: new Rectangle(200, 100, 300, 200), Window: new Size(500, 300), Location: new Point(-100, -100)),
        };
        foreach (var item in cases)
        {
            var normalized = WindowPlacementCoordinator.NormalizeFloatingLocation(item.Area, item.Window, item.Location);
            var restored = WindowPlacementCoordinator.RestoreFloatingLocation(item.Area, item.Window, normalized.X, normalized.Y);
            var expectedX = Math.Clamp(item.Location.X, item.Area.Left, Math.Max(item.Area.Left, item.Area.Right - item.Window.Width));
            var expectedY = Math.Clamp(item.Location.Y, item.Area.Top, Math.Max(item.Area.Top, item.Area.Bottom - item.Window.Height));
            Equal(true, Math.Abs(expectedX - restored.X) <= 1, "floating X round-trip stays within one pixel");
            Equal(true, Math.Abs(expectedY - restored.Y) <= 1, "floating Y round-trip stays within one pixel");
            Equal(true, normalized.X is >= 0 and <= 1 && normalized.Y is >= 0 and <= 1, "floating ratios stay normalized");
        }

        Equal(
            new Point(200, 100),
            WindowPlacementCoordinator.RestoreFloatingLocation(
                new Rectangle(200, 100, 300, 200),
                new Size(500, 300),
                1,
                1),
            "oversized floating Mini anchors at working-area origin");
    }

    static void TestSettingsLocaleMigration()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-locale-{Guid.NewGuid():N}");
        var legacyDirectory = Path.Combine(Path.GetTempPath(), $"wmt-legacy-locale-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        Directory.CreateDirectory(legacyDirectory);
        var legacyPath = Path.Combine(legacyDirectory, "config.json");
        try
        {
            var store = new AppSettingsStore(directory, legacyPath);
            Equal("zh-CN", store.Load().Locale, "new install defaults to Chinese");

            File.WriteAllText(store.SettingsPath, """{"refreshMinutes":5}""");
            var prePalette = store.Load();
            Equal("en", prePalette.Locale, "pre-localization native settings stay English");
            Equal("midnight", prePalette.BackgroundPalette, "existing settings inherit the original background");

            File.Delete(store.SettingsPath);
            File.WriteAllText(legacyPath, """{"locale":"en","enabledProviders":["codex"]}""");
            var importedEnglish = store.Load();
            Equal("en", importedEnglish.Locale, "Electron English locale imported");
            Equal("codex", importedEnglish.EnabledProviders.Single(), "Electron settings imported");

            File.WriteAllText(legacyPath, """{"locale":"zh-CN"}""");
            Equal("zh-CN", store.Load().Locale, "Electron Chinese locale imported");

            File.WriteAllText(legacyPath, """{"locale":"future-locale"}""");
            Equal("zh-CN", store.Load().Locale, "invalid imported locale normalizes safely");

            var persisted = new AppSettings { Locale = "en", BackgroundPalette = "plum" };
            store.Save(persisted);
            var reloaded = store.Load();
            Equal("en", reloaded.Locale, "native locale persists independently");
            Equal("plum", reloaded.BackgroundPalette, "background palette persists across restart");
        }
        finally
        {
            Directory.Delete(directory, true);
            Directory.Delete(legacyDirectory, true);
        }
    }

    static void TestSettingsTaskbarLayoutMigration()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"ztb-taskbar-layout-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var store = new AppSettingsStore(directory);
            File.WriteAllText(
                store.SettingsPath,
                """{"useTaskbarRings":false,"windowX":240,"windowY":160}""");
            var floating = store.Load();
            Equal(false, floating.TaskbarDocked, "legacy floating bar remains floating");
            Equal(240, floating.WindowX, "legacy floating X position remains available");
            Equal(160, floating.WindowY, "legacy floating Y position remains available");

            File.WriteAllText(store.SettingsPath, """{"useTaskbarRings":true}""");
            Equal(true, store.Load().TaskbarDocked, "legacy taskbar Mini remains docked");

            File.WriteAllText(
                store.SettingsPath,
                """{"useTaskbarRings":true,"taskbarDocked":false}""");
            Equal(false, store.Load().TaskbarDocked, "explicit docking state overrides the legacy mode");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestAtomicCredentialWrites()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-atomic-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var path = Path.Combine(directory, "auth.json");
            File.WriteAllText(path, "old");
            Equal(false, CredentialSupport.AtomicWrite(path, "stale", "different"), "stale credential write rejected");
            Equal("old", File.ReadAllText(path), "stale credential write preserves winner");
            Equal(true, CredentialSupport.AtomicWrite(path, "new", "old"), "matching credential write succeeds");
            Equal("new", File.ReadAllText(path), "credential replacement contents");

            File.WriteAllText(path, "race");
            using var start = new ManualResetEventSlim(false);
            var first = Task.Run(() => { start.Wait(); return CredentialSupport.AtomicWrite(path, "first", "race"); });
            var second = Task.Run(() => { start.Wait(); return CredentialSupport.AtomicWrite(path, "second", "race"); });
            start.Set();
            Task.WaitAll(first, second);
            Equal(1, new[] { first.Result, second.Result }.Count(result => result), "one concurrent credential writer wins");
            Equal(true, File.ReadAllText(path) is "first" or "second", "concurrent winner remains intact");
            Equal(0, Directory.GetFiles(directory, "*.tmp").Length, "credential temporary files cleaned");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestRetiredDelegationIntegration()
    {
        const string legacyArea = "zgstokenbar.codex.economy";
        var settings = JsonSerializer.Deserialize<AppSettings>("""
            {"EnableCodexEconomyBar":true,"EnableRadar":false,
             "MiniAreaOrder":["zgstokenbar.codex.economy","zgstokenbar.provider.codex"],
             "MiniAreaLayouts":{"zgstokenbar.codex.economy":{"Collapsed":false,"Width":180}}}
            """)!;
        settings.Normalize();
        using var form = new BarForm(
            settings, FourCodexPoolSnapshot(DateTimeOffset.Parse("2026-09-09T08:00:00Z")),
            renderOnly: true, renderDpi: 96);
        form.CreateControl();
        using var bitmap = new Bitmap(form.ClientSize.Width, form.ClientSize.Height);
        form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
        Equal(false, form.GetMiniAreaStates().Any(area => area.AreaId == legacyArea), "legacy settings cannot restore the retired assistant area");
        Equal(false, form.SetMiniAreaFromCommand(legacyArea, false, 180), "retired area cannot be controlled by CLI transport");
        Equal(false, JsonSerializer.Serialize(settings).Contains("EnableCodexEconomyBar", StringComparison.Ordinal), "retired preference is no longer a maintained setting");
        Equal(null, typeof(AppSettings).Assembly.GetType("ZGSTokenBar.Core.CodexEconomyRouter"), "no skill discovery or config inspector remains in Core");
        Equal(false, typeof(AppSettings).Assembly.GetManifestResourceNames().Any(name => name.Contains("sol-luna-delegation", StringComparison.Ordinal)), "TokenBar contains no delegation skill payload");
    }

    static void TestSettingsCorruptionRecovery()
    {
        var directory = Path.Combine(Path.GetTempPath(), $"wmt-native-settings-{Guid.NewGuid():N}");
        Directory.CreateDirectory(directory);
        try
        {
            var store = new AppSettingsStore(directory);
            const string corrupt = "{not-json";
            File.WriteAllText(store.SettingsPath, corrupt);
            var settings = store.Load();
            Equal(0, settings.EnabledProviders.Length, "corrupt settings fall back to local-discovery defaults");
            Equal(corrupt, File.ReadAllText(store.SettingsPath + ".corrupt.bak"), "corrupt settings recovery copy");
            store.Save(settings);
            using var document = JsonDocument.Parse(File.ReadAllText(store.SettingsPath));
            Equal(JsonValueKind.Object, document.RootElement.ValueKind, "saved settings replace corrupt source with valid JSON");
            Equal(0, Directory.GetFiles(directory, "*.tmp").Length, "settings temporary files cleaned");
        }
        finally
        {
            Directory.Delete(directory, true);
        }
    }

    static void TestAdaptiveSizing()
    {
        Equal(383, BarLayoutMath.ContentWidth(1, 1), "single card width");
        Equal(590, BarLayoutMath.ContentWidth(2, 2), "two-card width");
        Equal(828, BarLayoutMath.ContentWidth(3, 2, true), "overflow width");
        Equal(840, BarLayoutMath.ContentWidth(4, 2), "maximum width");
        Equal(44, TaskbarMiniLayoutMath.Height, "Mini shell leaves a centered taskbar edge clearance");
        Equal(
            125,
            TaskbarMiniLayoutMath.AreaWidth(TaskbarMiniLayoutMath.SystemUsageContentWidth, false)
                + TaskbarMiniLayoutMath.ControlGap
                + TaskbarMiniLayoutMath.ControlsWidth,
            "Mini system area and controls keep a compact right lane");
        Equal(450, TaskbarMiniLayoutMath.ContentWidth(2), "two-card Mini includes provider and system handles");
        Equal(104, TaskbarMiniLayoutMath.ServiceCardWidth, "service card uses compact width");
        Equal(
            410,
            TaskbarMiniLayoutMath.ContentWidth([
                TaskbarMiniLayoutMath.AreaWidth(TaskbarMiniLayoutMath.CardWidth, false),
                TaskbarMiniLayoutMath.AreaWidth(TaskbarMiniLayoutMath.ServiceCardWidth, false),
            ]),
            "mixed quota and service areas include independent handles");
        Equal(
            451,
            TaskbarMiniLayoutMath.ModuleContentWidth([
                TaskbarMiniLayoutMath.AreaWidth(TaskbarMiniLayoutMath.CardWidth, false),
                TaskbarMiniLayoutMath.AreaWidth(TaskbarMiniLayoutMath.CardWidth, false),
                TaskbarMiniLayoutMath.AreaWidth(TaskbarMiniLayoutMath.SystemUsageContentWidth, false),
            ]),
            "all Mini modules use one readable visual gap");
    }
}
