using System.Drawing.Drawing2D;
using System.Reflection;
using System.ComponentModel;
using System.Runtime.InteropServices;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

/// <summary>Settings pages: page layout/building and the scrollable page with its themed scroll bar.</summary>
internal sealed partial class SettingsForm
{
    private void BuildPages()
    {
        var general = AddPage("general", _text.General);
        general.Add(new ValueSettingRow(_text.Language, _text.LanguageHint, _locale, Scale(196), _theme, _scale));
        general.Add(new ValueSettingRow(_text.AutomaticRefresh, _text.AutomaticRefreshHint, _refreshMinutes, Scale(196), _theme, _scale));
        general.Add(new SectionNote(_text.IsChinese ? "拖动 Bar 靠近任务栏即可吸附，拖离则浮动；位置会自动保存。" : "Drag the Bar near the taskbar to dock it, or away to float; its position is saved.", _theme, _scale, lines: 1));
        general.Add(new ToggleSettingRow(_openAtLogin, _text.StartWithWindows, _text.StartWithWindowsHint, _theme, _scale));
        general.Add(new ToggleSettingRow(_animations, _text.AnimationsTitle, _text.Animations, _theme, _scale));
        general.Add(new ToggleSettingRow(_embedTaskbar, _text.EmbedTaskbarTitle, _text.EmbedTaskbarHint, _theme, _scale));
        general.Add(new ToggleSettingRow(_usageAlerts, _text.UsageAlertsTitle, _text.UsageAlerts, _theme, _scale));

        var providers = AddPage("providers", _text.Modules);
        providers.Add(new ToggleSettingRow(
            _systemMetrics,
            _text.SystemUsageTitle,
            _text.SystemMetricsModuleHint,
            _theme,
            _scale));
        providers.Add(new ToggleSettingRow(_claude, "Claude", _text.ClaudeProviderHint, _theme, _scale));
        providers.Add(new ToggleSettingRow(_codex, "Codex", _text.CodexProviderHint, _theme, _scale));
        var syncAccounts = new RoundedButton(_theme, _scale, primary: false)
        {
            Text = _text.IsChinese ? "同步本机账号" : "Sync local accounts",
            Tag = "settings.cockpit.sync",
            Size = new Size(Scale(166), Scale(34)),
        };
        var cockpitSync = new ActionSettingRow(_text.IsChinese ? "Cockpit 账号" : "Cockpit accounts",
            _text.IsChinese ? "同步本机 Cockpit 各平台的账号和已保存额度" : "Sync accounts and saved quotas from local Cockpit",
            _text.IsChinese ? "闲置账号可从 +N 查看" : "Open +N for idle accounts.",
            syncAccounts, _theme, _scale);
        syncAccounts.Click += async (_, _) => await SyncLocalCockpitAccountsAsync(cockpitSync, syncAccounts);
        providers.Add(cockpitSync);
        var manageAccounts = new RoundedButton(_theme, _scale, primary: false)
        {
            Text = _text.IsChinese ? "管理账号…" : "Manage accounts…",
            Tag = "settings.codex.import",
            Size = new Size(Scale(166), Scale(34)),
        };
        manageAccounts.Click += (_, _) => ManageCodexImports?.Invoke();
        providers.Add(new ActionSettingRow(_text.IsChinese ? "Codex 账号" : "Codex accounts",
            _text.IsChinese ? "管理单个账号的同步和导入备份" : "Manage individual accounts and import backups",
            string.Empty, manageAccounts, _theme, _scale));
        providers.Add(new ToggleSettingRow(
            _refreshClaudeOAuth,
            _text.AllowClaudeRefresh,
            _text.ClaudeRefreshHint,
            _theme,
            _scale));

        providers.Add(new ToggleSettingRow(_grok, "Grok",
            _text.IsChinese ? "读取本机 Grok 登录的套餐额度和预付余额" : "Reads the local Grok sign-in for plan quota and prepaid balance", _theme, _scale));
        providers.Add(new ToggleSettingRow(_antigravity, "Antigravity",
            _text.IsChinese ? "复用本机登录，读取模型剩余额度" : "Uses the local sign-in to read model quota", _theme, _scale));
        providers.Add(new ValueSettingRow(AntigravityGroupTitle, AntigravityGroupHint, _antigravityGroup, Scale(196), _theme, _scale));
        foreach (var (id, toggle) in _usageProviderToggles)
        {
            var name = UsageProviderRegistry.Find(id)?.Definition.DisplayName ?? id;
            providers.Add(new ToggleSettingRow(toggle, name, UsageProviderHint(name), _theme, _scale));
        }
        providers.Add(new ToggleSettingRow(
            _codexLocalUsage,
            _text.CodexLocalUsageModule,
            _text.CodexLocalUsageModuleHint,
            _theme,
            _scale));
        foreach (var plugin in _plugins
                     .Where(plugin => _externalPluginToggles.ContainsKey(plugin.Id))
                     .OrderBy(plugin => plugin.Id, StringComparer.Ordinal))
        {
            providers.Add(new ToggleSettingRow(
                _externalPluginToggles[plugin.Id],
                PluginTitle(plugin),
                PluginDescription(plugin),
                _theme,
                _scale));
        }

        var display = AddPage("display", _text.Display);
        display.Add(new PaletteSettingRow(
            _text.BackgroundPalette,
            _text.BackgroundPaletteHint,
            _paletteGrid,
            _theme,
            _scale));
        display.Add(new ValueSettingRow(
            DockRingWindowModeTitle,
            DockRingWindowModeHint,
            _dockRingWindowMode,
            Scale(196),
            _theme,
            _scale));

        display.Add(new SectionNote(_text.IsChinese
            ? "Codex 显示档位 · 只影响任务栏和折叠区，手动隐藏优先。"
            : "Codex tiers · Dock and overflow only. Hidden accounts stay hidden.",
            _theme, _scale));
        foreach (var (tier, toggle) in _codexTierToggles)
            display.Add(new ToggleSettingRow(toggle, DockTierTitle(tier), "", _theme, _scale));

        display.Add(new SectionNote(_text.IsChinese ? "Antigravity 显示档位" : "Antigravity display tiers",
            _theme, _scale, lines: 1));
        foreach (var (tier, toggle) in _antigravityTierToggles)
            display.Add(new ToggleSettingRow(toggle, DockTierTitle(tier), "", _theme, _scale));

        if (_dockItemToggles.Count > 0)
        {
            display.Add(new SectionNote(_text.IsChinese
                ? "Bar 显示项目 · 隐藏后仍继续读取用量。"
                : "Bar items · Hidden accounts still record usage.", _theme, _scale));
            foreach (var (entry, toggle) in _dockItemToggles)
            {
                var title = entry.Detail is { Length: > 0 } detail ? $"{entry.Title} · {detail}" : entry.Title;
                display.Add(new ToggleSettingRow(toggle, title, "", _theme, _scale));
            }
        }

        general.Add(new AboutRow(
            ReadSemanticVersion() is { } version ? $"v{version}" : _text.VersionUnknown,
            _text.AboutDescription,
            _text.LocalFirstPrivacy,
            _theme,
            _scale));
    }

