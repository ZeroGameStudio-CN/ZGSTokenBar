using System.ComponentModel;
using System.Drawing.Drawing2D;
using System.Text.Json;
using ZGSTokenBar.Plugin.Router;

namespace ZGSTokenBar.App;

// Presentation primitives for the Router monitor panel.
internal sealed record RouterVisualPalette(Color Background)
{
    /// <summary>Calibrated Level-0 canvas behind Router cards so Level-1 cards float crisply.</summary>
    internal static readonly Color PanelCanvas = Color.FromArgb(16, 18, 25);
    internal Color Surface => UiTokens.Surface(Background);
    internal Color ElevatedRow => UiTokens.Mix(Surface, Color.White, .038f);
    internal Color ElevatedRowHover => UiTokens.Mix(Surface, Color.White, .068f);
    internal Color InsetWell => UiTokens.Mix(Background, Color.Black, .14f);
    internal Color SubtleBorder => UiTokens.Mix(Surface, Color.White, .095f);
    internal Color Input => UiTokens.Input(Background);
    internal Color Border => UiTokens.Border(Background);
    internal Color Text => UiTokens.Text;
    internal Color Muted => UiTokens.Muted;
    internal Color Accent => UiTokens.Accent;
    internal static Color Mix(Color first, Color second, float amount) => UiTokens.Mix(first, second, amount);
    internal static Color State(string? tone) => UiTokens.State(tone);
}

internal static class RouterVisualGeometry
{
    internal static GraphicsPath Rounded(RectangleF bounds, float radius) => UiPaint.RoundedPath(bounds, radius);
    internal const float LogicalFontPixels = 11f;
    internal static float Scale(Control control) => Math.Max(1, control.Font.Unit == GraphicsUnit.Pixel
        ? control.Font.Size / LogicalFontPixels : control.Font.SizeInPoints * 96 / 72 / LogicalFontPixels);
}

internal enum RouterButtonKind { Quiet, Primary, Link }
internal enum RouterButtonIcon { None, Refresh, Pin, Close, Previous, Next, Top, Up, Down, More, Filter, Export }

