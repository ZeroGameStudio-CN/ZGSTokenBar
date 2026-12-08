using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Globalization;
using ZGSTokenBar.Core;
using ZGSTokenBar.PluginSdk;

namespace ZGSTokenBar.App;

/// <summary>One visible ring item: the ring, its official icon badge and the account name (hover only).</summary>
internal sealed record GlassDockItemVisual(
    GlassDockRing Ring,
    Image? Icon,
    string Name,
    bool Hovered,
    RectangleF? AnimatedBounds = null,
    float Alpha = 1f,
    bool Exiting = false,
    float? HoverAmount = null,
    double? DisplayedRemaining = null);

/// <summary>How a ring shows its provider: a large translucent watermark under the % (default) or alternatives for comparison.</summary>
internal enum GlassRingStyle
{
    Watermark,
    WatermarkFaint,
    WatermarkStrong,
    IconPercentBelow,
}

/// <summary>Where the icon-in-ring layout puts its % label.</summary>
internal enum GlassPercentPosition
{
    /// <summary>A compact percent pill on the lower left, with the account number on the upper right.</summary>
    BottomLeft,
    /// <summary>Centred under the ring.</summary>
    Below,
    /// <summary>Centred above the ring.</summary>
    Above,
}

internal sealed record GlassDockScene(
    bool Light,
    int Width,
    float DevicePixel,
    GlassDockPlan Plan,
    IReadOnlyList<GlassDockItemVisual> Items,
    bool Expanded,
    bool ChipHovered,
    MiniCardContribution? Router,
    bool RouterHovered,
    double? Cpu,
    double? Memory,
    double? Disk,
    double? Gpu,
    bool SystemHovered,
    double? TokensPerSecond,
    bool RateEstimated,
    bool RateHovered,
    GlassRingStyle RingStyle = GlassRingStyle.IconPercentBelow,
    float IconRingSize = GlassDockPainter.DefaultIconRingSize,
    float LabelSize = GlassDockPainter.DefaultLabelSize,
    GlassPercentPosition PercentPosition = GlassPercentPosition.BottomLeft)
{
    /// <summary>
    /// Per-ring fault isolation: called with the ring's provider id after it paints (null) or when
    /// it throws; returning true marks the fault handled so one bad ring never blanks the dock.
    /// </summary>
    public Func<string, Exception?, bool>? ItemPainted { get; init; }
    public double? Network { get; init; }
    public bool IntakeHovered { get; init; }
    public int? IntakeProcessingCount { get; init; }
    public bool IntakeServiceConfigured { get; init; }
    public float? AnimatedWidth { get; init; }
    public RectangleF? AnimatedChipBounds { get; init; }
    public float ChipAlpha { get; init; } = 1f;
    public IReadOnlyList<GlassDockItemVisual>? ExitingItems { get; init; }
    public float? ChipHover { get; init; }
    public float? RouterHover { get; init; }
    public float? IntakeHover { get; init; }
    public float? SystemHover { get; init; }
    public float? RateHover { get; init; }
}

internal static class GlassDockPainter
{
    /// <summary>Icon-in-ring layout: ring diameter and the % label size above it (logical px).</summary>
    internal const float DefaultIconRingSize = 25f;
    internal const float DefaultLabelSize = 11f;
    /// <summary>Ring and label sizes for the stacked (above/below) label positions.</summary>
    internal const float StackedIconRingSize = 25f;
    internal const float StackedLabelSize = 10f;

    public static void Draw(Graphics graphics, GlassDockScene scene, Font badgeFont)
    {
        graphics.SmoothingMode = SmoothingMode.AntiAlias;
        graphics.PixelOffsetMode = PixelOffsetMode.HighQuality;
        graphics.InterpolationMode = InterpolationMode.HighQualityBicubic;
        graphics.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
        DrawGlass(graphics, scene);
        // Content is laid out against the full dock height; lift it so it centres on the card.
        graphics.TranslateTransform(0, -ShadowDepth / 2f);

        var drawWidth = scene.AnimatedWidth ?? scene.Width;
        var deltaX = drawWidth - scene.Width;
        var animated = scene.AnimatedWidth is not null
            || scene.AnimatedChipBounds is not null
            || scene.ExitingItems is { Count: > 0 }
            || scene.ChipAlpha < 0.995f;
        var rateBounds = GlassDockLayout.RateBoundsFor(scene.Width);
        var systemLeft = scene.Plan.UltraCompact
            ? rateBounds.Left
            : GlassDockLayout.SystemLeftFor(scene.Width, !scene.Plan.IntakeBounds.IsEmpty, !scene.Plan.RouterBounds.IsEmpty);
        var dividerX = systemLeft - GlassDockLayout.DividerGap / 2f;

        var ringClipState = animated ? graphics.Save() : null;
        if (ringClipState is not null)
        {
            var clipRight = Math.Max(0f, dividerX + deltaX - 1f);
            graphics.SetClip(new RectangleF(0f, 0f, clipRight, GlassDockLayout.Height + ShadowDepth), CombineMode.Intersect);
        }

        try
        {
            if (scene.ExitingItems is { Count: > 0 } exitingItems)
            {
                foreach (var exiting in exitingItems)
                {
                    if (exiting.AnimatedBounds is not { } exitBounds) continue;
                    var state = graphics.Save();
                    try
                    {
                        DrawRingItem(graphics, exitBounds, exiting, scene);
                    }
                    catch (Exception error) when (scene.ItemPainted?.Invoke(exiting.Ring.ProviderId, error) == true)
                    {
                    }
                    finally
                    {
                        graphics.Restore(state);
                    }
                }
            }

            // Chips sit between rings (the "‹" chip keeps the collapsed chip's spot), so rings use their own index.
            var itemIndex = 0;
            var chipDrawn = false;
            for (var index = 0; index < scene.Plan.Slots.Count; index++)
            {
                var slot = scene.Plan.Slots[index];
                if (slot.Chip)
                {
                    if (scene.AnimatedChipBounds is null && scene.ChipAlpha >= 0.995f)
                    {
                        DrawChip(graphics, slot.Bounds, scene);
                        chipDrawn = true;
                    }
                    continue;
                }

                if (itemIndex < scene.Items.Count)
                {
                    var item = scene.Items[itemIndex];
                    var slotBounds = item.AnimatedBounds ?? slot.Bounds;
                    var state = graphics.Save();
                    try
                    {
                        DrawRingItem(graphics, slotBounds, item, scene);
                        scene.ItemPainted?.Invoke(item.Ring.ProviderId, null);
                    }
                    catch (Exception error) when (scene.ItemPainted?.Invoke(item.Ring.ProviderId, error) == true)
                    {
                    }
                    finally
                    {
                        graphics.Restore(state);
                    }
                }
                itemIndex++;
            }

            if (!chipDrawn && scene.AnimatedChipBounds is { } animatedChip && scene.ChipAlpha > 0.01f)
            {
                DrawChipWithAlpha(graphics, animatedChip, scene, scene.ChipAlpha);
            }
        }
        finally
        {
            if (ringClipState is not null) graphics.Restore(ringClipState);
        }

        var rightState = MathF.Abs(deltaX) > 0.01f ? graphics.Save() : null;
        if (rightState is not null) graphics.TranslateTransform(deltaX, 0f);
        try
        {
            if (!scene.Plan.UltraCompact || scene.Plan.Slots.Count > 0)
            {
                using (var divider = new LinearGradientBrush(
                           new RectangleF(dividerX, 8, 1, GlassDockLayout.Height - 16),
                           Color.FromArgb(0, Ink(scene.Light)),
                           Color.FromArgb(scene.Light ? 60 : 70, Ink(scene.Light)),
                           LinearGradientMode.Vertical))
                {
                    divider.SetBlendTriangularShape(.5f);
                    graphics.FillRectangle(divider, dividerX - .5f, 8, 1f, GlassDockLayout.Height - 16);
                }
            }

            var routerHover = Math.Clamp(scene.RouterHover ?? (scene.RouterHovered ? 1f : 0f), 0f, 1f);
            var intakeHover = Math.Clamp(scene.IntakeHover ?? (scene.IntakeHovered ? 1f : 0f), 0f, 1f);
            var systemHover = Math.Clamp(scene.SystemHover ?? (scene.SystemHovered ? 1f : 0f), 0f, 1f);
            var rateHover = Math.Clamp(scene.RateHover ?? (scene.RateHovered ? 1f : 0f), 0f, 1f);

            if (!scene.Plan.UltraCompact)
            {
                if (scene.Router is { } router && !scene.Plan.RouterBounds.IsEmpty)
                {
                    var routerBounds = scene.Plan.RouterBounds;
                    DrawMonitorHover(graphics, routerBounds, routerHover, scene.Light);
                    // The queue count is the same chip as the ring %: same size, and in the corner layout the
                    // same baseline as the ring chips, on the Router icon's lower-left.
                    var corner = scene.RingStyle == GlassRingStyle.IconPercentBelow && scene.PercentPosition == GlassPercentPosition.BottomLeft;
                    var chip = new RouterQueueChip(scene.LabelSize, corner ? (GlassDockLayout.Height + scene.IconRingSize) / 2f + 2.5f : null, scene.Light);
                    RouterCardRenderer.Draw(graphics, routerBounds, router, badgeFont, collapsed: true, queueChip: chip);
                }

                if (!scene.Plan.IntakeBounds.IsEmpty)
                {
                    var bounds = scene.Plan.IntakeBounds;
                    DrawMonitorHover(graphics, bounds, intakeHover, scene.Light);
                    var icon = MonitorGlyph.Centered(bounds);
                    var state = scene.IntakeProcessingCount switch
                    {
                        > 0 => IntakeGlyphState.Processing,
                        null when scene.IntakeServiceConfigured => IntakeGlyphState.Unconfirmed,
                        _ => IntakeGlyphState.Idle,
                    };
                    MonitorGlyph.DrawIntake(graphics, icon, scene.Light, state);
                    if (scene.IntakeProcessingCount is > 0 and var processing)
                        DrawMonitorCount(graphics, icon, processing, scene.LabelSize, (GlassDockLayout.Height + scene.IconRingSize) / 2f + 2.5f, scene.Light);
                }

                var barsBounds = GlassDockLayout.BarsBoundsFor(scene.Width);
                if (systemHover > 0.01f) DrawHover(graphics, RectangleF.Inflate(barsBounds, 4, 3), scene.Light, systemHover);
                DrawMetrics(graphics, barsBounds, scene);
            }

            if (rateHover > 0.01f) DrawHover(graphics, RectangleF.Inflate(rateBounds, 3, 3), scene.Light, rateHover);
            DrawRate(graphics, rateBounds, scene);
        }
        finally
        {
            if (rightState is not null) graphics.Restore(rightState);
        }
    }

