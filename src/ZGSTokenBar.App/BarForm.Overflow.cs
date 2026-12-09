using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed partial class BarForm
{
    private (nint Window, Rectangle Row, Point Location)? _overflowReturnSeat;

    internal (string Mode, int Hidden) ConfigureGlassOverflow(bool? open)
    {
        CurrentGlassItemsOrdered(out var rings);
        var hidden = CollapsedGlassPlan(rings, RouterCard is not null).OverflowCount;
        if (open == true && hidden > 0 && !_glassExpanded && _overflowMenu is not { Visible: true }) ToggleGlassOverflow();
        if (open == false)
        {
            _overflowMenu?.Close();
            if (_glassExpanded) SetGlassExpanded(false, notify: true);
        }
        var mode = _overflowMenu is { Visible: true } ? "menu" : _glassExpanded ? "expanded" : "collapsed";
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
            var expanded = GlassDockLayout.PlanExpanded(rings, _glassMaxRings, HasIntakeCard, showRouter);
            if (!TryPrepareOverflowExpansion(new Size(Scale(expanded.Width), Scale(expanded.Height))))
            {
                ShowOverflowAccounts(items, collapsed, expanded);
                return;
            }
        }
        SetGlassExpanded(!_glassExpanded, notify: true);
    }

    private bool TryPrepareOverflowExpansion(Size size)
    {
        if (_lastPlacedRow is not { } track || !HasConfirmedTaskbarRowLayout
            || _taskbarRowKey != (track.TaskbarWindow, track.TaskbarBounds, track.TrayBounds)
            || !TaskbarEmbedding.TryGetScreenBounds(track.TaskbarWindow, out var row) || row != track.TaskbarBounds)
            return false;
        var overlay = !HasNativeTaskbarParent(track.TaskbarWindow);
        var bounds = ScreenBounds;
        if ((overlay && _taskbarRowOverlayFor != track.TaskbarWindow) || !row.Contains(bounds)) return false;
        if (TryGetSafeRowLocation(track, size, bounds.Location, bounds, overlay, out var next, out var reason))
        {
            // Move and size the same visible HWND together before updating the ring layout.
            return TaskbarPlacement.MoveAt(Handle, next, size);
        }

        if (reason != "no-clear-space" || !TaskbarPlacement.TryGetAdjacentLocation(track, size, bounds.Location, out _))
            return false;
        _overflowReturnSeat = (track.TaskbarWindow, row, bounds.Location);
        return true;
    }

    private void ShowOverflowAccounts(GlassItem[] items, GlassDockPlan collapsed, GlassDockPlan expanded)
    {
        if (_overflowMenu is { Visible: true }) { _overflowMenu.Close(); return; }
        HidePopovers();
        _overflowMenu?.Dispose();
        var menu = new ContextMenuStrip
        {
            AccessibleName = _text.IsChinese ? "隐藏的账号" : "Hidden accounts",
            ShowImageMargin = false,
            ShowCheckMargin = false,
        };
        _overflowMenu = menu;
        var visible = collapsed.Visible.ToHashSet(ReferenceEqualityComparer.Instance);
        var byRing = new Dictionary<GlassDockRing, GlassItem>(ReferenceEqualityComparer.Instance);
        foreach (var item in items) byRing[item.Ring] = item;
        foreach (var ring in expanded.Visible)
        {
            if (visible.Contains(ring)) continue;
            var item = byRing[ring];
            var value = ring.RemainingPercent is null && ring.BalanceText is { } balance
                ? balance : GlassDockLayout.PercentText(ring.RemainingPercent);
            var account = ring.AccountLabel;
            var label = string.IsNullOrWhiteSpace(account) || account == item.Name ? item.Name : $"{item.Name} · {account}";
            menu.Items.Add($"{label.Replace("&", "&&")}   {value}", null, (_, _) => OpenOverflowAccount(item.Id));
        }
        if (menu.Items.Count == 0 || _renderOnly) return;
        var anchor = QuotaTargetScreenBounds(_glassChipBounds);
        var area = Screen.FromRectangle(anchor).WorkingArea;
        var above = anchor.Top - area.Top >= area.Bottom - anchor.Bottom;
        menu.Show(new Point(anchor.Left, above ? anchor.Top : anchor.Bottom),
            above ? ToolStripDropDownDirection.AboveRight : ToolStripDropDownDirection.BelowRight);
    }

    private void OpenOverflowAccount(string id)
    {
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
