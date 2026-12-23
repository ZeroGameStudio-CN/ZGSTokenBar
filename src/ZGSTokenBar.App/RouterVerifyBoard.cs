using System.ComponentModel;
using ZGSTokenBar.Plugin.Router;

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
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal string? SelectedSlotId
    {
        get;
        set
        {
            if (field == value) return;
            var previous = field;
            field = value;
            for (var i = 0; i < Model.Slots.Count; i++)
                if (Model.Slots[i].SlotId == previous || Model.Slots[i].SlotId == value)
                    Invalidate(Rectangle.Ceiling(SlotBounds(i)));
        }
    }
    internal string PointerTooltip => _tooltip;
    private int Rows => Math.Max(1, (Model.Slots.Count + SlotsPerRow - 1) / SlotsPerRow);
    internal int DesiredLogicalHeight => 40 * Rows;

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
        var previous = Model;
        Model = model;
        _focus = Math.Clamp(_focus, 0, Math.Max(0, model.Slots.Count - 1));
        AccessibleDescription = model.Available
            ? model.AccessibleSummary()
            : model.ObservationState == VerifyObservationState.Loading ? "验证池同步中" : "验证池暂不可用";
        if (IsHandleCreated && Visible && ClientRectangle.Contains(PointToClient(Cursor.Position)))
            Track(PointToClient(Cursor.Position), refreshed: true);
        if (previous.Available != model.Available || previous.ObservationState != model.ObservationState
            || previous.Slots.Count != model.Slots.Count
            || previous.Queued != model.Queued || previous.Blocked != model.Blocked
            || previous.Pool?.Limit != model.Pool?.Limit || previous.Pool?.Pressure != model.Pool?.Pressure)
        {
            Invalidate();
            return;
        }
        for (var i = 0; i < model.Slots.Count; i++)
        {
            var old = previous.Slots[i];
            var slot = model.Slots[i];
            if (old.State != slot.State || RouterVerifyOverviewModel.IsStandby(old) != RouterVerifyOverviewModel.IsStandby(slot))
            {
                // State and standby also affect the availability label on the right.
                Invalidate();
                return;
            }
            if (old.SlotId != slot.SlotId || old.ShortLabel != slot.ShortLabel || old.EditorMode != slot.EditorMode
                || old.EditorModeActive != slot.EditorModeActive
                || old.ActiveSubmission != slot.ActiveSubmission || slot.ActiveSubmission?.StartedAt is > 0)
                Invalidate(Rectangle.Ceiling(SlotBounds(i)));
        }
    }

    private RectangleF SlotBounds(int index)
    {
        if (index < 0 || index >= Model.Slots.Count) return RectangleF.Empty;
        var scale = RouterVisualGeometry.Scale(this);
        var start = 62f * scale;
        var end = 70f * scale;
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

    private void Track(Point point, bool refreshed = false)
    {
        var index = Hit(point);
        var changed = index != _hot;
        if (!changed && !refreshed && _tooltip.Length > 0) return;
        var tip = index >= 0 ? RouterVerifyOverviewModel.SlotTooltip(Model.Slots[index]) : Model.SummaryTooltip();
        if (!changed && tip == _tooltip) return;
        _hot = index;
        _tooltip = tip;
        Cursor = index < 0 ? Cursors.Help : Cursors.Hand;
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
        var degraded = Model.ObservationState is VerifyObservationState.Stale or VerifyObservationState.Delayed or VerifyObservationState.Unavailable;
        var headingHeight = Model.Pool is { Limit: > 0 } && !degraded ? Height / 2 : Height;
        TextRenderer.DrawText(g, "验证池", Face(11.5f, FontStyle.Bold),
            new Rectangle(0, 0, (int)(62 * s), headingHeight), UiTokens.TextStrong, flags);
        if (Model.Pool is { Limit: > 0 } policy && !degraded)
            TextRenderer.DrawText(g, $"上限 {policy.Limit}", Face(10.5f),
                new Rectangle(0, headingHeight, (int)(62 * s), Height - headingHeight),
                policy.Pressure is "cpu" or "memory" ? UiTokens.Warning : UiTokens.TextSecondary, flags);

        if (!Model.Available && Model.Slots.Count == 0)
        {
            var placeholderText = Model.ObservationState == VerifyObservationState.Loading
                ? "正在同步槽位状态…"
                : "验证池暂不可用 · 等待重新同步";
            var placeholderColor = Model.ObservationState == VerifyObservationState.Loading
                ? UiTokens.Muted
                : UiTokens.Warning;
            TextRenderer.DrawText(g, placeholderText, Face(11f),
                new Rectangle((int)(62 * s), 0, Math.Max(1, Width - (int)(62 * s)), Height),
                placeholderColor, flags);
            base.OnPaint(e);
            return;
        }

        for (var i = 0; i < Model.Slots.Count; i++)
        {
            var slot = Model.Slots[i];
            var rect = SlotBounds(i);
            var accent = RouterVerifyOverviewModel.PillAccent(slot);
            var focused = Focused && ShowFocusCues && i == _focus;
            var selected = slot.SlotId == SelectedSlotId;
            UiPaint.ActionSurface(g, RectangleF.Inflate(rect, -2 * s, -4 * s),
                BackColor, s, i == _hot, selected, focused, outlined: true);
            var cy = rect.Top + rect.Height / 2;
            using var dot = new SolidBrush(accent);
            g.FillEllipse(dot, rect.Left + 8 * s, cy - 3 * s, 6 * s, 6 * s);
            var text = RouterVerifyOverviewModel.PillLabel(slot);
            var elapsed = Model.ObservationState is VerifyObservationState.Fresh or VerifyObservationState.Delayed
                ? RouterVerifyOverviewModel.FormatElapsed(slot.ActiveSubmission?.StartedAt, DateTimeOffset.UtcNow)
                : "";
            if (elapsed.Length > 0) text += "  " + elapsed;
            var important = slot.State is "dirty_blocked" or "offline" or "leased" or "reclaiming";
            var box = Rectangle.Round(RectangleF.FromLTRB(rect.Left + 19 * s, rect.Top, rect.Right - 2 * s, rect.Bottom));
            TextRenderer.DrawText(g, text, Face(11.5f, important ? FontStyle.Bold : FontStyle.Regular), box,
                important ? accent : UiTokens.TextSecondary, flags);
        }

        var side = (int)(70 * s);
        if (degraded)
        {
            var badge = Model.ObservationState switch
            {
                VerifyObservationState.Stale => "数据过期",
                VerifyObservationState.Delayed => "更新延迟",
                _ => "暂不可用",
            };
            var badgeColor = Model.ObservationState == VerifyObservationState.Stale ? UiTokens.Negative : UiTokens.Warning;
            var sub = Model.Queued > 0 ? $"上次排队 {Model.Queued}" : "只读保留";
            var half = Height / 2;
            TextRenderer.DrawText(g, badge, Face(10.5f, FontStyle.Bold), new Rectangle(Width - side, 0, side, half),
                badgeColor, flags | TextFormatFlags.Right);
            TextRenderer.DrawText(g, sub, Face(10f), new Rectangle(Width - side, Height - half, side, half),
                UiTokens.Muted, flags | TextFormatFlags.Right);
            base.OnPaint(e);
            return;
        }

        var standby = Model.Slots.Count(RouterVerifyOverviewModel.IsStandby);
        var ready = Model.Slots.Count(slot => slot.State == "clean" && !RouterVerifyOverviewModel.IsStandby(slot));
        var availability = Model.Slots.Count > standby ? $"就绪 {ready}/{Model.Slots.Count - standby}" : "";
        if (Model.Blocked > 0 && Model.Queued > 0) availability = $"阻塞 {Model.Blocked}";
        var status = Model.Queued > 0 ? $"等候 {Model.Queued}" : Model.Blocked > 0 ? $"阻塞 {Model.Blocked}"
            : Model.Slots.Count == 0 ? "暂无槽位" : "";
        var line = status.Length > 0 && availability.Length > 0 ? Height / 2 : Height;
        if (availability.Length > 0)
            TextRenderer.DrawText(g, availability, Face(10.5f), new Rectangle(Width - side, 0, side, line),
                Model.Blocked > 0 && Model.Queued > 0 ? UiTokens.Negative : UiTokens.TextSecondary, flags | TextFormatFlags.Right);
        if (status.Length > 0)
            TextRenderer.DrawText(g, status, Face(10.5f), new Rectangle(Width - side, Height - line, side, line),
                Model.Queued > 0 ? UiTokens.Warning : Model.Blocked > 0 ? UiTokens.Negative : UiTokens.Muted, flags | TextFormatFlags.Right);
        base.OnPaint(e);
    }
}