    private async Task SyncLocalCockpitAccountsAsync(ActionSettingRow row, RoundedButton button)
    {
        if (_syncCockpitAccounts is not { } sync) return;
        button.Enabled = false;
        row.SetRuntime(_text.IsChinese ? "正在同步本机账号…" : "Syncing local accounts…");
        var status = _text.IsChinese ? "同步失败，请重试" : "Sync failed. Try again.";
        try
        {
            var result = await sync();
            status = result.CodexSyncStatus is null or "synced" or "no_importable_accounts"
                ? (_text.IsChinese ? $"已同步 {result.Total} 个账号" : $"Synced {result.Total} accounts")
                : (_text.IsChinese ? $"已读取 {result.Total} 个账号，Codex 订阅同步失败" : $"Read {result.Total} accounts. Codex subscription sync failed.");
        }
        catch (HostCommandException e)
        {
            status = e.Code is "cockpit_cli_unavailable" or "cockpit_list_failed"
                ? (_text.IsChinese ? "无法读取 Cockpit，请确认 Cockpit Tools 已打开" : "Could not read Cockpit. Check that Cockpit Tools is open.")
                : (_text.IsChinese ? "同步失败，请重试" : "Sync failed. Try again.");
        }
        catch (OperationCanceledException)
        {
            status = _text.IsChinese ? "同步已取消" : "Sync canceled";
        }
        catch (Exception e)
        {
            AppDiagnostics.Record("cockpit-sync", e);
        }
        finally
        {
            if (!row.IsDisposed)
            {
                row.SetRuntime(status);
                if (!button.IsDisposed) button.Enabled = true;
            }
        }
    }