    private static void DrawMonitorHover(Graphics graphics, RectangleF bounds, float hoverAmount, bool light)
    {
        if (hoverAmount > 0.01f) DrawHover(graphics, RectangleF.Inflate(bounds, 3, 3), light, hoverAmount);
    }

    internal static void DrawMonitorCount(Graphics graphics, RectangleF icon, long count, float fontSize, float bottom, bool light)
    {
        var text = count > 99 ? "99+" : count.ToString(CultureInfo.InvariantCulture);
        DrawChip(graphics, icon.X - 3f, bottom, text, fontSize, critical: false, light);
    }

    /// <summary>Space kept under the card for its soft drop shadow (logical px).</summary>
    internal const float ShadowDepth = 3f;

    /// <summary>
    /// Solid dark card (refined from the v3.0.0 dark card): an almost opaque graphite body with a
    /// barely-there vertical gradient, a 1px hairline border, a soft drop shadow underneath and
    /// rounded corners. Opaque on purpose so ring tracks, arcs and labels keep full contrast.
    /// </summary>
    private static void DrawGlass(Graphics graphics, GlassDockScene scene)
    {
        var hairline = scene.DevicePixel;
        var card = CardBounds(scene);
        for (var layer = 4; layer >= 1; layer--)
        {
            using var shadowPath = Rounded(new RectangleF(card.X + .4f, card.Y + layer * .85f, card.Width - .8f, card.Height), GlassDockLayout.Corner);
            using var shadow = new SolidBrush(Color.FromArgb(layer switch { 4 => 14, 3 => 24, 2 => 40, _ => 62 }, 0, 0, 0));
            graphics.FillPath(shadow, shadowPath);
        }

        using var path = Rounded(card, GlassDockLayout.Corner);
        using (var body = new LinearGradientBrush(
                   RectangleF.Inflate(card, 0, 1),
                   Color.FromArgb(250, 32, 35, 43),
                   Color.FromArgb(250, 18, 20, 26),
                   LinearGradientMode.Vertical))
        {
            graphics.FillPath(body, path);
        }

        // Subtle top inner specular sheen gives the dark glass card physical bevel depth.
        var sheenState = graphics.Save();
        graphics.SetClip(path, CombineMode.Intersect);
        using (var sheen = new LinearGradientBrush(
                   new RectangleF(card.X, card.Y, Math.Max(4f, card.Width), 12f),
                   Color.FromArgb(22, 255, 255, 255),
                   Color.FromArgb(0, 255, 255, 255),
                   LinearGradientMode.Vertical))
        {
            graphics.FillRectangle(sheen, card.X, card.Y, card.Width, 12f);
        }
        graphics.Restore(sheenState);

        var edge = RectangleF.Inflate(card, -hairline / 2, -hairline / 2);
        using var edgePath = Rounded(edge, GlassDockLayout.Corner - hairline / 2);
        using var border = new Pen(Color.FromArgb(40, 255, 255, 255), hairline);
        graphics.DrawPath(border, edgePath);
    }

    /// <summary>The card itself: full width, leaving <see cref="ShadowDepth"/> underneath for the shadow.</summary>
    private static RectangleF CardBounds(GlassDockScene scene)
    {
        var width = scene.AnimatedWidth ?? scene.Width;
        return new(scene.DevicePixel, scene.DevicePixel, Math.Max(4f, width - scene.DevicePixel * 2), GlassDockLayout.Height - ShadowDepth - scene.DevicePixel);
    }