internal sealed class RouterButton : Button
{
    private bool _hovered, _selected;
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterVisualPalette Palette { get; set; } = new(RouterVisualPalette.PanelCanvas);
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterButtonKind Kind { get; set; }
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterButtonIcon Icon { get; set; }
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal bool Selected { get => _selected; set { if (_selected != value) { _selected = value; Invalidate(); } } }
    internal bool IconOnly => Icon != RouterButtonIcon.None;
    internal RouterButton()
    {
        FlatStyle = FlatStyle.Flat; FlatAppearance.BorderSize = 0;
        AutoSize = true; Height = 26; Margin = new Padding(2, 0, 2, 0); Cursor = Cursors.Hand;
        SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
    }
    public override Size GetPreferredSize(Size proposedSize)
    {
        var s = RouterVisualGeometry.Scale(this);
        var height = (int)Math.Round(UiTokens.RowHeight * s);
        if (IconOnly) return new(height, height);
        var width = TextRenderer.MeasureText(Text, Font).Width + 16 * s;
        return new((int)Math.Ceiling(width), height);
    }
    protected override void OnMouseEnter(EventArgs e) { _hovered = true; Invalidate(); base.OnMouseEnter(e); }
    protected override void OnMouseLeave(EventArgs e) { _hovered = false; Invalidate(); base.OnMouseLeave(e); }
    protected override void OnEnabledChanged(EventArgs e) { Invalidate(); base.OnEnabledChanged(e); }
    protected override void OnGotFocus(EventArgs e) { Invalidate(); base.OnGotFocus(e); }
    protected override void OnLostFocus(EventArgs e) { Invalidate(); base.OnLostFocus(e); }
    protected override void OnPaint(PaintEventArgs e)
    {
        var g = e.Graphics; var s = RouterVisualGeometry.Scale(this);
        var surface = Parent?.BackColor ?? Palette.Background;
        g.Clear(surface); g.SmoothingMode = SmoothingMode.AntiAlias;
        var accent = Palette.Accent;
        var emphasized = _selected || Kind == RouterButtonKind.Primary;
        UiPaint.ActionSurface(g, RectangleF.Inflate(ClientRectangle, -s / 2, -s / 2), surface, s,
            _hovered && Enabled, emphasized, Focused && ShowFocusCues, Enabled && Kind == RouterButtonKind.Link);
        var ink = !Enabled ? Color.FromArgb(104, 117, 135)
            : _selected ? UiTokens.TextStrong
            : Kind is RouterButtonKind.Primary or RouterButtonKind.Link ? accent
            : _hovered ? UiTokens.TextStrong : Palette.Text;
        if (!IconOnly)
        {
            TextRenderer.DrawText(g, Text, Font, ClientRectangle, ink,
                TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.EndEllipsis | TextFormatFlags.NoPadding);
        }
        else DrawIcon(g, ink, s);
    }
    private void DrawIcon(Graphics g, Color color, float s)
    {
        var state = g.Save(); g.TranslateTransform(Width / 2f, Height / 2f); g.ScaleTransform(s, s);
        using var pen = new Pen(color, 1.45f) { StartCap = LineCap.Round, EndCap = LineCap.Round, LineJoin = LineJoin.Round };
        switch (Icon)
        {
            case RouterButtonIcon.Refresh:
                g.DrawArc(pen, -5, -5, 10, 10, 40, 280); g.DrawLines(pen, [new PointF(1, -6), new PointF(5, -5), new PointF(5, -1)]); break;
            case RouterButtonIcon.Close:
                g.DrawLine(pen, -4, -4, 4, 4); g.DrawLine(pen, -4, 4, 4, -4); break;
            case RouterButtonIcon.Pin:
                g.DrawLines(pen, [new PointF(-3, -6), new PointF(3, -6), new PointF(3, -1), new PointF(5, 2), new PointF(-5, 2), new PointF(-3, -1), new PointF(-3, -6)]);
                g.DrawLine(pen, 0, 2, 0, 7); break;
            case RouterButtonIcon.Previous: g.DrawLines(pen, [new PointF(2, -4), new PointF(-2, 0), new PointF(2, 4)]); break;
            case RouterButtonIcon.Next: g.DrawLines(pen, [new PointF(-2, -4), new PointF(2, 0), new PointF(-2, 4)]); break;
            case RouterButtonIcon.More:
                using (var dot = new SolidBrush(color)) for (var i = -1; i <= 1; i++) g.FillEllipse(dot, i * 5 - 1, -1, 2, 2); break;
            case RouterButtonIcon.Filter:
                g.DrawLine(pen, -6, -4, 6, -4); g.DrawLine(pen, -4, 0, 4, 0); g.DrawLine(pen, -1, 4, 1, 4); break;
            case RouterButtonIcon.Export:
                g.DrawLine(pen, 0, -6, 0, 2); g.DrawLines(pen, [new PointF(-3, -1), new PointF(0, 2), new PointF(3, -1)]);
                g.DrawLines(pen, [new PointF(-5, 2), new PointF(-5, 6), new PointF(5, 6), new PointF(5, 2)]); break;
            default:
                var sign = Icon == RouterButtonIcon.Down ? -1 : 1;
                g.DrawLine(pen, 0, -4 * sign, 0, 5 * sign);
                g.DrawLines(pen, [new PointF(-4, 0), new PointF(0, -4 * sign), new PointF(4, 0)]);
                if (Icon == RouterButtonIcon.Top) g.DrawLine(pen, -5, -7, 5, -7);
                break;
        }
        g.Restore(state);
    }
}

internal sealed class RouterStatusBadge : Control
{
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal Color Accent { get; set { if (field != value) { field = value; Invalidate(); } } } = RouterVisualPalette.State(null);
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterVisualPalette Palette { get; set; } = new(Color.FromArgb(9, 11, 15));
    internal RouterStatusBadge() { AutoSize = true; Height = 25; SetStyle(ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.AllPaintingInWmPaint, true); }
    public override Size GetPreferredSize(Size proposedSize)
    { var s = RouterVisualGeometry.Scale(this); var size = UiPaint.PillSize(Text, Font, s, dot: true); return new((int)Math.Ceiling(size.Width), (int)(25 * s)); }
    protected override void OnTextChanged(EventArgs e) { base.OnTextChanged(e); Size = GetPreferredSize(Size.Empty); Invalidate(); }
    protected override void OnPaint(PaintEventArgs e)
    {
        var s = RouterVisualGeometry.Scale(this);
        var surface = Parent?.BackColor ?? Palette.Background;
        e.Graphics.Clear(surface);
        UiPaint.Pill(e.Graphics, new RectangleF(0, 0, Width - 1, Height - 1), Text, Font, Accent, surface, s, dot: true);
    }
}

