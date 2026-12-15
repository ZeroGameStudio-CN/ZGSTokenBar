using System.Drawing.Drawing2D;
using System.Globalization;
using System.Runtime.InteropServices;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

/// <summary>Popover management: hover hints and the quota, Codex accounts and system-usage popovers.</summary>
internal sealed partial class BarForm
{
    private (RectangleF Bounds, QuotaCard Card)? _codexPopoverTarget;

    private void UpdatePluginHoverTarget((RectangleF Bounds, PluginMiniCardView Card)? target)
    {
        var previous = _hoverPluginTarget?.Card.Card.Id;
        _hoverPluginTarget = target;
        if (string.Equals(previous, target?.Card.Card.Id, StringComparison.Ordinal)) return;
        if (previous is not null) _popoverHoverTimer.Stop();
        // Keep the usual leave grace when entering the card or the gap below it.
        // A sibling full panel stays painted during the short switch dwell.
        var switching = !_popoverPinned && _pluginPopover is MonitorPanelForm { Visible: true }
            && target is { } incoming && IsMonitorPlugin(incoming.Card.PluginId)
            && _pluginPopoverId != incoming.Card.PluginId;
        _popoverHoverTimer.Interval = switching ? 75 : 200;
        if (switching && _pluginPopover is MonitorPanelForm current)
        {
            current.ResumeHover();
            _popoverLeaveStarted = null;
        }
        if (!_popoverPinned && !switching && target is { } next && _pluginPopoverId != next.Card.PluginId)
            HidePluginPopover();
        Invalidate();
    }

    private void UpdateHintHover(HoverTarget target)
    {
        if (target != HoverTarget.Plugin || _popoverPinned || _hoverPluginTarget is not { } hovered
            || _dismissedHoverPlugin == hovered.Card.PluginId
            || _pluginPopover?.Visible == true && _pluginPopoverId == hovered.Card.PluginId) return;
        // A fading window stays Visible. Retire it once, without cancelling the incoming dwell.
        if (_hoverSystemUsage || _systemUsagePopover is { Visible: true, IsClosing: false }) HideSystemUsagePopover();
        if (_codexAccountsPopover is { Visible: true, IsClosing: false }) HideCodexAccountsPopover();
        if (_quotaPopover is { Visible: true, IsClosing: false }) HideQuotaPopover();
        if (_codexStrategyPopover?.IsOpen == true) HideCodexStrategyPopover();
        _popoverHoverTimer.Start();
    }

    private string PluginHint(PluginMiniCardView plugin)
    {
        var lines = plugin.Card.Summary.Take(6).Select(item =>
        {
            var label = plugin.Text.TryGetValue(item.LabelKey, out var localized) ? localized : item.LabelKey;
            return $"{label}: {PluginValue(item.Value)}";
        }).ToArray();
        return lines.Length == 0 ? plugin.PluginId : string.Join("\n", lines);
    }

    private void UpdateSystemUsageHover(bool hovered)
    {
        if (_popoverPinned) return;
        if (!hovered && _systemUsagePopover?.Visible == true)
        {
            _popoverLeaveStarted ??= DateTime.UtcNow;
            return;
        }
        if (_hoverSystemUsage == hovered)
        {
            if (hovered) _popoverLeaveStarted = null;
            return;
        }

        _popoverHoverTimer.Stop();
        _hoverSystemUsage = hovered;
        Invalidate();
        if (!hovered) return;
        HideQuotaPopover();
        HideCodexAccountsPopover();
        _hoverSystemUsage = true;
        SystemUsageDetailsRequested?.Invoke(this, EventArgs.Empty);
        _popoverHoverTimer.Start();
    }

    private void UpdateCodexAccountsHover((RectangleF Bounds, QuotaCard Card)? target)
    {
        if (_popoverPinned) return;
        var previousKey = _hoverCodexAccountTarget?.Card.Key;
        var nextKey = target?.Card.Key;
        if (target is not null
            && _codexAccountsPopover?.Visible == true
            && string.Equals(previousKey, nextKey, StringComparison.Ordinal))
        {
            _hoverCodexAccountTarget = target;
            return;
        }
        if (string.Equals(previousKey, nextKey, StringComparison.Ordinal)) return;

        _popoverHoverTimer.Stop();
        _hoverCodexAccountTarget = target;
        EnsureAnimationTimer();
        Invalidate();
        if (target is null)
        {
            // Keep the shown target while crossing the gap into the account list.
            if (_codexPopoverTarget is not null) _popoverLeaveStarted ??= DateTime.UtcNow;
            return;
        }

        HideSystemUsagePopover();
        if (_quotaPopover?.Visible == true) HideQuotaPopover();
        if (_codexPopoverTarget is { } shown && shown.Card.Key != nextKey) HideCodexAccountsPopover();
        _hoverCodexAccountTarget = target;
        _popoverHoverTimer.Start();
    }