    /// <summary>
    /// Compact ring: the official provider icon sits large and translucent in the middle of the ring
    /// as a watermark, the bold remaining percentage is drawn on top, and the account ordinal is a
    /// small badge on the lower-right.
    /// </summary>
    /// <summary>
    /// Thin radial pace tick across the ring stroke at the expected-used angle (clockwise from
    /// 12 o'clock, like consumption): near-white with a dark outline so it reads on green, amber and red.
    /// </summary>
    internal static void DrawPaceTick(Graphics graphics, RectangleF ellipse, float stroke, double expectedRemaining)
    {
        var used = 100d - Math.Clamp(expectedRemaining, 0, 100);
        var angle = (-90d + 360d * used / 100d) * Math.PI / 180d;
        var (cx, cy) = (ellipse.X + ellipse.Width / 2, ellipse.Y + ellipse.Height / 2);
        var radius = ellipse.Width / 2;
        var (dx, dy) = ((float)Math.Cos(angle), (float)Math.Sin(angle));
        var inner = radius - stroke / 2 - 1.6f;
        var outer = radius + stroke / 2 + 1.7f;
        var a = new PointF(cx + dx * inner, cy + dy * inner);
        var b = new PointF(cx + dx * outer, cy + dy * outer);
        using (var outline = new Pen(Color.FromArgb(245, 8, 10, 16), 3.2f) { StartCap = LineCap.Round, EndCap = LineCap.Round })
            graphics.DrawLine(outline, a, b);
        using var tick = new Pen(Color.FromArgb(255, 255, 250, 238), 1.35f) { StartCap = LineCap.Round, EndCap = LineCap.Round };
        graphics.DrawLine(tick, new PointF(cx + dx * (inner + .2f), cy + dy * (inner + .2f)), new PointF(cx + dx * (outer - .2f), cy + dy * (outer - .2f)));
    }

    private static void DrawRingItem(Graphics graphics, RectangleF slot, GlassDockItemVisual item, GlassDockScene scene)
    {
        var alpha = Math.Clamp(item.Alpha, 0f, 1f);
        if (alpha <= 0.01f) return;
        if (alpha >= 0.995f)
        {
            DrawItem(graphics, slot, item, scene.Light, scene.RingStyle, scene.IconRingSize, scene.LabelSize, scene.PercentPosition);
            return;
        }

        const float padLeft = 10f;
        const float padRight = 12f;
        var scale = 1f / Math.Max(0.25f, scene.DevicePixel);
        var originX = slot.X - padLeft;
        var logicalWidth = slot.Width + padLeft + padRight;
        float logicalHeight = GlassDockLayout.Height;
        var pixelWidth = Math.Max(1, (int)Math.Ceiling(logicalWidth * scale));
        var pixelHeight = Math.Max(1, (int)Math.Ceiling(logicalHeight * scale));
        using var offscreen = new Bitmap(pixelWidth, pixelHeight, PixelFormat.Format32bppArgb);
        using (var layer = Graphics.FromImage(offscreen))
        {
            layer.Clear(Color.Transparent);
            layer.SmoothingMode = SmoothingMode.AntiAlias;
            layer.PixelOffsetMode = PixelOffsetMode.HighQuality;
            layer.InterpolationMode = InterpolationMode.HighQualityBicubic;
            layer.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
            layer.ScaleTransform(scale, scale);
            layer.TranslateTransform(-originX, 0f);
            DrawItem(layer, slot, item, scene.Light, scene.RingStyle, scene.IconRingSize, scene.LabelSize, scene.PercentPosition);
        }

        DrawAlphaBitmap(graphics, offscreen, originX, 0f, pixelWidth / scale, pixelHeight / scale, alpha);
    }

    private static void DrawChipWithAlpha(Graphics graphics, RectangleF bounds, GlassDockScene scene, float alpha)
    {
        var clamped = Math.Clamp(alpha, 0f, 1f);
        if (clamped <= 0.01f) return;
        if (clamped >= 0.995f)
        {
            DrawChip(graphics, bounds, scene);
            return;
        }

        const float pad = 4f;
        var scale = 1f / Math.Max(0.25f, scene.DevicePixel);
        var originX = bounds.X - pad;
        var originY = bounds.Y - pad;
        var logicalWidth = bounds.Width + pad * 2f;
        var logicalHeight = bounds.Height + pad * 2f;
        var pixelWidth = Math.Max(1, (int)Math.Ceiling(logicalWidth * scale));
        var pixelHeight = Math.Max(1, (int)Math.Ceiling(logicalHeight * scale));
        using var offscreen = new Bitmap(pixelWidth, pixelHeight, PixelFormat.Format32bppArgb);
        using (var layer = Graphics.FromImage(offscreen))
        {
            layer.Clear(Color.Transparent);
            layer.SmoothingMode = SmoothingMode.AntiAlias;
            layer.PixelOffsetMode = PixelOffsetMode.HighQuality;
            layer.InterpolationMode = InterpolationMode.HighQualityBicubic;
            layer.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
            layer.ScaleTransform(scale, scale);
            layer.TranslateTransform(-originX, -originY);
            DrawChip(layer, bounds, scene);
        }

        DrawAlphaBitmap(graphics, offscreen, originX, originY, pixelWidth / scale, pixelHeight / scale, clamped);
    }

    private static void DrawAlphaBitmap(Graphics graphics, Bitmap bitmap, float x, float y, float width, float height, float alpha)
    {
        using var attributes = new ImageAttributes();
        attributes.SetColorMatrix(new ColorMatrix { Matrix33 = alpha }, ColorMatrixFlag.Default, ColorAdjustType.Bitmap);
        graphics.DrawImage(
            bitmap,
            [new PointF(x, y), new PointF(x + width, y), new PointF(x, y + height)],
            new RectangleF(0f, 0f, bitmap.Width, bitmap.Height),
            GraphicsUnit.Pixel,
            attributes);
    }

