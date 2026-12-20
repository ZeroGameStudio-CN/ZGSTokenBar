using System.Drawing.Drawing2D;
using System.Globalization;
using System.Runtime.InteropServices;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

/// <summary>Popover management: hover hints and the quota and system-usage popovers.</summary>
internal sealed partial class BarForm
{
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
        _hoverSystemUsage = true;
        SystemUsageDetailsRequested?.Invoke(this, EventArgs.Empty);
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