    private void UpdateQuotaHover(MiniQuotaTarget? target)
    {
        if (_popoverPinned) return;
        var previousId = _hoverQuotaTarget?.Id;
        var nextId = target?.Id;
        if (target is not null
            && _quotaPopover?.Visible == true
            && string.Equals(_popoverTargetId, nextId, StringComparison.Ordinal))
        {
            _hoverQuotaTarget = target;
            _popoverLeaveStarted = null;
            return;
        }
        if (string.Equals(previousId, nextId, StringComparison.Ordinal))
        {
            if (target is not null) _popoverLeaveStarted = null;
            return;
        }

        _popoverHoverTimer.Stop();
        _hoverQuotaTarget = target;
        EnsureAnimationTimer();
        Invalidate();
        if (target is null) return;
        HideSystemUsagePopover();
        if (_quotaPopover?.Visible == true) HideQuotaPopover();
        _hoverQuotaTarget = target;
        _popoverHoverTimer.Start();
    }

    private void TogglePinnedSystemUsagePopover()
    {
        if (_popoverPinned && _systemUsagePopover?.Visible == true && _hoverSystemUsage)
        {
            HideSystemUsagePopover();
            return;
        }
        ShowSystemUsagePopover(pinned: true);
    }

    private void ShowSystemUsagePopover(bool pinned)
    {
        HidePluginPopover();
        var needsDetails = !_systemAnchorIsLive && _systemUsage.TopProcesses.Count == 0;
        _popoverHoverTimer.Stop();
        if (_codexAccountsPopover?.Visible == true) HideCodexAccountsPopover();
        if (_quotaPopover?.Visible == true || _popoverTargetId is not null) HideQuotaPopover();
        if (_codexStrategyPopover?.IsOpen == true) HideCodexStrategyPopover();
        if (_systemUsagePopover is null)
        {
            _systemUsagePopover = new SystemUsagePopoverForm();
            _systemUsagePopover.SetProviderOrder(_usageProviderOrder);
            _systemUsagePopover.SetBreakdownPeriod(_usageBreakdownPeriod);
            _systemUsagePopover.SetActivityGrain(_usageActivityGrain);
            _systemUsagePopover.SetSelectedProvider(_usageSelectedProvider);
            _systemUsagePopover.ProviderOrderChanged += (_, order) =>
            {
                _usageProviderOrder = AppSettings.CopyUsageProviderOrder(order);
                UsageProviderOrderChanged?.Invoke(this, AppSettings.CopyUsageProviderOrder(_usageProviderOrder));
            };
            _systemUsagePopover.BreakdownPeriodChanged += (_, period) =>
            {
                _usageBreakdownPeriod = period;
                UsageBreakdownPeriodChanged?.Invoke(this, period);
            };
            _systemUsagePopover.ActivityGrainChanged += (_, grain) =>
            {
                _usageActivityGrain = grain;
                UsageActivityGrainChanged?.Invoke(this, grain);
            };
            _systemUsagePopover.SelectedProviderChanged += (_, providerId) =>
            {
                _usageSelectedProvider = providerId;
                UsageSelectedProviderChanged?.Invoke(this, providerId);
            };
        }
        _systemUsagePopover.ApplyTheme(_backgroundTheme);
        _systemUsagePopover.ShowFor(
            this,
            QuotaTargetScreenBounds(SystemUsageAnchorBounds),
            SystemPopoverContent(_systemUsage, pinned),
            _text,
            _scale,
            _animationsEnabled);
        _hoverSystemUsage = true;
        _popoverTargetId = null;
        _popoverPinned = pinned;
        _popoverLeaveStarted = null;
        _popoverMouseWasDown = Control.MouseButtons != MouseButtons.None;
        _popoverEscapeWasDown = IsEscapeDown();
        _popoverStateTimer.Start();
        Invalidate();
        if (needsDetails) SystemUsageDetailsRequested?.Invoke(this, EventArgs.Empty);
    }