    private static void DrawItem(Graphics graphics, RectangleF slot, GlassDockItemVisual item, bool light, GlassRingStyle style,
        float iconRingSize, float labelSize, GlassPercentPosition position = GlassPercentPosition.BottomLeft)
    {
        var ring = item.Ring;
        var below = style == GlassRingStyle.IconPercentBelow;
        var stacked = below && position != GlassPercentPosition.BottomLeft;
        var size = below ? iconRingSize : GlassDockLayout.RingSize;
        var labelHeight = labelSize * 1.22f;
        // Stacked layouts centre label + ring as one unit; the corner pill keeps the ring centred.
        var stackTop = (GlassDockLayout.Height - (labelHeight + size - 1.5f)) / 2f;
        var ringTop = !stacked
            ? (GlassDockLayout.Height - size) / 2f
            : position == GlassPercentPosition.Above ? stackTop + labelHeight - 1.5f : stackTop;
        var ringBounds = new RectangleF(slot.X + (slot.Width - size) / 2f, ringTop, size, size);
        var hoverAmount = Math.Clamp(item.HoverAmount ?? (item.Hovered ? 1f : 0f), 0f, 1f);
        var arcRemaining = item.DisplayedRemaining ?? ring.RemainingPercent;
        var accentColor = Accent(ring.Accent, light);
        if (hoverAmount > 0.01f)
        {
            var haloAlpha = Math.Clamp((int)MathF.Round(34 * hoverAmount), 0, 255);
            using var halo = new Pen(Color.FromArgb(haloAlpha, accentColor), 2.2f);
            graphics.DrawEllipse(halo, RectangleF.Inflate(ringBounds, 1.5f * hoverAmount, 1.5f * hoverAmount));
            var fillAlpha = Math.Clamp((int)MathF.Round(32 * hoverAmount), 0, 255);
            using var hover = new SolidBrush(light ? UiPalette.Slate900.WithAlpha(fillAlpha) : Color.FromArgb(fillAlpha, 255, 255, 255));
            graphics.FillEllipse(hover, RectangleF.Inflate(ringBounds, 1, 1));
        }

        var color = Band(ring.RemainingPercent, light);
        var stroke = below ? Math.Clamp(size * .1f, 2.5f, 3.2f) : 3.2f;
        var ellipse = RectangleF.Inflate(ringBounds, -stroke / 2 - .5f, -stroke / 2 - .5f);
        using (var track = new Pen(light ? UiPalette.Slate900.WithAlpha(40) : Color.FromArgb(46, 255, 255, 255), stroke))
        {
            graphics.DrawEllipse(track, ellipse);
        }

        var balanceOnly = ring.BalanceText is not null && ring.RemainingPercent is null;
        var sweep = balanceOnly ? 360f : GlassDockLayout.RingSweep(arcRemaining);
        if (balanceOnly) color = accentColor;
        if (sweep > 0)
        {
            using var ink = new Pen(color, stroke) { StartCap = LineCap.Round, EndCap = LineCap.Round };
            if (sweep >= 360f) graphics.DrawEllipse(ink, ellipse);
            else graphics.DrawArc(ink, ellipse, GlassDockLayout.RingStart(arcRemaining), sweep);
        }

        var hasSecondaryRing = !balanceOnly && below && ring.SecondaryRemainingPercent is not null;
        var innerRingInset = 0f;
        if (hasSecondaryRing)
        {
            var secondary = ring.SecondaryRemainingPercent!.Value;
            var innerStroke = Math.Clamp(size * .058f, 1.35f, 1.65f);
            innerRingInset = stroke * .5f + innerStroke * .5f + 1.35f;
            var innerEllipse = RectangleF.Inflate(ellipse, -innerRingInset, -innerRingInset);
            if (innerEllipse.Width > 4f && innerEllipse.Height > 4f)
            {
                var innerTrackColor = ring.WeeklyBlocked
                    ? Color.FromArgb(150, 255, 90, 90)
                    : (light ? UiPalette.Slate900.WithAlpha(28) : Color.FromArgb(32, 255, 255, 255));
                using (var innerTrack = new Pen(innerTrackColor, innerStroke))
                {
                    graphics.DrawEllipse(innerTrack, innerEllipse);
                }

                var innerSweep = GlassDockLayout.RingSweep(secondary);
                if (innerSweep > 0)
                {
                    var secColor = Band(secondary, light);
                    using var innerInk = new Pen(Color.FromArgb(224, secColor), innerStroke)
                    {
                        StartCap = LineCap.Round,
                        EndCap = LineCap.Round,
                    };
                    if (innerSweep >= 360f) graphics.DrawEllipse(innerInk, innerEllipse);
                    else graphics.DrawArc(innerInk, innerEllipse, GlassDockLayout.RingStart(secondary), innerSweep);
                }
            }
            else
            {
                hasSecondaryRing = false;
            }
        }

        var inner = RectangleF.Inflate(ringBounds, -stroke - 2.5f, -stroke - 2.5f);
        using var valueBrush = new SolidBrush(ValueColor(ring, light));
        var core = hasSecondaryRing
            ? RectangleF.Inflate(ellipse, -(innerRingInset + Math.Clamp(size * .058f, 1.35f, 1.65f) * .5f + 1.1f), -(innerRingInset + Math.Clamp(size * .058f, 1.35f, 1.65f) * .5f + 1.1f))
            : RectangleF.Inflate(ringBounds, -stroke - 1f, -stroke - 1f);
        if (below)
        {
            DrawWatermark(graphics, core, item, light, 1f, .86f);
            // Draw the pace tick above the icon watermark so the inner tip stays crisp, while keeping it under the % chip/text.
            if (!balanceOnly && ring.RemainingPercent is > 0 && ring.ExpectedRemaining is { } expectedBelow)
                DrawPaceTick(graphics, ellipse, stroke, expectedBelow);
            var text = balanceOnly ? ring.BalanceText! : GlassDockLayout.PercentText(ring.RemainingPercent);
            if (!stacked)
            {
                DrawChip(graphics, Math.Max(6f, slot.X - 1f), ringBounds.Bottom + 2.5f, text, labelSize,
                    !balanceOnly && GlassDockLayout.Band(ring.RemainingPercent) == "red", light, hoverAmount);
            }
            else
            {
                var label = FitFont(graphics, text, slot.Width + 3, labelSize, labelSize - 2f, FontStyle.Bold);
                var labelTop = position == GlassPercentPosition.Above ? stackTop : ringBounds.Bottom - 1.5f;
                var labelBounds = new RectangleF(slot.X - 4, labelTop, slot.Width + 8, labelHeight);
                using (var halo = new SolidBrush(light ? Color.FromArgb(140, 255, 255, 255) : Color.FromArgb(150, 0, 0, 0)))
                {
                    DrawCentered(graphics, text, label, halo, new RectangleF(labelBounds.X, labelBounds.Y + .7f, labelBounds.Width, labelBounds.Height));
                }

                DrawCentered(graphics, text, label, valueBrush, labelBounds);
            }
        }
        else
        {
            var opacity = style switch
            {
                GlassRingStyle.WatermarkFaint => light ? .14f : .16f,
                GlassRingStyle.WatermarkStrong => light ? .34f : .38f,
                _ => light ? .22f : .26f,
            };
            DrawWatermark(graphics, core, item, light, opacity, .78f);
            if (!balanceOnly && ring.RemainingPercent is > 0 && ring.ExpectedRemaining is { } expected)
                DrawPaceTick(graphics, ellipse, stroke, expected);
            if (balanceOnly)
            {
                var balanceFont = FitFont(graphics, ring.BalanceText!, inner.Width + 1, 11f, 7.5f, FontStyle.Bold);
                DrawCentered(graphics, ring.BalanceText!, balanceFont, valueBrush, new RectangleF(inner.X - 2, inner.Y - 1, inner.Width + 4, inner.Height));
            }
            else
            {
                DrawPercent(graphics, ring.RemainingPercent, inner, valueBrush, light);
            }
        }

        if (ring.AccountNumber > 0)
        {
            var index = ring.AccountNumber.ToString(CultureInfo.InvariantCulture);
            var cornerLayout = below && !stacked;
            var indexSize = cornerLayout ? 9f : labelSize;
            var width = ChipWidth(graphics, index, indexSize);
            var right = cornerLayout ? slot.Right - 0.5f : ringBounds.Right + 2f;
            var bottom = cornerLayout ? ringBounds.Top + 8f : ringBounds.Bottom + 2.5f;
            DrawChip(graphics, right - width, bottom, index, indexSize, critical: false, light);
        }
    }

    /// <summary>Width of a corner chip holding <paramref name="text"/> at <paramref name="labelSize"/>.</summary>
    internal static float ChipWidth(Graphics graphics, string text, float labelSize)
    {
        var number = text.EndsWith('%') ? text[..^1] : text;
        var hasSign = text.EndsWith('%') && number.Length > 0;
        var format = MeasureFormat();
        var numberFont = CachedFont(labelSize, FontStyle.Bold);
        var signFont = CachedFont(Math.Max(6.5f, labelSize * .66f), FontStyle.Bold);
        var numberWidth = graphics.MeasureString(number, numberFont, PointF.Empty, format).Width;
        var signWidth = hasSign ? graphics.MeasureString("%", signFont, PointF.Empty, format).Width + .2f : 0f;
        return numberWidth + signWidth + 4.5f;
    }