/// <summary>Monitor panel header: the same icon tile and title as the hover preview.</summary>
internal sealed class MonitorBrandMark : Control
{
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal string State { get; set { if (field != value) { field = value; Invalidate(); } } } = "idle";
    internal MonitorBrandMark(string title = "Router")
    {
        SetStyle(ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.AllPaintingInWmPaint | ControlStyles.SupportsTransparentBackColor, true);
        Text = AccessibleName = title;
    }
    protected override void OnPaint(PaintEventArgs e)
    {
        var s = RouterVisualGeometry.Scale(this);
        var g = e.Graphics;
        g.Clear(Parent?.BackColor ?? UiTokens.CardSurface);
        UiPaint.PrepareQuality(g);
        var tile = new RectangleF(1 * s, (Height - 24 * s) / 2, 24 * s, 24 * s);
        using (var fill = new SolidBrush(Color.White.WithAlpha(10))) UiPaint.FillRounded(g, fill, tile, UiTokens.RadiusControl * s);
        var tone = State is "cleanup" ? "warning" : State is "attention" ? "failed" : State is "idle" or "offline" or "unknown" ? "idle" : State;
        var icon = RectangleF.Inflate(tile, -3 * s, -3 * s);
        RouterCardRenderer.DrawRouterGlyph(g, icon, State, UiTokens.State(tone));
        using var title = new Font("Segoe UI", UiTokens.FontTitle * s, FontStyle.Bold, GraphicsUnit.Pixel);
        using var brush = new SolidBrush(UiTokens.TextStrong);
        UiPaint.Text(g, Text, title, brush, new RectangleF(tile.Right + 8 * s, 0, Width - tile.Right - 8 * s, Height), StringAlignment.Near);
    }
}

internal sealed class RouterSurface : Panel
{
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterVisualPalette Palette { get; set; } = new(Color.FromArgb(9, 11, 15));
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal bool Input { get; set; }
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal bool Featured { get; set; }
    internal Color Fill => Input ? Palette.ElevatedRow
        : Featured ? RouterVisualPalette.Mix(Palette.Surface, Palette.Accent, .035f) : Palette.Background;

    internal RouterSurface() { DoubleBuffered = true; }
    internal static RouterSurface Section(string title, bool featured = false) => new()
    {
        Dock = DockStyle.Fill, Margin = new(0, 0, 0, 9), Padding = new(11, 7, 11, 8),
        Featured = featured, AccessibleName = title, AccessibleRole = AccessibleRole.Grouping,
    };
    protected override void OnPaintBackground(PaintEventArgs e)
    {
        e.Graphics.Clear(Parent?.BackColor ?? Palette.Background);
        if (Featured || Input)
        {
            UiPaint.CardShell(e.Graphics, new RectangleF(.5f, .5f, Width - 1, Height - 1), Fill,
                Featured ? Palette.Accent.WithAlpha(58) : Palette.SubtleBorder, UiTokens.RadiusCard * RouterVisualGeometry.Scale(this));
            return;
        }
        using var hairline = new Pen(Palette.SubtleBorder);
        e.Graphics.DrawLine(hairline, Padding.Left, 0, Width - Padding.Right, 0);
    }
}

internal sealed class RouterGrid : DataGridView
{
    private int _wheelRemainder;
    internal event EventHandler<int>? PageRequested;
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal string EmptyTitle { get; set; } = "队列为空";
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal string EmptyDetail { get; set; } = "新的任务会显示在这里";
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterVisualPalette Palette { get; set; } = new(Color.FromArgb(9, 11, 15));
    internal RouterGrid() { DoubleBuffered = true; }

    internal int HoveredRow { get; private set; } = -1;