    internal void ShowHoveredPopover(Point cursor)
    {
        _popoverHoverTimer.Stop();
        if (_popoverPinned || _taskbarDragging) return;
        if (_pluginPopover is { Visible: true } && _pluginPopover is IPluginPopoverContent { InteractionOpen: true })
        {
            // Keep the intent alive if a menu/text interaction temporarily prevents opening.
            if (ClientRectangle.Contains(PointToClient(cursor))) _popoverHoverTimer.Start();
            return;
        }
        if (_hoverSystemUsage)
        {
            if (!QuotaTargetScreenBounds(SystemUsageAnchorBounds).Contains(cursor)) return;
            ShowSystemUsagePopover(pinned: false);
            return;
        }
        if (_hoverCodexAccountTarget is { } codexAccountTarget)
        {
            if (!QuotaTargetScreenBounds(codexAccountTarget.Bounds).Contains(cursor)) return;
            ShowCodexAccountsPopover(codexAccountTarget);
            return;
        }
        if (_hoverPluginTarget is { } hoveredPlugin)
        {
            if (_dismissedHoverPlugin == hoveredPlugin.Card.PluginId) return;
            // Resolve the last painted position again: the bar can reflow or
            // the plugin can be disabled while waiting for the hover delay.
            var live = _taskbarPluginBounds.FirstOrDefault(slot => slot.Card.Card.Id == hoveredPlugin.Card.Card.Id);
            if (live.Card is not null && _pluginMiniCards.Any(card => card.Card.Id == live.Card.Card.Id)
                && QuotaTargetScreenBounds(live.Bounds) is { } anchor && anchor.Contains(cursor))
            {
                if (!RequestPluginPopover(live.Card.PluginId, anchor, pinned: false)) _popoverHoverTimer.Start();
            }
            return;
        }
        ShowHoveredQuotaPopover(cursor);
    }

    private void ShowCodexAccountsPopover((RectangleF Bounds, QuotaCard Card) target)
    {
        if (_popoverPinned) return;
        HidePluginPopover();
        _popoverHoverTimer.Stop();
        if (_systemUsagePopover?.Visible == true || _hoverSystemUsage) HideSystemUsagePopover();
        if (_quotaPopover?.Visible == true) HideQuotaPopover();
        if (_codexStrategyPopover?.IsOpen == true) HideCodexStrategyPopover();
        _codexAccountsPopover ??= new CodexAccountsPopoverForm();
        _codexAccountsPopover.ApplyTheme(_backgroundTheme);
        _codexAccountsPopover.ShowFor(
            this,
            QuotaTargetScreenBounds(target.Bounds),
            _codexAccounts,
            target.Card,
            _text,
            _scale,
            _animationsEnabled,
            _snapshot.CodexAccounts);
        _codexPopoverTarget = target;
        _popoverLeaveStarted = null;
        _popoverMouseWasDown = Control.MouseButtons != MouseButtons.None;
        _popoverEscapeWasDown = IsEscapeDown();
        _popoverStateTimer.Start();
        Invalidate();
    }

    private void ShowHoveredQuotaPopover(Point cursor)
    {
        _popoverHoverTimer.Stop();
        if (_popoverPinned || _hoverQuotaTarget is not { } target) return;
        if (!QuotaTargetScreenBounds(target.Bounds).Contains(cursor)) return;
        ShowQuotaPopover(target, pinned: false);
    }

    private void TogglePinnedQuotaPopover(MiniQuotaTarget target)
    {
        if (_popoverPinned && string.Equals(_popoverTargetId, target.Id, StringComparison.Ordinal))
        {
            HideQuotaPopover();
            return;
        }
        ShowQuotaPopover(target, pinned: true);
    }