    /// <summary>Look of the corner % chip; <see cref="ChipStyle"/> holds the shipped one.</summary>
    internal sealed record CornerChipStyle(
        string Name,
        int FillAlpha,
        Color CriticalText,
        Color? CriticalFill,
        int CriticalOutlineAlpha);

    internal static readonly CornerChipStyle[] ChipStyleOptions =
    [
        new("A 55% 暗底 · 珊瑚字 + 描边", 140, Color.FromArgb(242, 119, 122), null, 150),
        new("B 65% 暗底 · 浅玫瑰字", 166, Color.FromArgb(255, 150, 150), null, 0),
        new("C 55% 暗底 · 半透珊瑚底白字", 140, Color.White, Color.FromArgb(158, 214, 88, 96), 0),
    ];

    internal static CornerChipStyle ChipStyle { get; set; } = ChipStyleOptions[0];

    /// <summary>
    /// The one small-number chip of the dock: ring %, account index and Router queue count all use
    /// it, so they share font size, translucent fill, outline and text shadow. <paramref name="bottom"/>
    /// is the chip's lower edge; the chip grows with its text from <paramref name="left"/>.
    /// </summary>
    internal static RectangleF DrawChip(Graphics graphics, float left, float bottom, string text,
        float labelSize, bool critical, bool light, float hoverAmount = 0f)
    {
        var style = ChipStyle;
        var number = text.EndsWith('%') ? text[..^1] : text;
        var hasSign = text.EndsWith('%') && number.Length > 0;
        var format = MeasureFormat();
        var numberFont = CachedFont(labelSize, FontStyle.Bold);
        var signFont = CachedFont(Math.Max(6.5f, labelSize * .66f), FontStyle.Bold);
        var numberWidth = graphics.MeasureString(number, numberFont, PointF.Empty, format).Width;
        var signWidth = hasSign ? graphics.MeasureString("%", signFont, PointF.Empty, format).Width + .2f : 0f;
        var height = Math.Max(11.5f, labelSize + 1.5f);
        var width = numberWidth + signWidth + 4.5f;
        var pill = new RectangleF(left, bottom - height, width, height);
        var clampedHover = Math.Clamp(hoverAmount, 0f, 1f);
        using (var path = Rounded(pill, height / 2f))
        {
            var fill = critical && style.CriticalFill is { } criticalFill
                ? criticalFill
                : light ? Color.FromArgb(style.FillAlpha, 255, 255, 255) : Color.FromArgb(style.FillAlpha, 10, 12, 17);
            using (var brush = new SolidBrush(fill)) graphics.FillPath(brush, path);
            var neutralEdgeAlpha = 70 + (int)MathF.Round(42 * clampedHover);
            var outline = critical && style.CriticalOutlineAlpha > 0
                ? Color.FromArgb(style.CriticalOutlineAlpha, style.CriticalText)
                : light ? UiPalette.Slate900.WithAlpha(neutralEdgeAlpha) : Color.FromArgb(neutralEdgeAlpha, 255, 255, 255);
            if (!(critical && style.CriticalFill is not null))
            {
                using var edge = new Pen(outline, 1f);
                graphics.DrawPath(edge, path);
            }
        }

        var ink = critical
            ? (light && style.CriticalFill is null ? Color.FromArgb(200, 38, 48) : style.CriticalText)
            : light ? UiPalette.Slate900 : Color.FromArgb(250, 250, 252);
        var x = pill.X + 2.2f;
        var numberHeight = numberFont.GetHeight(graphics);
        var centerY = pill.Y + pill.Height / 2f;
        var numberTop = centerY - numberHeight / 2f + .4f;
        var baseline = numberTop + numberFont.FontFamily.GetCellAscent(numberFont.Style) * numberFont.Size / numberFont.FontFamily.GetEmHeight(numberFont.Style);
        var signTop = baseline - signFont.FontFamily.GetCellAscent(signFont.Style) * signFont.Size / signFont.FontFamily.GetEmHeight(signFont.Style);
        // Soft shadow keeps the text readable over the logo showing through the chip.
        if (!light)
        {
            using var shadow = new SolidBrush(Color.FromArgb(150, 0, 0, 0));
            foreach (var (dx, dy) in new[] { (0f, .8f), (.6f, .5f), (-.6f, .5f) })
            {
                graphics.DrawString(number, numberFont, shadow, x + dx, numberTop + dy, format);
                if (hasSign) graphics.DrawString("%", signFont, shadow, x + numberWidth + .2f + dx, signTop + dy, format);
            }
        }
        using var inkBrush = new SolidBrush(ink);
        graphics.DrawString(number, numberFont, inkBrush, x, numberTop, format);
        if (hasSign) graphics.DrawString("%", signFont, inkBrush, x + numberWidth + .2f, signTop, format);
        return pill;
    }

    /// <summary>Bold number with a smaller % sign, centred as one unit inside the ring.</summary>
    private static void DrawPercent(Graphics graphics, double? remaining, RectangleF inner, Brush brush, bool light)
    {
        var text = GlassDockLayout.PercentText(remaining);
        var number = text.EndsWith('%') ? text[..^1] : text;
        var hasSign = text.EndsWith('%');
        var numberSize = number.Length >= 3 ? 10.5f : 12.5f;
        var numberFont = CachedFont(numberSize, FontStyle.Bold);
        var signFont = CachedFont(7f, FontStyle.Bold);
        var format = MeasureFormat();
        var numberWidth = graphics.MeasureString(number, numberFont, PointF.Empty, format).Width;
        var signWidth = hasSign ? graphics.MeasureString("%", signFont, PointF.Empty, format).Width : 0f;
        var total = numberWidth + signWidth + (hasSign ? .3f : 0f);
        var left = inner.X + (inner.Width - total) / 2f;
        var centerY = inner.Y + inner.Height / 2f;
        var numberHeight = numberFont.GetHeight(graphics);
        var numberTop = centerY - numberHeight / 2f + .3f;
        using (var halo = new SolidBrush(light ? Color.FromArgb(150, 255, 255, 255) : Color.FromArgb(150, 0, 0, 0)))
        {
            graphics.DrawString(number, numberFont, halo, left, numberTop + .7f, format);
        }

        graphics.DrawString(number, numberFont, brush, left, numberTop, format);
        if (!hasSign) return;
        using var signBrush = new SolidBrush(light ? UiPalette.Slate900.WithAlpha(170) : Color.FromArgb(190, 255, 255, 255));
        var baseline = numberTop + numberHeight * .80f;
        graphics.DrawString("%", signFont, signBrush, left + numberWidth + .3f, baseline - signFont.GetHeight(graphics) * .80f, format);
    }

