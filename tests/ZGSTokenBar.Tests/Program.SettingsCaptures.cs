using System.Drawing;
using System.Drawing.Imaging;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;

internal partial class Program
{
    static void RenderSettingsCaptures(string outputDirectory)
    {
        Directory.CreateDirectory(outputDirectory);
        foreach (var locale in new[] { "zh-CN", "en" })
        {
            foreach (var dpi in new[] { 96, 144, 192 })
            {
                foreach (var viewport in new[] { "default", "constrained" })
                {
                    var constrained = string.Equals(viewport, "constrained", StringComparison.Ordinal);
                    var settings = new AppSettings
                    {
                        Locale = locale,
                        OpenAtLogin = true,
                        EnableAnimations = true,
                        BackgroundPalette = "midnight",
                    };
                    using var form = new SettingsForm(
                        settings,
                        dpi,
                        renderOnly: true,
                        renderWorkingArea: constrained ? new Rectangle(0, 0, 1024, 720) : null);
                    form.Show();
                    System.Windows.Forms.Application.DoEvents();
                    LayoutControlTree(form);

                    form.ShowDirtyStateForRendering();
                    form.SelectPageForRendering("general");
                    form.ScrollViewport.AutoScrollPosition = Point.Empty;
                    using var top = CaptureSettingsForm(form);

                    form.SelectPageForRendering("providers");
                    form.ScrollViewport.AutoScrollPosition = Point.Empty;
                    System.Windows.Forms.Application.DoEvents();
                    using var modules = CaptureSettingsForm(form);

                    form.SelectPageForRendering("display");
                    System.Windows.Forms.Application.DoEvents();
                    using var bottom = CaptureSettingsForm(form);
                    form.Hide();

                    var gap = Math.Max(16, dpi / 6);
                    using var composite = new Bitmap(
                        top.Width + gap + modules.Width + gap + bottom.Width,
                        Math.Max(top.Height, Math.Max(modules.Height, bottom.Height)),
                        PixelFormat.Format32bppPArgb);
                    using (var graphics = Graphics.FromImage(composite))
                    {
                        graphics.Clear(Color.FromArgb(7, 7, 7));
                        graphics.DrawImageUnscaled(top, 0, 0);
                        graphics.DrawImageUnscaled(modules, top.Width + gap, 0);
                        graphics.DrawImageUnscaled(bottom, top.Width + gap + modules.Width + gap, 0);
                    }

                    var path = Path.GetFullPath(Path.Combine(
                        outputDirectory,
                        $"settings-{locale}-{dpi}dpi-{viewport}.png"));
                    composite.Save(path, ImageFormat.Png);
                    Console.WriteLine($"{path} {composite.Width}x{composite.Height}");
                }
            }
        }
    }

    static Bitmap CaptureSettingsForm(SettingsForm form)
    {
        var bitmap = new Bitmap(form.Width, form.Height, PixelFormat.Format32bppPArgb);
        form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
        return bitmap;
    }
}