    private void ShowQuotaPopover(MiniQuotaTarget target, bool pinned)
    {
        HidePluginPopover();
        _popoverHoverTimer.Stop();
        if (_codexAccountsPopover?.Visible == true) HideCodexAccountsPopover();
        if (_systemUsagePopover?.Visible == true || _hoverSystemUsage) HideSystemUsagePopover();
        if (_codexStrategyPopover?.IsOpen == true) HideCodexStrategyPopover();
        using var trace = PerfTrace.Measure("quota-popover.open");
        if (_quotaPopover is null)
        {
            _quotaPopover = new QuotaPopoverForm();
            _quotaPopover.CodexStrategyRequested += (_, _) => OnQuotaPopoverStrategyRequested();
            _quotaPopover.RingWindowSelected += (_, selection) => OnQuotaPopoverRingWindowSelected(selection.ProviderId, selection.Mode);
        }
        _quotaPopover.ApplyTheme(_backgroundTheme);
        var anchor = QuotaTargetScreenBounds(target.Bounds);
        var logo = target.Logo ?? ProviderLogo(target.Card.Provider);
        _quotaPopover.ShowFor(
            this,
            anchor,
            QuotaPopoverContentFor(target, pinned, DateTimeOffset.UtcNow),
            _text,
            logo,
            _resetClockIcon,
            _scale,
            _animationsEnabled);
        _popoverTargetId = target.Id;
        _popoverPinned = pinned;
        _popoverLeaveStarted = null;
        _popoverMouseWasDown = Control.MouseButtons != MouseButtons.None;
        _popoverEscapeWasDown = IsEscapeDown();
        _popoverStateTimer.Start();
        Invalidate();
    }

    /// <summary>Content of the shared quota card for one ring (live hover and offscreen captures).</summary>
    private QuotaPopoverContent QuotaPopoverContentFor(MiniQuotaTarget target, bool pinned, DateTimeOffset now)
    {
        var ringProviderId = RingProviderIdFor(target.Card);
        var (effectiveRingMode, hasOverride) = ResolveDockRingMode(ringProviderId);
        return new(
            WithSubscription(target.Card),
            target.Window,
            QuotaDisplayFormatting.WeeklyBlockReset(target.Card, target.Window, now),
            target.Card.CapturedAt ?? _snapshot.CapturedAt,
            _quotaPaceEstimates.GetValueOrDefault(target.PaceKey),
            pinned,
            target.Card.Provider == ProviderKind.AiGateway ? _aiGatewayUsage : null,
            target.Card.Provider == ProviderKind.Codex
                ? _codexQuotaTokenSummaries.GetValueOrDefault(target.PaceKey)
                : null,
            ResetCardsFor(target.Card, now),
            CanOpenCodexStrategy: target.Card is { Provider: ProviderKind.Codex, IsService: false } && HasCodexStrategy,
            RingProviderId: ringProviderId,
            EffectiveRingWindowMode: effectiveRingMode,
            HasProviderRingOverride: hasOverride,
            PreviousReset: _snapshot.PreviousReset(target.Card, target.Window));
    }

    private static string? RingProviderIdFor(QuotaCard card)
    {
        if (card.IsService) return null;
        if (card.Key.StartsWith("usage:", StringComparison.Ordinal))
        {
            var rest = card.Key["usage:".Length..];
            var colon = rest.IndexOf(':');
            return colon > 0 ? rest[..colon] : rest;
        }
        return card.Provider switch
        {
            ProviderKind.Codex => UsageProviderIds.Codex,
            ProviderKind.Claude => UsageProviderIds.Claude,
            _ => null,
        };
    }

    private void OnQuotaPopoverRingWindowSelected(string providerId, string? mode)
    {
        var current = _popoverTargetId is { } id ? ResolveQuotaTarget(id) : null;
        ApplyDockRingWindowSelection(providerId, mode, notify: true);
        if (current is null || _quotaPopover?.Visible != true) return;
        var updated = BuildGlassItems().FirstOrDefault(item =>
            item.Card is not null && item.Window is not null
            && string.Equals(item.Card.Key, current.Card.Key, StringComparison.Ordinal));
        if (updated?.Card is not { } card || updated.Window is not { } window) return;
        var nextTarget = new MiniQuotaTarget(current.Bounds, card, window, null, updated.Logo ?? current.Logo);
        _popoverTargetId = nextTarget.Id;
        _hoverQuotaTarget = nextTarget;
        var existingIndex = _taskbarWindowBounds.FindIndex(item => string.Equals(item.Card.Key, card.Key, StringComparison.Ordinal));
        if (existingIndex >= 0) _taskbarWindowBounds[existingIndex] = nextTarget;
        var logo = nextTarget.Logo ?? ProviderLogo(nextTarget.Card.Provider);
        _quotaPopover.ShowFor(
            this,
            QuotaTargetScreenBounds(nextTarget.Bounds),
            QuotaPopoverContentFor(nextTarget, _popoverPinned, DateTimeOffset.UtcNow),
            _text,
            logo,
            _resetClockIcon,
            _scale,
            animateEntrance: false);
    }