    private SettingsPage AddPage(string key, string title)
    {
        var page = new SettingsPage(title, _theme, _scale)
        {
            Dock = DockStyle.Fill,
            Visible = false,
            Tag = $"settings.page.{key}",
            AccessibleName = title,
        };
        _pages.Add(key, page);
        _pageHost.Controls.Add(page);
        return page;
    }

    private sealed class SettingsPage : Panel
    {
        private readonly FlowLayoutPanel _stack;
        private readonly UiScrollBar _scrollBar;
        private readonly float _scale;
        private int _wheelRemainder;
        private bool _layingOut;

        public SettingsPage(string title, SettingsTheme theme, float scale)
        {
            _scale = scale;
            BackColor = theme.Content;
            AutoScroll = false;
            TabStop = true;
            SetStyle(
                ControlStyles.AllPaintingInWmPaint
                | ControlStyles.OptimizedDoubleBuffer
                | ControlStyles.ResizeRedraw,
                true);
            _stack = new UiFlow
            {
                AutoScroll = false,
                BackColor = theme.Content,
                FlowDirection = FlowDirection.TopDown,
                WrapContents = false,
                Margin = Padding.Empty,
                Padding = Padding.Empty,
                TabStop = false,
            };
            _scrollBar = new UiScrollBar(theme.Content, theme.ScrollTrack, theme.ScrollThumb, theme.Muted, theme.Accent, scale)
            {
                Visible = false,
                Tag = "settings.scrollbar",
                AccessibleName = title,
                AccessibleRole = AccessibleRole.ScrollBar,
            };
            _scrollBar.ValueChanged += (_, _) => ApplyScrollPosition();
            _scrollBar.MouseWheel += OnChildMouseWheel;
            Controls.Add(_stack);
            Controls.Add(_scrollBar);
            _scrollBar.BringToFront();
            _stack.Controls.Add(new Label
            {
                AutoSize = false,
                BackColor = theme.Content,
                Height = Scale(64),
                Font = ScaledFont("Segoe UI Semibold", 14f, FontStyle.Regular, scale),
                ForeColor = theme.Text,
                Text = title,
                TextAlign = ContentAlignment.MiddleLeft,
                Margin = Padding.Empty,
                UseMnemonic = false,
                Tag = "settings.page.title",
            });
            HookScrollInput(_stack);
        }

        public void Add(Control control)
        {
            control.Margin = Padding.Empty;
            _stack.Controls.Add(control);
        }

        public (int Offset, int Maximum, bool ThemedBarVisible) ScrollState =>
            (_scrollBar.Value, _scrollBar.Maximum, _scrollBar.Visible);

        public void ScrollToTop() => ScrollTo(0);

        public void ScrollTo(int value)
        {
            _scrollBar.Value = value;
            ApplyScrollPosition();
        }

        protected override void OnLayout(LayoutEventArgs levent)
        {
            base.OnLayout(levent);
            if (_stack is null || _layingOut) return;
            _layingOut = true;
            try
            {
                var inset = Scale(24);
                var width = Math.Max(Scale(260), ClientSize.Width - inset * 2);
                _stack.SuspendLayout();
                _stack.Width = width;
                var height = 0;
                foreach (Control control in _stack.Controls)
                {
                    control.Width = width;
                    control.PerformLayout();
                    height += control.Height + control.Margin.Vertical;
                }
                _stack.Height = Math.Max(1, height + Scale(20));
                _stack.ResumeLayout(true);

                var barTop = Scale(10);
                var barRight = Scale(6);
                var barWidth = Scale(12);
                _scrollBar.SetBounds(
                    Math.Max(0, ClientSize.Width - barRight - barWidth),
                    barTop,
                    barWidth,
                    Math.Max(1, ClientSize.Height - barTop * 2));
                _scrollBar.SetRange(
                    Math.Max(0, _stack.Height - ClientSize.Height),
                    ClientSize.Height,
                    _stack.Height);
                _scrollBar.Visible = _scrollBar.Maximum > 0;
                ApplyScrollPosition(inset);
                _scrollBar.BringToFront();
            }
            finally
            {
                _layingOut = false;
            }
        }

