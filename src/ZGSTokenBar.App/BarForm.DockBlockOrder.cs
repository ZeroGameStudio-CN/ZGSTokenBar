using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

internal sealed partial class BarForm
{
    private readonly record struct DockBlockDrop(string? BeforeId, float GuideX);
    private readonly record struct DockBlockDrag(string Id, Point Start, bool Moved = false, DockBlockDrop? Drop = null);
    private DockBlockDrag? _dockBlockDrag;

    internal MiniDockBlockState[] GetDockBlockStates() =>
        CurrentGlassPlan().Blocks.Where(block => block.Bounds.Width > 0)
            .Select(block => new MiniDockBlockState(block.Id, new UiBounds(
                block.Bounds.X, block.Bounds.Y, block.Bounds.Width, block.Bounds.Height)))
            .ToArray();

    internal void SetDockBlockOrder(IReadOnlyList<string>? order)
    {
        var normalized = GlassDockBlockIds.Normalize(order);
        if (_dockBlockOrder.SequenceEqual(normalized, StringComparer.Ordinal)) return;
        FinishDockBlockDrag();
        _dockBlockOrder = normalized;
        _paintedDockPlan = null;
        _glassMotion.Reset();
        HidePopovers();
        Invalidate();
    }

    internal void AddDockBlockMoveItems(ContextMenuStrip menu, PointF location)
    {
        if (_paintedDockPlan is not { } plan || DockBlockAt(plan, location) is not { } id) return;
        var blocks = plan.Blocks.Where(block => block.Bounds.Width > 0).ToArray();
        if (blocks.Length < 2) return;
        var index = Array.FindIndex(blocks, block => block.Id == id);
        if (index > 0)
        {
            var before = blocks[index - 1].Id;
            menu.Items.Add(_text.IsChinese ? "区块左移" : "Move block left", null,
                (_, _) => DockBlockMoveRequested?.Invoke(id, before));
        }
        if (index + 1 < blocks.Length)
        {
            var before = index + 2 < blocks.Length ? blocks[index + 2].Id : null;
            menu.Items.Add(_text.IsChinese ? "区块右移" : "Move block right", null,
                (_, _) => DockBlockMoveRequested?.Invoke(id, before));
        }
        menu.Items.Add(new ToolStripSeparator());
    }

    private string? DockBlockAt(GlassDockPlan plan, PointF location)
    {
        foreach (var block in plan.Blocks)
            if (block.Bounds.Width > 0 && block.AtWidth(_paintedDockWidthDelta).Contains(location))
                return block.Id;
        return null;
    }

    private bool BeginDockBlockDrag(Point location)
    {
        if (_paintedDockPlan is not { } plan || plan.Blocks.Count(block => block.Bounds.Width > 0) < 2
            || DockBlockAt(plan, ToLogical(location)) is not { } id) return false;

        _dockBlockDrag = new DockBlockDrag(id, location);
        Capture = true;
        return true;
    }

    private bool DockBlockDragThresholdReached(DockBlockDrag drag, Point location)
    {
        var dragSize = SystemInformation.DragSize;
        return Math.Abs(location.X - drag.Start.X) >= Math.Max(dragSize.Width, Scale(6))
            || Math.Abs(location.Y - drag.Start.Y) >= Math.Max(dragSize.Height, Scale(6));
    }

    private void ContinueDockBlockDrag(DockBlockDrag drag, MouseEventArgs e)
    {
        if ((e.Button & MouseButtons.Left) == 0)
        {
            FinishDockBlockDrag();
            return;
        }
        if (!drag.Moved && !DockBlockDragThresholdReached(drag, e.Location)) return;

        var drop = FindDockBlockDrop(drag.Id, ToLogical(e.Location));
        _dockBlockDrag = drag with { Moved = true, Drop = drop };
        if (!drag.Moved)
        {
            HidePopovers();
            ClearHoverStateForTaskbarDrag();
            _lastDragClickAt = DateTime.MinValue;
            if (_dockBlockDrag is not null) Cursor = Cursors.SizeWE;
        }
        if (!drag.Moved || drag.Drop != drop) Invalidate();
    }

    private DockBlockDrop? FindDockBlockDrop(string id, PointF location)
    {
        if (_paintedDockPlan is not { } plan || location.X < 0 || location.Y < 0
            || location.X >= plan.Width + _paintedDockWidthDelta || location.Y >= plan.Height) return null;

        var foundSource = false;
        string? currentNextId = null;
        DockBlockDrop? insertion = null;
        var lastRight = 0f;
        foreach (var block in plan.Blocks)
        {
            if (block.Bounds.Width <= 0) continue;
            if (block.Id == id)
            {
                foundSource = true;
                continue;
            }
            if (foundSource) currentNextId ??= block.Id;
            var bounds = block.AtWidth(_paintedDockWidthDelta);
            if (insertion is null && location.X < bounds.Left + bounds.Width / 2f)
                insertion = new DockBlockDrop(block.Id, bounds.Left - GlassDockLayout.ModuleGap / 2f);
            lastRight = bounds.Right;
        }

        if (!foundSource || insertion?.BeforeId == currentNextId) return null;
        return insertion ?? new DockBlockDrop(null, lastRight + GlassDockLayout.ModuleGap / 2f);
    }

    private void FinishDockBlockDrag(Point? location = null)
    {
        if (_dockBlockDrag is not { } drag) return;
        _dockBlockDrag = null;
        if (Capture) Capture = false;
        if (!drag.Moved && location is { } point && !DockBlockDragThresholdReached(drag, point)) return;

        _lastDragClickAt = DateTime.MinValue;
        _suppressClickUntil = DateTime.UtcNow.AddMilliseconds(250);
        Cursor = Cursors.Default;
        Invalidate();
        if (location is { } release && FindDockBlockDrop(drag.Id, ToLogical(release)) is { } drop)
            DockBlockMoveRequested?.Invoke(drag.Id, drop.BeforeId);
    }
}