    private UiHints? _hints;

    internal void BindHints(UiHints hints)
    {
        ShowCellToolTips = false;
        _hints = hints;
        hints.Set(this, "");
    }

    internal static string CellHint(DataGridViewCell cell)
    {
        var tip = cell.ToolTipText;
        if (tip.Length == 0) return "";
        var column = cell.OwningColumn!;
        if (column.Name == "project") return "";
        if (column.Name == "source") tip = RouterTaskPresentation.Source(tip);
        if (column.Name is "task" or "source" or "createdLocal" or "elapsed" or "state")
        {
            var text = cell.FormattedValue?.ToString() ?? "";
            if ((column.Name == "task" || text == tip) && cell.PreferredSize.Width <= column.Width) return "";
            if (column.Name == "task") return cell.Value?.ToString() ?? "";
        }
        return tip;
    }

    protected override void OnCellMouseEnter(DataGridViewCellEventArgs e)
    {
        base.OnCellMouseEnter(e);
        if (_hints is null || e.RowIndex < 0 || e.ColumnIndex < 0) return;
        var hint = CellHint(this[e.ColumnIndex, e.RowIndex]);
        _hints.Set(this, hint);
        Cursor = hint.Length > 0 ? Cursors.Help : Cursors.Default;
        if (Columns[e.ColumnIndex].Name == "project")
        {
            HoveredRow = e.RowIndex;
            Cursor = Cursors.Hand;
            InvalidateCell(e.ColumnIndex, e.RowIndex);
        }
    }

    protected override void OnCellMouseLeave(DataGridViewCellEventArgs e)
    {
        base.OnCellMouseLeave(e);
        if (_hints is null) return;
        _hints.Hide();
        Cursor = Cursors.Default;
        if (HoveredRow < 0) return;
        HoveredRow = -1;
        if (e.RowIndex >= 0 && e.RowIndex < RowCount) InvalidateCell(e.ColumnIndex, e.RowIndex);
    }

    private readonly Dictionary<DataGridViewColumn, int> _fixedWidths = [];
    private bool _fitColumns, _fitting;
    private int _fittedWidth;

    // Size once from the existing column weights. Native Fill otherwise redistributes
    // every other column after each individual visibility, order or width change.
    internal void SetColumnLayout(float scale, params (string Name, int LogicalWidth)[] fixedWidths)
    {
        AutoSizeColumnsMode = DataGridViewAutoSizeColumnsMode.None;
        _fixedWidths.Clear();
        foreach (var (name, width) in fixedWidths)
            _fixedWidths[Columns[name]!] = (int)Math.Round(width * scale);
        _fitColumns = true;
        _fittedWidth = 0;
        FitColumns();
    }

    protected override void OnSizeChanged(EventArgs e)
    {
        base.OnSizeChanged(e);
        if (_fitColumns) FitColumns();
    }

    private void FitColumns()
    {
        int width = ClientSize.Width;
        if (_fitting || width <= 0 || width == _fittedWidth || IsDisposed || Disposing) return;
        _fitting = true;
        try
        {
            var columns = Columns.Cast<DataGridViewColumn>().Where(c => c.Visible).OrderBy(c => c.DisplayIndex).ToArray();
            var remaining = width - _fixedWidths.Values.Sum();
            var weight = columns.Where(c => !_fixedWidths.ContainsKey(c)).Sum(c => c.FillWeight);
            var min = columns.Where(c => !_fixedWidths.ContainsKey(c)).Sum(c => c.MinimumWidth);
            if (remaining < min) return;
            foreach (var column in columns)
            {
                if (!_fixedWidths.TryGetValue(column, out var pixels))
                {
                    min -= column.MinimumWidth;
                    pixels = Math.Clamp((int)Math.Round(remaining * column.FillWeight / weight), column.MinimumWidth, remaining - min);
                    weight -= column.FillWeight;
                    remaining -= pixels;
                }
                if (column.Width != pixels) column.Width = pixels;
            }
            _fittedWidth = width;
        }
        finally { _fitting = false; }
    }