    private void OnQuotaPopoverStrategyRequested()
    {
        var anchor = _popoverTargetId is { } id && ResolveQuotaTarget(id) is { } target
            ? QuotaTargetScreenBounds(target.Bounds)
            : (Rectangle?)null;
        ShowCodexStrategyPopover(pinned: true, anchorScreen: anchor);
    }

    /// <summary>
    /// The account's reset cards, as the Codex usage response (rate_limit_reset_credits) or Cockpit's
    /// quota cache reported them; null when neither carried a count.
    /// </summary>
    private CodexResetCards? ResetCardsFor(QuotaCard card, DateTimeOffset now)
    {
        if (card.Provider != ProviderKind.Codex || card.IsService) return null;
        var account = _snapshot.CodexAccounts.FirstOrDefault(item => string.Equals(item.CardKey, card.Key, StringComparison.Ordinal));
        if (account?.ResetCreditsAvailable is not { } count) return null;
        var expiry = account.ResetCreditBatches
            .Where(batch => batch.ExpiresAt > now && batch.Count > 0)
            .Select(batch => (DateTimeOffset?)batch.ExpiresAt)
            .Min() ?? (account.NextResetCreditExpiry > now ? account.NextResetCreditExpiry : null);
        return new CodexResetCards(Math.Max(0, count), account.ApplicableResetCredits, expiry);
    }

    /// <summary>
    /// Codex subscription end comes from the Cockpit account metadata (subscription_active_until) already
    /// read for the strategy; other providers carry their billing period on the card itself.
    /// </summary>
    private QuotaCard WithSubscription(QuotaCard card)
    {
        if (card.Subscription is not null || card.Provider != ProviderKind.Codex || card.IsService) return card;
        var until = _snapshot.CodexAccounts
            .FirstOrDefault(account => string.Equals(account.CardKey, card.Key, StringComparison.Ordinal))
            ?.SubscriptionActiveUntil;
        return until is { } end
            ? card with { Subscription = new UsageSubscriptionPeriod(null, end, "active-until", "cockpit subscription_active_until") }
            : card;
    }

    /// <summary>Set from ZGSTOKENBAR_CAPTURE_HOVERS: render each ring's hover card offscreen once live data arrives.</summary>
    internal static string? PendingHoverCaptureDirectory { get; set; }
    private System.Windows.Forms.Timer? _hoverCaptureTimer;
    private DateTime _hoverCaptureDeadline;