    /// <summary>
    /// Draws the official provider icon centred in the ring, clipped to a circle, at the given
    /// opacity and fraction of the ring's inner diameter. Providers without an icon get a soft
    /// accent disc with their initial.
    /// </summary>
    private static void DrawWatermark(Graphics graphics, RectangleF core, GlassDockItemVisual item, bool light, float opacity, float fraction)
    {
        var side = core.Width * fraction;
        var bounds = new RectangleF(core.X + (core.Width - side) / 2f, core.Y + (core.Height - side) / 2f, side, side);
        if (item.Icon is { } original)
        {
            // Watermarks use the icon's mark only (its plate removed and tinted to the theme ink) so
            // dark-plated marks such as Grok stay visible; the full-colour icon is kept for opaque use.
            var icon = opacity >= .99f ? original : WatermarkGlyph(original, light);
            // Source icons are up to 1280px; resampling them every frame dominated idle render cost.
            // The circular, opacity-applied icon is baked once per device size and blitted 1:1.
            var target = RectangleF.Inflate(bounds, .5f, .5f);
            var deviceScale = DeviceScale(graphics);
            var baked = BakedIcon(icon, Math.Max(1, (int)MathF.Round(target.Width * deviceScale)), .5f * deviceScale, opacity);
            var interpolation = graphics.InterpolationMode;
            graphics.InterpolationMode = InterpolationMode.HighQualityBilinear;
            graphics.DrawImage(baked, target);
            graphics.InterpolationMode = interpolation;
            return;
        }
        using var clip = new GraphicsPath();
        clip.AddEllipse(bounds);
        var state = graphics.Save();
        graphics.SetClip(clip, CombineMode.Intersect);
        {
            using var fill = new SolidBrush(Color.FromArgb((int)(255 * opacity), Accent(item.Ring.Accent, light)));
            graphics.FillEllipse(fill, bounds);
            if (opacity >= .99f)
            {
                var font = CachedFont(Math.Max(7f, side * .5f), FontStyle.Bold);
                using var text = new SolidBrush(Color.White);
                var letter = string.IsNullOrWhiteSpace(item.Ring.Title) ? "?" : item.Ring.Title[..1].ToUpperInvariant();
                DrawCentered(graphics, letter, font, text, bounds);
            }
        }

        graphics.Restore(state);
    }

    private static readonly System.Runtime.CompilerServices.ConditionalWeakTable<Image, Dictionary<(int Pixels, int Inset, int Opacity), Bitmap>> BakedIcons = new();

    private static float DeviceScale(Graphics graphics)
    {
        using var matrix = graphics.Transform;
        var elements = matrix.Elements;
        return Math.Max(.01f, MathF.Sqrt(elements[0] * elements[0] + elements[1] * elements[1]));
    }

    /// <summary>
    /// Returns the icon resampled once to <paramref name="pixels"/> square, masked to an
    /// anti-aliased circle inset by <paramref name="inset"/> device pixels, at the given opacity.
    /// </summary>
    internal static Bitmap BakedIcon(Image icon, int pixels, float inset, float opacity)
    {
        var cache = BakedIcons.GetValue(icon, _ => []);
        var key = (pixels, (int)MathF.Round(inset * 100), (int)MathF.Round(Math.Clamp(opacity, 0f, 1f) * 255));
        lock (cache)
        {
            if (cache.TryGetValue(key, out var cached)) return cached;
            using var scaled = new Bitmap(pixels, pixels, System.Drawing.Imaging.PixelFormat.Format32bppPArgb);
            using (var g = Graphics.FromImage(scaled))
            {
                g.InterpolationMode = InterpolationMode.HighQualityBicubic;
                g.PixelOffsetMode = PixelOffsetMode.HighQuality;
                g.CompositingQuality = CompositingQuality.HighQuality;
                using var attributes = new System.Drawing.Imaging.ImageAttributes();
                attributes.SetColorMatrix(new System.Drawing.Imaging.ColorMatrix { Matrix33 = key.Item3 / 255f });
                attributes.SetWrapMode(WrapMode.TileFlipXY);
                g.DrawImage(icon, new Rectangle(0, 0, pixels, pixels), 0, 0, icon.Width, icon.Height, GraphicsUnit.Pixel, attributes);
            }
            var baked = new Bitmap(pixels, pixels, System.Drawing.Imaging.PixelFormat.Format32bppPArgb);
            using (var g = Graphics.FromImage(baked))
            using (var brush = new TextureBrush(scaled, WrapMode.Clamp))
            {
                g.SmoothingMode = SmoothingMode.AntiAlias;
                g.PixelOffsetMode = PixelOffsetMode.HighQuality;
                g.FillEllipse(brush, inset, inset, pixels - inset * 2, pixels - inset * 2);
            }
            // A handful of sizes per icon (DPI changes, hover states); bound it so it never grows.
            if (cache.Count >= 16)
            {
                foreach (var bitmap in cache.Values) bitmap.Dispose();
                cache.Clear();
            }
            cache[key] = baked;
            return baked;
        }
    }

    private static readonly System.Runtime.CompilerServices.ConditionalWeakTable<Image, Bitmap[]> Glyphs = new();

    /// <summary>
    /// Separates a provider mark from its icon plate: the dominant colour on the plate's rim is
    /// treated as background and every pixel's distance from it becomes the glyph alpha, tinted
    /// white on dark themes and slate on light themes.
    /// </summary>
    private static Bitmap WatermarkGlyph(Image icon, bool light)
    {
        var pair = Glyphs.GetValue(icon, _ => new Bitmap[2]);
        var slot = light ? 1 : 0;
        if (pair[slot] is { } cached) return cached;
        using var source = new Bitmap(icon);
        var width = source.Width;
        var height = source.Height;
        var counts = new Dictionary<int, int>();
        for (var step = 0; step < 72; step++)
        {
            var angle = step * Math.PI * 2 / 72;
            var x = (int)Math.Clamp(width / 2d + Math.Cos(angle) * width * .42, 0, width - 1);
            var y = (int)Math.Clamp(height / 2d + Math.Sin(angle) * height * .42, 0, height - 1);
            var pixel = source.GetPixel(x, y);
            if (pixel.A < 128) continue;
            var key = (pixel.R / 16 << 8) | (pixel.G / 16 << 4) | pixel.B / 16;
            counts[key] = counts.GetValueOrDefault(key) + 1;
        }

        Color? plate = null;
        if (counts.Count > 0)
        {
            var key = counts.MaxBy(entry => entry.Value).Key;
            plate = Color.FromArgb(((key >> 8) & 15) * 16 + 8, ((key >> 4) & 15) * 16 + 8, (key & 15) * 16 + 8);
        }

        var ink = light ? UiPalette.Slate900 : Color.White;
        var glyph = new Bitmap(width, height, System.Drawing.Imaging.PixelFormat.Format32bppArgb);
        for (var y = 0; y < height; y++)
        {
            for (var x = 0; x < width; x++)
            {
                var pixel = source.GetPixel(x, y);
                double strength;
                if (plate is { } background)
                {
                    var distance = Math.Sqrt(
                        Math.Pow(pixel.R - background.R, 2) + Math.Pow(pixel.G - background.G, 2) + Math.Pow(pixel.B - background.B, 2));
                    strength = Math.Clamp((distance - 24) / 110d, 0, 1) * pixel.A / 255d;
                }
                else
                {
                    strength = pixel.A / 255d;
                }

                glyph.SetPixel(x, y, Color.FromArgb((int)(strength * 255), ink));
            }
        }

        pair[slot] = glyph;
        return glyph;
    }