        protected override void OnMouseWheel(MouseEventArgs e)
        {
            ScrollFromWheel(e);
            base.OnMouseWheel(e);
        }

        protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
        {
            if (_scrollBar.Maximum <= 0 || (keyData & Keys.Modifiers) != Keys.None)
            {
                return base.ProcessCmdKey(ref msg, keyData);
            }

            var handled = true;
            switch (keyData & Keys.KeyCode)
            {
                case Keys.Up:
                    ScrollTo(_scrollBar.Value - Scale(32));
                    break;
                case Keys.Down:
                    ScrollTo(_scrollBar.Value + Scale(32));
                    break;
                case Keys.PageUp:
                    ScrollTo(_scrollBar.Value - Math.Max(Scale(64), ClientSize.Height - Scale(48)));
                    break;
                case Keys.PageDown:
                    ScrollTo(_scrollBar.Value + Math.Max(Scale(64), ClientSize.Height - Scale(48)));
                    break;
                case Keys.Home:
                    ScrollTo(0);
                    break;
                case Keys.End:
                    ScrollTo(_scrollBar.Maximum);
                    break;
                default:
                    handled = false;
                    break;
            }
            return handled || base.ProcessCmdKey(ref msg, keyData);
        }

        private void ApplyScrollPosition(int? inset = null)
        {
            var left = inset ?? Scale(24);
            _stack.Location = new Point(left, -_scrollBar.Value);
            _stack.Invalidate();
        }

        private void HookScrollInput(Control control)
        {
            control.MouseWheel += OnChildMouseWheel;
            control.Enter += OnDescendantEnter;
            control.ControlAdded += OnDescendantAdded;
            foreach (Control child in control.Controls) HookScrollInput(child);
        }

        private void OnDescendantAdded(object? sender, ControlEventArgs eventArgs)
        {
            if (eventArgs.Control is { } control) HookScrollInput(control);
        }

        private void OnChildMouseWheel(object? sender, MouseEventArgs eventArgs) =>
            ScrollFromWheel(eventArgs);

        private void ScrollFromWheel(MouseEventArgs eventArgs)
        {
            if (_scrollBar.Maximum <= 0) return;
            _wheelRemainder += eventArgs.Delta;
            var notches = _wheelRemainder / SystemInformation.MouseWheelScrollDelta;
            if (notches == 0) return;
            _wheelRemainder -= notches * SystemInformation.MouseWheelScrollDelta;
            var lines = SystemInformation.MouseWheelScrollLines;
            var distance = lines < 0
                ? Math.Max(Scale(64), ClientSize.Height - Scale(48))
                : Scale(Math.Max(1, lines) * 16);
            ScrollTo(_scrollBar.Value - notches * distance);
            if (eventArgs is HandledMouseEventArgs handled) handled.Handled = true;
        }

        private void OnDescendantEnter(object? sender, EventArgs eventArgs)
        {
            if (sender is not Control control || !IsHandleCreated || !control.IsHandleCreated) return;
            var bounds = RectangleToClient(control.RectangleToScreen(control.ClientRectangle));
            var margin = Scale(12);
            if (bounds.Top < margin)
            {
                ScrollTo(_scrollBar.Value + bounds.Top - margin);
            }
            else if (bounds.Bottom > ClientSize.Height - margin)
            {
                ScrollTo(_scrollBar.Value + bounds.Bottom - ClientSize.Height + margin);
            }
        }

        private int Scale(int value) => Math.Max(1, (int)Math.Round(value * _scale));
    }
}
