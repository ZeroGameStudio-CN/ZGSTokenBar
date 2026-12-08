using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

internal sealed partial class BarForm
{
    internal MiniDockBlockState[] GetDockBlockStates() =>
        CurrentGlassPlan().Blocks.Where(block => block.Bounds.Width > 0)
            .Select(block => new MiniDockBlockState(block.Id, new UiBounds(
                block.Bounds.X, block.Bounds.Y, block.Bounds.Width, block.Bounds.Height)))
            .ToArray();

    internal void SetDockBlockOrder(IReadOnlyList<string>? order)
    {
        var normalized = GlassDockBlockIds.Normalize(order);
        if (_dockBlockOrder.SequenceEqual(normalized, StringComparer.Ordinal)) return;
        _dockBlockOrder = normalized;
        _paintedDockPlan = null;
        _glassMotion.Reset();
        HidePopovers();
        Invalidate();
    }

    internal void AddDockBlockMoveItems(ContextMenuStrip menu, PointF location)
    {
        if (_paintedDockPlan is not { } plan) return;
        var blocks = plan.Blocks.Where(block => block.Bounds.Width > 0).ToArray();
        if (blocks.Length < 2) return;
        var index = Array.FindIndex(blocks, block => block.AtWidth(_paintedDockWidthDelta).Contains(location));
        if (index < 0) return;

        var id = blocks[index].Id;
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
}