    // Keep native rows and selection when a new page replaces the old one. Never select
    // the same-looking request from a different scope just because its short id matches.
    internal void BindRows(IReadOnlyList<JsonElement> items, string selectedId,
        Action<DataGridViewRow, JsonElement> bind)
    {
        SuspendLayout();
        try
        {
            for (var i = 0; i < items.Count; i++)
            {
                var data = items[i];
                var row = Rows[i < RowCount ? i : Rows.Add()];
                if (row.Tag is not JsonElement old || !JsonElement.DeepEquals(old, data))
                {
                    bind(row, data);
                    row.Tag = data;
                }
                var select = selectedId.Length != 0 && RouterJson.Text(data, "id") == selectedId;
                if (row.Selected != select) row.Selected = select;
            }
            while (RowCount > items.Count) Rows.RemoveAt(RowCount - 1);
            if (selectedId.Length == 0 && CurrentCell is not null) CurrentCell = null;
        }
        finally { ResumeLayout(true); }
    }

    internal static void SetCell(DataGridViewCell cell, string value, string? tip = null)
    {
        if (!Equals(cell.Value, value)) cell.Value = value;
        if (tip is not null && cell.ToolTipText != tip) cell.ToolTipText = tip;
    }

    internal void ApplyPalette(RouterVisualPalette palette, Color surface, float scale)
    {
        Palette = palette;
        BackgroundColor = surface;
        GridColor = RouterVisualPalette.Mix(surface, Color.White, .055f);
        var header = ColumnHeadersDefaultCellStyle;
        header.BackColor = header.SelectionBackColor = surface;
        header.ForeColor = header.SelectionForeColor = UiTokens.Muted;
        header.Padding = new Padding((int)(6 * scale), (int)(3 * scale), (int)(6 * scale), (int)(4 * scale));
        ColumnHeadersHeight = (int)Math.Round(27 * scale);
        var cells = DefaultCellStyle;
        cells.BackColor = surface;
        cells.ForeColor = palette.Text;
        cells.SelectionBackColor = RouterVisualPalette.Mix(surface, palette.Accent, .15f);
        cells.SelectionForeColor = UiTokens.TextStrong;
        cells.Padding = new Padding((int)(6 * scale), 0, (int)(6 * scale), 0);
        RowsDefaultCellStyle.BackColor = AlternatingRowsDefaultCellStyle.BackColor = surface;
        RowTemplate.Height = (int)Math.Round(UiTokens.RowHeight * scale);
        foreach (DataGridViewRow row in Rows) row.Height = RowTemplate.Height;
        Invalidate();
    }

    internal void PaintPill(DataGridViewCellPaintingEventArgs e, Color accent)
    {
        if (e.Graphics is not { } graphics) return;
        e.Paint(e.ClipBounds, DataGridViewPaintParts.Background | DataGridViewPaintParts.SelectionBackground | DataGridViewPaintParts.Border);
        var scale = RouterVisualGeometry.Scale(this);
        var text = e.FormattedValue?.ToString() ?? "";
        var size = UiPaint.PillSize(text, Font, scale);
        var width = Math.Min(e.CellBounds.Width - 8 * scale, size.Width);
        var height = Math.Min(e.CellBounds.Height - 6 * scale, size.Height);
        if (width > 0 && height > 0)
        {
            var bounds = new RectangleF(e.CellBounds.X + (e.CellBounds.Width - width) / 2,
                e.CellBounds.Y + (e.CellBounds.Height - height) / 2, width, height);
            var style = e.CellStyle ?? DefaultCellStyle;
            var background = (e.State & DataGridViewElementStates.Selected) != 0 ? style.SelectionBackColor : style.BackColor;
            UiPaint.Pill(graphics, bounds, text, Font, accent, background, scale);
        }
        e.Handled = true;
    }
    internal void PageFromWheel(int delta)
    {
        _wheelRemainder += delta;
        var pages = _wheelRemainder / SystemInformation.MouseWheelScrollDelta;
        _wheelRemainder -= pages * SystemInformation.MouseWheelScrollDelta;
        if (pages != 0) PageRequested?.Invoke(this, -pages);
    }
    protected override void OnMouseWheel(MouseEventArgs e)
    {
        PageFromWheel(e.Delta);
        if (e is HandledMouseEventArgs handled) handled.Handled = true;
    }
    protected override void OnPaint(PaintEventArgs e)
    {
        base.OnPaint(e);
        if (Rows.Count != 0) return;
        var s = RouterVisualGeometry.Scale(this);
        var top = ColumnHeadersVisible ? ColumnHeadersHeight : 0;
        var height = (EmptyDetail.Length == 0 ? 23 : 50) * s;
        var y = top + Math.Max(0, Height - top - height) / 2;
        using var title = new SolidBrush(Palette.Text); using var detail = new SolidBrush(Palette.Muted);
        using var format = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center };
        e.Graphics.DrawString(EmptyTitle, Font, title, new RectangleF(0, y, Width, 23 * s), format);
        if (EmptyDetail.Length > 0)
            e.Graphics.DrawString(EmptyDetail, Font, detail, new RectangleF(0, y + 25 * s, Width, 25 * s), format);
    }
}

