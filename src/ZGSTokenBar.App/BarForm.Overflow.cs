using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed partial class BarForm
{
    private (nint Window, Rectangle Row, Point Location)? _overflowReturnSeat;

    internal (string Mode, int Hidden) ConfigureGlassOverflow(bool? open)
    {
        CurrentGlassItemsOrdered(out var rings);
        var hidden = CollapsedGlassPlan(rings, RouterCard is not null).OverflowCount;
        if (open == true && hidden > 0 && !_glassExpanded && _overflowPopover is not { Visible: true, IsClosing: false })
        {
            ToggleGlassOverflow();
        }
        if (open == false)
        {
            HideOverflowPopover(immediate: true);
            if (_glassExpanded) SetGlassExpanded(false, notify: true);
        }
        var mode = _overflowPopover is { Visible: true, IsClosing: false } ? "popover"
            : _glassExpanded ? "expanded"
            : "collapsed";
        return (mode, hidden);
    }

    private void ToggleGlassOverflow()
    {
        if (!_glassExpanded && _embedRequested && _taskbarDocked && Visible
            && (EmbeddedInTaskbar || _taskbarRowOverlayFor != 0))
        {
            var items = CurrentGlassItemsOrdered(out var rings);
            var showRouter = RouterCard is not null;
            var collapsed = CollapsedGlassPlan(rings, showRouter);
            if (collapsed.OverflowCount == 0) return;
            var expanded = GlassDockLayout.PlanExpanded(rings, _glassMaxRings, HasIntakeCard, showRouter, _dockBlockOrder);
            if (!TryPrepareOverflowExpansion(new Size(Scale(expanded.Width), Scale(expanded.Height))))
            {
                ShowOverflowAccounts(items, collapsed, expanded, toggle: true);
                return;
            }
        }
        SetGlassExpanded(!_glassExpanded, notify: true);
    }

    private bool TryPrepareOverflowExpansion(Size size)
    {
        if (_lastPlacedRow is not { } track
            || !TaskbarEmbedding.TryGetScreenBounds(track.TaskbarWindow, out var row)
            || row != track.TaskbarBounds)
            return false;
        var overlay = !HasNativeTaskbarParent(track.TaskbarWindow);
        var bounds = ScreenBounds;
        if ((overlay && (_taskbarRowOverlayFor != track.TaskbarWindow || !_reservedTaskbarRowProbe(track)))
            || !row.Contains(bounds))
            return false;
        Point next;
        if (!HasConfirmedTaskbarRowLayout
            || _taskbarRowKey != (track.TaskbarWindow, track.TaskbarBounds, track.TrayBounds)
            || !TryGetSafeRowLocation(track, size, bounds.Location, bounds, overlay, out next, out _))
        {
            // Stay in the taskbar row and overlap sibling Shell items rather than popping out
            // beside the taskbar; only fall back to the multi-row ring popover if the full row cannot fit.
            if (!track.Primary || !track.Horizontal || track.TrayBounds.IsEmpty
                || !track.ScreenBounds.Contains(track.TaskbarBounds)
                || !TaskbarPlacement.TryGetCrowdedRowLocation(track, size, bounds.Location, out next))
            {
                return false;
            }
        }

        var previousReturnSeat = _overflowReturnSeat;
        _overflowReturnSeat = (track.TaskbarWindow, row, bounds.Location);
        // Move, size and raise the same visible HWND together so the expanded dock renders above covered icons.
        if (TaskbarPlacement.ShowAt(Handle, next, size)) return true;
        _overflowReturnSeat = previousReturnSeat;
        return false;
    }

    private void ShowOverflowAccounts(GlassItem[] items, GlassDockPlan collapsed, GlassDockPlan expanded, bool toggle)
    {
        if (toggle && _overflowPopover is { Visible: true, IsClosing: false })
        {
            HideOverflowPopover(immediate: true);
            return;
        }
        if (toggle) HidePopovers();
        var visible = collapsed.Visible.ToHashSet(ReferenceEqualityComparer.Instance);
        var byRing = new Dictionary<GlassDockRing, GlassItem>(ReferenceEqualityComparer.Instance);
        foreach (var item in items) byRing[item.Ring] = item;
        var entries = new List<GlassOverflowEntry>();
        foreach (var ring in expanded.Visible)
        {
            if (visible.Contains(ring)) continue;
            var item = byRing[ring];
            entries.Add(new GlassOverflowEntry(item.Id, ring, item.Icon, item.Name));
        }
        if (entries.Count == 0)
        {
            HideOverflowPopover(immediate: true);
            return;
        }
        if (_overflowPopover is null)
        {
            _overflowPopover = new GlassOverflowPopoverForm();
            _overflowPopover.ItemSelected += OpenOverflowAccount;
        }
        _overflowPopover.ApplyTheme(_backgroundTheme);
        var anchor = QuotaTargetScreenBounds(_glassChipBounds);
        _overflowPopover.ShowFor(
            this,
            anchor,
            entries,
            _text.IsChinese,
            _scale,
            animateEntrance: toggle && _animationsEnabled,
            renderOnly: _renderOnly);
        if (_renderOnly) return;
        _popoverPinned = true;
        _popoverLeaveStarted = null;
        _popoverMouseWasDown = Control.MouseButtons != MouseButtons.None;
        _popoverEscapeWasDown = IsEscapeDown();
        _popoverStateTimer.Start();
    }

    private void RefreshOverflowPopover()
    {
        if (_overflowPopover is not { Visible: true, IsClosing: false }) return;
        var items = CurrentGlassItemsOrdered(out var rings);
        var showRouter = RouterCard is not null;
        var collapsed = CollapsedGlassPlan(rings, showRouter);
        if (collapsed.OverflowCount == 0)
        {
            HideOverflowPopover(immediate: true);
            return;
        }
        var expanded = GlassDockLayout.PlanExpanded(rings, _glassMaxRings, HasIntakeCard, showRouter, _dockBlockOrder);
        ShowOverflowAccounts(items, collapsed, expanded, toggle: false);
    }

    private void HideOverflowPopover() => HideOverflowPopover(immediate: false);

    private void HideOverflowPopover(bool immediate)
    {
        if (_overflowPopover is null) return;
        var wasVisible = _overflowPopover.Visible;
        _overflowPopover.HidePopover(immediate);
        if (wasVisible && _quotaPopover?.Visible != true && _pluginPopover?.Visible != true
            && _systemUsagePopover?.Visible != true && _codexAccountsPopover?.Visible != true)
        {
            _popoverPinned = false;
            _popoverStateTimer.Stop();
        }
    }

    private void OpenOverflowAccount(string id)
    {
        HideOverflowPopover(immediate: true);
        var item = CurrentGlassItemsOrdered(out _).FirstOrDefault(i => i.Id == id);
        if (item?.Card is { } card && item.Window is { } window)
        {
            var target = new MiniQuotaTarget(_glassChipBounds, card, window, null, item.Logo);
            ShowQuotaPopover(target, pinned: true);
            _overflowQuotaItem = id;
        }
        else if (item?.Plugin is { } plugin)
        {
            if (RequestPluginPopover(plugin.PluginId, QuotaTargetScreenBounds(_glassChipBounds), pinned: true, toggle: false)) return;
            HidePopovers();
            PluginActivated?.Invoke(this, plugin.PluginId);
        }
    }
}