    private static void DrawChip(Graphics graphics, RectangleF bounds, GlassDockScene scene)
    {
        var light = scene.Light;
        var urgent = scene.Plan.OverflowUrgent && !scene.Expanded;
        var rect = bounds;
        var chipHover = Math.Clamp(scene.ChipHover ?? (scene.ChipHovered ? 1f : 0f), 0f, 1f);
        using var path = Rounded(rect, rect.Height / 2);
        var alert = light ? Color.FromArgb(200, 38, 48) : ChipStyle.CriticalText;
        if (urgent)
        {
            var haloRect = RectangleF.Inflate(rect, 1.2f, 1.2f);
            using var haloPath = Rounded(haloRect, haloRect.Height / 2);
            using var halo = new Pen(Color.FromArgb(32, alert), 1.2f);
            graphics.DrawPath(halo, haloPath);
        }

        var urgentAlpha = (int)MathF.Round(150 + 38 * chipHover);
        var calmAlpha = (int)MathF.Round((light ? 34 : 36) + (70 - (light ? 34 : 36)) * chipHover);
        using var fill = new SolidBrush(urgent
            ? light
                ? Color.FromArgb(urgentAlpha, 255, 228, 228)
                : Color.FromArgb(urgentAlpha, 48, 16, 20)
            : light
                ? UiPalette.Slate900.WithAlpha(calmAlpha)
                : Color.FromArgb(calmAlpha, 255, 255, 255));
        graphics.FillPath(fill, path);
        if (urgent)
        {
            using var edge = new Pen(Color.FromArgb(ChipStyle.CriticalOutlineAlpha, alert), 1f);
            graphics.DrawPath(edge, path);
        }

        using var text = new SolidBrush(urgent
            ? alert
            : light ? UiPalette.Slate900.WithAlpha(235) : Color.FromArgb(240, 255, 255, 255));
        var font = CachedFont(9.5f, FontStyle.Bold);
        var label = scene.Expanded ? "‹" : "+" + scene.Plan.OverflowCount.ToString(CultureInfo.InvariantCulture);
        DrawCentered(graphics, label, font, text, rect);
    }

    /// <summary>Compact vertical bars for CPU (C), RAM (M), disk (D), GPU (G) and network (N).</summary>
    private static void DrawMetrics(Graphics graphics, Rectangle bounds, GlassDockScene scene)
    {
        (string Label, double? Value)[] columns =
            [("C", scene.Cpu), ("M", scene.Memory), ("D", scene.Disk), ("G", scene.Gpu), ("N", scene.Network)];
        var colWidth = bounds.Width / (float)columns.Length;
        const float barWidth = 4.2f;
        var barTop = bounds.Y + 1f;
        const float barHeight = 20f;
        var labelTop = barTop + barHeight + 1.5f;
        var labelHeight = Math.Max(7f, bounds.Bottom - labelTop);
        var labelFont = CachedFont(7f, FontStyle.Bold);
        using var labelBrush = new SolidBrush(Muted(scene.Light));
        using var unavailableNetworkLabel = scene.Network is null ? new SolidBrush(labelBrush.Color.WithAlpha(110)) : null;
        using var trackBrush = new SolidBrush(scene.Light ? UiPalette.Slate900.WithAlpha(36) : Color.FromArgb(44, 255, 255, 255));
        var format = MetricColumnLabelFormat();
        for (var index = 0; index < columns.Length; index++)
        {
            var colX = bounds.X + index * colWidth;
            var barX = colX + (colWidth - barWidth) / 2f;
            var track = new RectangleF(barX, barTop, barWidth, barHeight);
            graphics.FillRoundedRectangle(trackBrush, track, barWidth / 2f);
            if (columns[index].Value is { } value && value > 0)
            {
                var fillHeight = Math.Max(barWidth, barHeight * (float)Math.Clamp(value / 100d, 0, 1));
                var fill = new RectangleF(barX, barTop + barHeight - fillHeight, barWidth, fillHeight);
                using var ink = new SolidBrush(LoadColor(value, scene.Light));
                graphics.FillRoundedRectangle(ink, fill, barWidth / 2f);
            }
            var label = columns[index].Label;
            graphics.DrawString(label, labelFont, label == "N" ? unavailableNetworkLabel ?? labelBrush : labelBrush,
                new RectangleF(colX - 1f, labelTop, colWidth + 2f, labelHeight), format);
        }
    }

    /// <summary>
    /// tok/s in the narrow column beside the system bars. The number is centred on the bars,
    /// and the unit sits under it, so the column stays the width of the number.
    /// The displayed total sums recorded response rates for the active sessions.
    /// </summary>
    private static void DrawRate(Graphics graphics, Rectangle bounds, GlassDockScene scene)
    {
        var rate = FixedRateText(scene.TokensPerSecond);
        var font = CachedFont(RateFontSize, FontStyle.Bold);
        var small = CachedFont(RateUnitSize, FontStyle.Regular);
        var active = scene.TokensPerSecond is > 0;
        var color = scene.TokensPerSecond is null
            ? Muted(scene.Light)
            : scene.Light ? UiPalette.Slate900 : UiPalette.Slate50;
        using var text = new SolidBrush(active ? color : Color.FromArgb(scene.TokensPerSecond is null ? color.A : 170, color));
        using var muted = new SolidBrush(Muted(scene.Light));
        var readout = RateReadoutBoxes(graphics, bounds, font, small);
        if (active)
        {
            var glowBounds = RectangleF.Inflate(readout.Number, 3f, 2f);
            using var glowPath = Rounded(glowBounds, glowBounds.Height / 2f);
            using var glowBrush = new SolidBrush(Color.FromArgb(24, 52, 220, 150));
            graphics.FillPath(glowBrush, glowPath);
        }

        graphics.DrawString(rate, font, text, readout.Number, RateNumberFormat());

        if (active)
        {
            var unitWidth = graphics.MeasureString("tok/s", small, PointF.Empty, MeasureFormat()).Width;
            var dotSize = 2.6f;
            var dotX = readout.Unit.X + (readout.Unit.Width - unitWidth) / 2f - dotSize - 2.2f;
            var dotY = readout.Unit.Y + (readout.Unit.Height - dotSize) / 2f + 0.3f;
            if (dotX >= bounds.X + 1f)
            {
                using var dot = new SolidBrush(Color.FromArgb(225, 52, 220, 150));
                graphics.FillEllipse(dot, dotX, dotY, dotSize, dotSize);
            }
        }

        graphics.DrawString("tok/s", small, muted, readout.Unit, Format(StringAlignment.Center));
    }

    internal const float RateUnitSize = 7.5f;
    private const float RateNumberHeight = 13f;

    internal const float RateFontSize = 11.5f;

    internal readonly record struct RateReadout(RectangleF Number, RectangleF Unit);

    /// <summary>Number and unit boxes. The number fits "888.8" and "88.8K"; the unit is directly under it.</summary>
    internal static RateReadout RateReadoutBoxes(Graphics graphics, Rectangle bounds, Font numberFont, Font unitFont)
    {
        var format = MeasureFormat();
        var numberWidth = Math.Min(bounds.Width, Math.Max(graphics.MeasureString("888.8", numberFont, PointF.Empty, format).Width,
            graphics.MeasureString("88.8K", numberFont, PointF.Empty, format).Width) + 1f);
        var left = bounds.X + (bounds.Width - numberWidth) / 2f;
        var top = bounds.Y + (bounds.Height - RateNumberHeight) / 2f;
        var number = new RectangleF(left, top, numberWidth, RateNumberHeight);
        var unitHeight = Math.Max(8f, unitFont.Size + 1f);
        return new(number, new RectangleF(bounds.X, number.Bottom - 2f, bounds.Width, unitHeight));
    }