    private void StartHoverCaptureIfRequested()
    {
        if (_renderOnly || PendingHoverCaptureDirectory is null || _hoverCaptureTimer is not null) return;
        _hoverCaptureDeadline = DateTime.UtcNow.AddMinutes(3);
        var startedAt = DateTimeOffset.UtcNow.AddSeconds(-5);
        _hoverCaptureTimer = new System.Windows.Forms.Timer { Interval = 5000 };
        _hoverCaptureTimer.Tick += (_, _) =>
        {
            var items = BuildGlassItems().Where(item => item.Card is not null && item.Window is not null).ToArray();
            // Wait for a live Codex fetch from this process, not the cached snapshot shown at start.
            var codex = items.Any(item => item.Card!.Provider == ProviderKind.Codex && item.Card.CapturedAt >= startedAt);
            var other = items.Any(item => item.Card!.Provider != ProviderKind.Codex);
            if (!(codex && other) && DateTime.UtcNow < _hoverCaptureDeadline) return;
            _hoverCaptureTimer!.Stop();
            try
            {
                WriteHoverCaptures(PendingHoverCaptureDirectory!, items);
            }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException or ArgumentException or InvalidOperationException)
            {
                System.Diagnostics.Trace.WriteLine("ZGSTokenBar: hover capture failed: " + error.Message);
            }
            PendingHoverCaptureDirectory = null;
        };
        _hoverCaptureTimer.Start();
    }

    private void WriteHoverCaptures(string directory, IReadOnlyList<GlassItem> items)
    {
        Directory.CreateDirectory(directory);
        var now = DateTimeOffset.UtcNow;
        var written = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var values = new System.Text.StringBuilder();
        static string Time(DateTimeOffset? value) => value?.ToUniversalTime().ToString("yyyy-MM-dd'T'HH:mm:ss'Z'", CultureInfo.InvariantCulture) ?? "-";
        foreach (var item in items)
        {
            var name = item.Card!.Provider == ProviderKind.Codex ? "codex" : item.Ring.ProviderId.Split('.', ':').Last();
            var hint = item.Card.AccountHint;
            var card = hint?.Contains('@') == true ? item.Card with { AccountHint = CodexAccountFormatting.MaskEmail(hint) } : item.Card;
            var target = new MiniQuotaTarget(RectangleF.Empty, card, item.Window!, null, item.Logo);
            var content = QuotaPopoverContentFor(target, pinned: false, now);
            // Values the ring and hover show, for checking against the provider's own numbers. No
            // account identifiers or secrets: the account is its ordinal only.
            var pace = _text.QuotaPace(content.Pace?.ForDisplay(now), now, content.Window.ResetsAt);
            values.Append(CultureInfo.InvariantCulture, $"[{name}#{item.Ring.AccountNumber}] ring={item.Ring.RemainingPercent?.ToString("0.##", CultureInfo.InvariantCulture) ?? "-"}% ringReset={Time(item.Ring.ResetsAt)} plan={content.Card.Badge ?? "-"} captured={Time(content.CapturedAt)}\n");
            values.Append(CultureInfo.InvariantCulture, $"  headline={content.Window.Label} used={content.Window.UsedPercent?.ToString("0.##", CultureInfo.InvariantCulture) ?? "-"} reset={Time(content.Window.ResetsAt)}\n");
            foreach (var window in content.Card.Windows)
            {
                values.Append(CultureInfo.InvariantCulture, $"  window {window.Label} used={window.UsedPercent?.ToString("0.##", CultureInfo.InvariantCulture) ?? "-"} reset={Time(window.ResetsAt)} duration={window.Duration}\n");
            }
            values.Append(CultureInfo.InvariantCulture, $"  credits={(content.Card.Credits is { } credits ? $"has={credits.HasCredits} unlimited={credits.Unlimited} balance={credits.Balance?.ToString(CultureInfo.InvariantCulture) ?? "-"}" : "-")}\n");
            values.Append(CultureInfo.InvariantCulture, $"  resetCards={(content.ResetCards is { } cards ? $"count={cards.Count} applicable={cards.Applicable?.ToString(CultureInfo.InvariantCulture) ?? "-"} nextExpiry={Time(cards.NextExpiry)}" : "-")}\n");
            values.Append(CultureInfo.InvariantCulture, $"  subscription={(content.Card.Subscription is { } period ? $"start={Time(period.Start)} end={Time(period.End)} kind={period.Kind} source={period.Source}" : "-")}\n");
            values.Append(CultureInfo.InvariantCulture, $"  pace={content.Pace?.Status.ToString() ?? "-"} \"{pace.Left}\" \"{pace.Right}\"\n");
            if (!written.Add(name)) continue;
            using var popover = new QuotaPopoverForm();
            using var bitmap = popover.RenderForTest(
                content,
                _text,
                item.Logo ?? ProviderLogo(card.Provider),
                _resetClockIcon,
                192,
                now);
            bitmap.Save(Path.Combine(directory, $"hover-{name}.png"), System.Drawing.Imaging.ImageFormat.Png);
        }
        File.WriteAllText(Path.Combine(directory, "hover-values.txt"), values.ToString());
        File.WriteAllText(Path.Combine(directory, "hover-done.txt"), string.Join(",", written));
    }

    private void MonitorSimplePopover(Form popup, Rectangle anchor, Action hide,
        Point cursor, bool mouseDown, bool escapeDown, DateTime now)
    {
        var inside = anchor.Contains(cursor) || popup.Bounds.Contains(cursor);
        var newClick = mouseDown && !_popoverMouseWasDown;
        var newEscape = escapeDown && !_popoverEscapeWasDown;
        _popoverMouseWasDown = mouseDown;
        _popoverEscapeWasDown = escapeDown;
        if (!_popoverPinned)
        {
            if (inside) _popoverLeaveStarted = null;
            else _popoverLeaveStarted ??= now;
        }
        if (ShouldDismissPopover(_popoverPinned, inside, newClick, newEscape,
            _popoverLeaveStarted is { } left ? now - left : null)) hide();
    }

    private void MonitorPopover() => MonitorPopover(Cursor.Position,
        Control.MouseButtons != MouseButtons.None, IsEscapeDown(), DateTime.UtcNow);

    internal void MonitorPopover(Point cursor, bool mouseDown, bool escapeDown, DateTime now)
    {
        if (_pluginPopover is { Visible: false } && _pluginPopoverId is not null) HidePluginPopover();
        if (_pluginPopover?.Visible == true)
        {
            MonitorPluginPopover(cursor, mouseDown, escapeDown, now);
            return;
        }
        if (_codexStrategyPopover?.IsOpen == true)
        {
            MonitorCodexStrategyPopover(cursor, mouseDown, escapeDown, now);
            return;
        }
        if (_systemUsagePopover is { Visible: true, IsClosing: false } && _hoverSystemUsage)
        {
            if (_systemUsagePopover.IsDraggingInteraction)
            {
                var newEscape = escapeDown && !_popoverEscapeWasDown;
                _popoverMouseWasDown = mouseDown;
                _popoverEscapeWasDown = escapeDown;
                _popoverLeaveStarted = null;
                if (newEscape) _systemUsagePopover.CancelActiveDrag();
                return;
            }
            MonitorSimplePopover(_systemUsagePopover, QuotaTargetScreenBounds(SystemUsageAnchorBounds),
                HideSystemUsagePopover, cursor, mouseDown, escapeDown, now);
            return;
        }
        if (_codexAccountsPopover is { Visible: true, IsClosing: false } && _codexPopoverTarget is { } account)
        {
            MonitorSimplePopover(_codexAccountsPopover, QuotaTargetScreenBounds(account.Bounds),
                HideCodexAccountsPopover, cursor, mouseDown, escapeDown, now);
            return;
        }
        if (_overflowPopover is { Visible: true, IsClosing: false })
        {
            MonitorSimplePopover(_overflowPopover, QuotaTargetScreenBounds(_glassChipBounds),
                HideOverflowPopover, cursor, mouseDown, escapeDown, now);
            return;
        }
        if (_quotaPopover is { Visible: true, IsClosing: false } && _popoverTargetId is { } id)
        {
            var anchor = ResolveQuotaTarget(id) is { } quota ? QuotaTargetScreenBounds(quota.Bounds) : Rectangle.Empty;
            MonitorSimplePopover(_quotaPopover, anchor, HideQuotaPopover, cursor, mouseDown, escapeDown, now);
            return;
        }
        _popoverStateTimer.Stop();
    }

    private void RefreshQuotaPopover()
    {
        if (_quotaPopover is not { Visible: true, IsClosing: false } || _popoverTargetId is null) return;
        var target = ResolveQuotaTarget(_popoverTargetId);
        if (target is null)
        {
            HideQuotaPopover();
            return;
        }
        var leaveStarted = _popoverLeaveStarted;
        var mouseWasDown = _popoverMouseWasDown;
        var escapeWasDown = _popoverEscapeWasDown;
        ShowQuotaPopover(target, _popoverPinned);
        _popoverLeaveStarted = leaveStarted;
        _popoverMouseWasDown = mouseWasDown;
        _popoverEscapeWasDown = escapeWasDown;
    }

    private void RefreshCodexAccountsPopover()
    {
        if (_codexAccountsPopover is not { Visible: true, IsClosing: false } || _codexPopoverTarget is not { } target) return;
        var leaveStarted = _popoverLeaveStarted;
        var mouseWasDown = _popoverMouseWasDown;
        var escapeWasDown = _popoverEscapeWasDown;
        ShowCodexAccountsPopover(target);
        _popoverLeaveStarted = leaveStarted;
        _popoverMouseWasDown = mouseWasDown;
        _popoverEscapeWasDown = escapeWasDown;
    }

    private void RepositionPopovers()
    {
        if (_pluginPopover?.Visible == true && _pluginPopoverId is { } pluginId)
        {
            if (_pluginPopover is MonitorPanelForm panel)
            {
                var target = _taskbarPluginBounds.FirstOrDefault(slot => slot.Card.PluginId == pluginId);
                if (target.Card is not null)
                {
                    _pluginPopoverAnchor = QuotaTargetScreenBounds(target.Bounds);
                    panel.ConfigureFor(_pluginPopoverAnchor, _popoverPinned, _scale, _backgroundTheme,
                        Screen.FromRectangle(_pluginPopoverAnchor).WorkingArea);
                }
            }
            else OpenPluginPopover(pluginId, _popoverPinned);
        }
        if (_systemUsagePopover is { Visible: true, IsClosing: false }) ShowSystemUsagePopover(_popoverPinned);
        if (_quotaPopover?.Visible == true) RefreshQuotaPopover();
        if (_codexAccountsPopover?.Visible == true) RefreshCodexAccountsPopover();
        if (_overflowPopover is { Visible: true, IsClosing: false }) RefreshOverflowPopover();
        if (_codexStrategyPopover?.IsOpen == true) ShowCodexStrategyPopover(_popoverPinned);
    }

    private MiniQuotaTarget? ResolveQuotaTarget(string id)
    {
        var visible = _taskbarWindowBounds.FirstOrDefault(target => string.Equals(target.Id, id, StringComparison.Ordinal));
        if (visible is not null || _overflowQuotaItem is null || _glassChipBounds.IsEmpty) return visible;
        var item = CurrentGlassItemsOrdered(out _).FirstOrDefault(i => i.Id == _overflowQuotaItem);
        if (item?.Card is not { } card || item.Window is not { } window) return null;
        var hidden = new MiniQuotaTarget(_glassChipBounds, card, window, null, item.Logo);
        return hidden.Id == id ? hidden : null;
    }

    internal Rectangle QuotaTargetScreenBounds(RectangleF logicalBounds)
    {
        var topLeft = PointToScreen(new Point(
            (int)Math.Round(logicalBounds.Left * _scale),
            (int)Math.Round(logicalBounds.Top * _scale)));
        var bottomRight = PointToScreen(new Point(
            (int)Math.Round(logicalBounds.Right * _scale),
            (int)Math.Round(logicalBounds.Bottom * _scale)));
        return Rectangle.FromLTRB(topLeft.X, topLeft.Y, bottomRight.X, bottomRight.Y);
    }

    private void HideQuotaPopover()
    {
        _overflowQuotaItem = null;
        _popoverHoverTimer.Stop();
        if (_pluginPopover?.Visible != true) _popoverStateTimer.Stop();
        _quotaPopover?.HidePopover();
        _popoverPinned = false;
        _hoverQuotaTarget = null;
        _popoverTargetId = null;
        _popoverLeaveStarted = null;
        EnsureAnimationTimer();
        Invalidate();
    }

    private void HideCodexAccountsPopover()
    {
        _codexAccountsPopover?.HidePopover();
        _hoverCodexAccountTarget = null;
        _codexPopoverTarget = null;
        EnsureAnimationTimer();
        Invalidate();
    }

    private void HideSystemUsagePopover()
    {
        var ownsPin = _hoverSystemUsage
            && _popoverTargetId is null;
        _popoverHoverTimer.Stop();
        _systemUsagePopover?.HidePopover();
        if (ownsPin) _popoverPinned = false;
        _hoverSystemUsage = false;
        _popoverLeaveStarted = null;
        if (_quotaPopover?.Visible != true && _pluginPopover?.Visible != true)
        {
            _popoverStateTimer.Stop();
        }
        EnsureAnimationTimer();
        Invalidate();
    }

    private void HidePopovers()
    {
        HideOverflowPopover(immediate: true);
        HidePluginPopover();
        HideSystemUsagePopover();
        HideQuotaPopover();
        HideCodexAccountsPopover();
        HideCodexStrategyPopover();
    }

    private void ClearHoverStateForTaskbarDrag()
    {
        UpdatePluginHoverTarget(null);
        _hoverTarget = HoverTarget.None;
        Cursor = Cursors.SizeAll;
        EnsureAnimationTimer();
        Invalidate();
    }
}