internal sealed class RouterCombo : ComboBox
{
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    internal RouterVisualPalette Palette { get; set; } = new(Color.FromArgb(9, 11, 15));
    internal RouterCombo() { DrawMode = DrawMode.OwnerDrawFixed; FlatStyle = FlatStyle.Flat; DropDownStyle = ComboBoxStyle.DropDownList; }
    protected override void OnFontChanged(EventArgs e)
    { base.OnFontChanged(e); ItemHeight = (int)Math.Ceiling(Font.Size + 9 * RouterVisualGeometry.Scale(this)); }
    protected override void OnDrawItem(DrawItemEventArgs e)
    {
        var selected = DroppedDown && (e.State & DrawItemState.Selected) != 0;
        var background = selected ? RouterVisualPalette.Mix(Palette.Input, Palette.Accent, .15f) : Palette.Input;
        using var brush = new SolidBrush(background); e.Graphics.FillRectangle(brush, e.Bounds);
        var index = e.Index >= 0 ? e.Index : SelectedIndex;
        var text = index >= 0 && index < Items.Count ? GetItemText(Items[index]) : Text;
        if (e.State.HasFlag(DrawItemState.ComboBoxEdit) && text?.IndexOf(" (", StringComparison.Ordinal) == 10)
            text = text[..10];
        var bounds = Rectangle.Inflate(e.Bounds, -(int)(4 * RouterVisualGeometry.Scale(this)), 0);
        TextRenderer.DrawText(e.Graphics, text, Font, bounds, Enabled ? Palette.Text : Palette.Muted,
            MonitorStripPaint.DrawFlags | TextFormatFlags.EndEllipsis);
    }
    protected override void WndProc(ref Message message)
    {
        base.WndProc(ref message);
        var printing = message.Msg is 0x0317 or 0x0318;
        if (message.Msg != 0x000F && !printing || !IsHandleCreated || Width < 20 || Height < 10 || printing && message.WParam == IntPtr.Zero) return;
        using var g = printing ? Graphics.FromHdc(message.WParam) : Graphics.FromHwnd(Handle);
        var s = RouterVisualGeometry.Scale(this); g.SmoothingMode = SmoothingMode.AntiAlias;
        using var nativeEdge = new Pen(Palette.Input, 4 * s);
        g.DrawRectangle(nativeEdge, 2 * s, 2 * s, Width - 4 * s, Height - 4 * s);
        using var arrowBackground = new SolidBrush(Palette.Input);
        var arrowWidth = Math.Max(26 * s, SystemInformation.VerticalScrollBarWidth + 5);
        g.FillRectangle(arrowBackground, Width - arrowWidth, 0, arrowWidth, Height);
        using var shape = RouterVisualGeometry.Rounded(new RectangleF(.5f, .5f, Width - 1, Height - 1), 5 * s);
        using var border = new Pen(Focused && ShowFocusCues ? Palette.Accent : Palette.Border, s); g.DrawPath(border, shape);
        var x = Width - 12 * s; var y = Height / 2f;
        using var arrow = new Pen(Palette.Muted, 1.3f * s) { StartCap = LineCap.Round, EndCap = LineCap.Round };
        g.DrawLines(arrow, [new PointF(x - 3 * s, y - s), new PointF(x, y + 2 * s), new PointF(x + 3 * s, y - s)]);
    }
}