    /// <summary>Fixed number box for the rate, right-aligned ahead of the unit.</summary>
    internal static RectangleF RateNumberBox(Graphics graphics, Rectangle bounds, Font font)
    {
        var segoe = string.Equals(font.FontFamily.Name, "Segoe UI", StringComparison.OrdinalIgnoreCase);
        Font? ownedUnit = segoe ? null : new Font(font.FontFamily, RateUnitSize, FontStyle.Regular, GraphicsUnit.Pixel);
        try
        {
            return RateReadoutBoxes(graphics, bounds, font, ownedUnit ?? CachedFont(RateUnitSize, FontStyle.Regular)).Number;
        }
        finally
        {
            ownedUnit?.Dispose();
        }
    }

    /// <summary>One fixed decimal (and K/M/G above 1000) so the text length only changes with magnitude.</summary>
    internal static string FixedRateText(double? value)
    {
        if (value is not { } number || !double.IsFinite(number) || number < 0) return "—";
        var (divisor, suffix) = number switch
        {
            >= 999.95e6 => (1e9, "G"),
            >= 999.95e3 => (1e6, "M"),
            >= 999.95 => (1e3, "K"),
            _ => (1d, ""),
        };
        var scaled = number / divisor;
        return (suffix.Length > 0 && scaled >= 99.95
            ? scaled.ToString("0", System.Globalization.CultureInfo.InvariantCulture)
            : scaled.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture)) + suffix;
    }

    private static void DrawHover(Graphics graphics, RectangleF bounds, bool light, float hoverAmount = 1f)
    {
        var clamped = Math.Clamp(hoverAmount, 0f, 1f);
        if (clamped <= 0.01f) return;
        var alpha = Math.Clamp((int)MathF.Round((light ? 30 : 34) * clamped), 0, 255);
        using var path = Rounded(bounds, Math.Min(10, bounds.Height / 2));
        using var fill = new SolidBrush(light ? UiPalette.Slate900.WithAlpha(alpha) : Color.FromArgb(alpha, 255, 255, 255));
        graphics.FillPath(fill, path);
    }

    private static Font FitFont(Graphics graphics, string text, float width, float size, float minimum, FontStyle style)
    {
        while (true)
        {
            var font = CachedFont(size, style);
            if (size <= minimum || graphics.MeasureString(text, font, PointF.Empty, StringFormat.GenericTypographic).Width <= width) return font;
            size -= .5f;
        }
    }

    private static void DrawCentered(Graphics graphics, string text, Font font, Brush brush, RectangleF bounds) =>
        graphics.DrawString(text, font, brush, bounds, Format(StringAlignment.Center));

    [ThreadStatic]
    private static Dictionary<(int SizeCentipx, FontStyle Style), Font>? _fontCache;
    [ThreadStatic]
    private static StringFormat? _measureFormat, _metricColumnLabelFormat, _rateNumberFormat, _centerEllipsisFormat, _nearEllipsisFormat, _farEllipsisFormat;

    private static Font CachedFont(float size, FontStyle style)
    {
        var cache = _fontCache ??= new Dictionary<(int SizeCentipx, FontStyle Style), Font>(16);
        var centipx = (int)MathF.Round(size * 100f);
        var key = (centipx, style);
        if (cache.TryGetValue(key, out var cached)) return cached;
        var font = new Font("Segoe UI", centipx / 100f, style, GraphicsUnit.Pixel);
        if (cache.Count < 64) cache[key] = font;
        return font;
    }

    private static StringFormat MeasureFormat() =>
        _measureFormat ??= new(StringFormat.GenericTypographic) { FormatFlags = StringFormatFlags.NoWrap | StringFormatFlags.MeasureTrailingSpaces };

    private static StringFormat MetricColumnLabelFormat() =>
        _metricColumnLabelFormat ??= new(StringFormat.GenericTypographic) { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center, FormatFlags = StringFormatFlags.NoWrap | StringFormatFlags.NoClip };

    private static StringFormat RateNumberFormat() =>
        _rateNumberFormat ??= new(StringFormat.GenericTypographic) { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center, FormatFlags = StringFormatFlags.NoWrap | StringFormatFlags.NoClip };

    private static StringFormat Format(StringAlignment alignment) => alignment switch
    {
        StringAlignment.Center => _centerEllipsisFormat ??= CreateEllipsisFormat(StringAlignment.Center),
        StringAlignment.Far => _farEllipsisFormat ??= CreateEllipsisFormat(StringAlignment.Far),
        _ => _nearEllipsisFormat ??= CreateEllipsisFormat(StringAlignment.Near),
    };

    private static StringFormat CreateEllipsisFormat(StringAlignment alignment) => new(StringFormat.GenericTypographic)
    {
        Alignment = alignment,
        LineAlignment = alignment == StringAlignment.Center ? StringAlignment.Center : StringAlignment.Near,
        Trimming = StringTrimming.EllipsisCharacter,
        FormatFlags = StringFormatFlags.NoWrap | StringFormatFlags.MeasureTrailingSpaces,
    };

    /// <summary>Numbers stay neutral for colour restraint; only a critically low remainder turns red.</summary>
    private static Color ValueColor(GlassDockRing ring, bool light)
    {
        if (GlassDockLayout.Band(ring.RemainingPercent) == "red") return Band(ring.RemainingPercent, light);
        return light ? UiPalette.Slate900 : UiPalette.Slate50;
    }

    private static Color Ink(bool light) => light ? UiPalette.Slate900 : Color.FromArgb(255, 255, 255);

    private static Color Muted(bool light) => light ? UiPalette.Slate700.WithAlpha(190) : UiPalette.Slate300.WithAlpha(190);

    private static Color LoadColor(double value, bool light) => value switch
    {
        > 80 => light ? UiPalette.Red600 : Color.FromArgb(255, 107, 107),
        > 50 => light ? Color.FromArgb(202, 138, 4) : Color.FromArgb(252, 196, 64),
        _ => light ? UiPalette.Emerald600 : UiPalette.Emerald400,
    };

    private static Color Band(double? remaining, bool light) => GlassDockLayout.Band(remaining) switch
    {
        "red" => light ? UiPalette.Red600 : Color.FromArgb(255, 99, 99),
        "amber" => light ? Color.FromArgb(194, 120, 3) : Color.FromArgb(252, 196, 64),
        "green" => light ? UiPalette.Emerald600 : Color.FromArgb(52, 220, 150),
        _ => light ? UiPalette.Slate500 : UiPalette.Slate300,
    };

    private static Color Accent(string accent, bool light)
    {
        try
        {
            if (!string.IsNullOrWhiteSpace(accent)) return ColorTranslator.FromHtml(accent);
        }
        catch (Exception error) when (error is ArgumentException or FormatException)
        {
        }

        return light ? Color.FromArgb(79, 70, 229) : UiPalette.Indigo400;
    }

    internal static GraphicsPath Rounded(RectangleF bounds, float radius) => UiPaint.RoundedPath(bounds, radius);
}
