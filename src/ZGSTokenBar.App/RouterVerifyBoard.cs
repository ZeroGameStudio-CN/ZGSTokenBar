using System.ComponentModel;

namespace ZGSTokenBar.App;

/// <summary>One stable target per slot. Hover for diagnostics, click to filter.</summary>
internal sealed class RouterVerifyBoard : Control
{
    private readonly Dictionary<(float Pixels, FontStyle Style), Font> _fonts = [];
    private float _fontScale;

    private Font Face(float pixels, FontStyle style = FontStyle.Regular)
    {
        var scale = RouterVisualGeometry.Scale(this);
        if (Math.Abs(scale - _fontScale) > .001f)
        {
            ClearFonts();
            _fontScale = scale;
        }
        var key = (pixels, style);
        if (!_fonts.TryGetValue(key, out var font))
        {
            font = new Font("Microsoft YaHei UI", pixels * scale, style, GraphicsUnit.Pixel);
            _fonts.Add(key, font);
        }
        return font;
    }

    private void ClearFonts()
    {
        foreach (var font in _fonts.Values) font.Dispose();
        _fonts.Clear();
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) ClearFonts();
        base.Dispose(disposing);
    }
    private const int SlotsPerRow = 4;
    private int _hot = -1, _focus;
    private string _tooltip = "";
    private RouterVisualPalette _palette = new(RouterVisualPalette.PanelCanvas);

    internal event EventHandler<bool>? PointerTooltipChanged;
    internal event EventHandler<RouterVerifySlotView>? InspectSlotQueueRequested;

    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterVerifyOverviewModel Model { get; private set; } = RouterVerifyOverviewModel.Empty;
    internal string PointerTooltip => _tooltip;
    private int Rows => Math.Max(1, (Model.Slots.Count + SlotsPerRow - 1) / SlotsPerRow);
    internal int DesiredLogicalHeight => 32 * Rows;

    internal RouterVerifyBoard()
    {
        AccessibleName = "验证池";
        Margin = Padding.Empty;
        TabStop = true;
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint
            | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw | ControlStyles.Selectable, true);
    }

    internal void ApplyPalette(RouterVisualPalette palette)
    {
        _palette = palette;
        Invalidate();
    }

    internal void Update(RouterVerifyOverviewModel model)
    {
        Model = model;
        _focus = Math.Clamp(_focus, 0, Math.Max(0, model.Slots.Count - 1));
        AccessibleDescription = model.Available ? model.AccessibleSummary() : "验证池未连接";
        if (IsHandleCreated && Visible && ClientRectangle.Contains(PointToClient(Cursor.Position)))
            Track(PointToClient(Cursor.Position));
        Invalidate();
    }

    private RectangleF SlotBounds(int index)
    {
        if (index < 0 || index >= Model.Slots.Count) return RectangleF.Empty;
        var scale = RouterVisualGeometry.Scale(this);
        var start = 68f * scale;
        var end = Model.Queued > 0 || Model.Blocked > 0 ? 90f * scale : 0;
        var width = Math.Max(1f, Width - start - end) / Math.Min(SlotsPerRow, Model.Slots.Count);
        var height = (float)Height / Rows;
        return new(start + index % SlotsPerRow * width, index / SlotsPerRow * height, width, height);
    }

    internal RectangleF GetSlotRowBounds(string id)
    {
        for (int i = 0; i < Model.Slots.Count; i++)
            if (Model.Slots[i].SlotId == id) return SlotBounds(i);
        return RectangleF.Empty;
    }

    private int Hit(Point point)
    {
        for (var i = 0; i < Model.Slots.Count; i++) if (SlotBounds(i).Contains(point)) return i;
        return -1;
    }

    private void Track(Point point)
    {
        var index = Hit(point);
        var changed = index != _hot;
        var tip = index >= 0 ? RouterVerifyOverviewModel.SlotTooltip(Model.Slots[index]) : Model.SummaryTooltip();
        if (!changed && tip == _tooltip) return;
        _hot = index;
        _tooltip = tip;
        Cursor = index < 0 ? Cursors.Default : Cursors.Hand;
        PointerTooltipChanged?.Invoke(this, changed);
        if (changed) Invalidate();
    }

    protected override void OnMouseMove(MouseEventArgs e) { base.OnMouseMove(e); Track(e.Location); }
    protected override void OnMouseLeave(EventArgs e)
    {
        base.OnMouseLeave(e);
        _hot = -1; _tooltip = ""; Cursor = Cursors.Default;
        PointerTooltipChanged?.Invoke(this, true);
        Invalidate();
    }

    protected override void OnMouseClick(MouseEventArgs e)
    {
        base.OnMouseClick(e);
        var index = Hit(e.Location);
        if (e.Button == MouseButtons.Left && index >= 0) InspectSlotQueueRequested?.Invoke(this, Model.Slots[index]);
    }

    protected override bool IsInputKey(Keys keyData) =>
        keyData is Keys.Left or Keys.Right or Keys.Up or Keys.Down || base.IsInputKey(keyData);
    protected override void OnGotFocus(EventArgs e) { base.OnGotFocus(e); Invalidate(); }
    protected override void OnLostFocus(EventArgs e) { base.OnLostFocus(e); Invalidate(); }
    protected override void OnKeyDown(KeyEventArgs e)
    {
        base.OnKeyDown(e);
        if (Model.Slots.Count == 0) return;
        var step = e.KeyCode switch { Keys.Left => -1, Keys.Right => 1, Keys.Up => -SlotsPerRow, Keys.Down => SlotsPerRow, _ => 0 };
        if (step != 0) _focus = Math.Clamp(_focus + step, 0, Model.Slots.Count - 1);
        else if (e.KeyCode is Keys.Space or Keys.Enter) InspectSlotQueueRequested?.Invoke(this, Model.Slots[_focus]);
        else return;
        e.SuppressKeyPress = true;
        Invalidate();
    }

    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics;
        var s = RouterVisualGeometry.Scale(this);
        g.Clear(Parent?.BackColor ?? _palette.Surface);
        UiPaint.PrepareQuality(g);
        var flags = MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis;
        TextRenderer.DrawText(g, "验证池", Face(11.5f, FontStyle.Bold),
            new Rectangle(0, 0, (int)(63 * s), Height), UiTokens.TextStrong, flags);
        for (var i = 0; i < Model.Slots.Count; i++)
        {
            var slot = Model.Slots[i];
            var rect = SlotBounds(i);
            var accent = RouterVerifyOverviewModel.PillAccent(slot);
            var focused = Focused && ShowFocusCues && i == _focus;
            if (i == _hot || focused)
                UiPaint.CardShell(g, RectangleF.Inflate(rect, -2 * s, -2 * s), _palette.ElevatedRowHover,
                    focused ? UiTokens.Accent : _palette.SubtleBorder, 5 * s);
            var cy = rect.Top + rect.Height / 2;
            using var dot = new SolidBrush(accent);
            g.FillEllipse(dot, rect.Left + 8 * s, cy - 3 * s, 6 * s, 6 * s);
            var text = RouterVerifyOverviewModel.PillLabel(slot);
            var important = slot.State is "dirty_blocked" or "offline" or "leased" or "reclaiming";
            var box = Rectangle.Round(RectangleF.FromLTRB(rect.Left + 19 * s, rect.Top, rect.Right - 2 * s, rect.Bottom));
            TextRenderer.DrawText(g, text, Face(11.5f, important ? FontStyle.Bold : FontStyle.Regular), box,
                important ? accent : UiTokens.TextSecondary, flags);
        }
        var summary = Model.Blocked > 0 ? $"阻塞 {Model.Blocked}" : Model.Queued > 0 ? $"等候 {Model.Queued}"
            : Model.Slots.Count == 0 ? "暂无槽位" : "";
        if (summary.Length > 0)
            TextRenderer.DrawText(g, summary, Face(11), new Rectangle(Width - (int)(90 * s), 0, (int)(90 * s), Height),
                Model.Blocked > 0 ? UiTokens.Negative : UiTokens.Muted, flags | TextFormatFlags.Right);
        base.OnPaint(e);
    }
}
