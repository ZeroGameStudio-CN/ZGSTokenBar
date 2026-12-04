using System.Drawing;
using System.Drawing.Imaging;
using ZGSTokenBar.Core;
using ZGSTokenBar.App;

internal partial class Program
{
    static void RenderLocalizationCaptures(string outputDirectory)
    {
        Directory.CreateDirectory(outputDirectory);
        foreach (var locale in new[] { "zh-CN", "en" })
        {
            foreach (var dpi in new[] { 96, 144, 192 })
            {
                using var settingsForm = new SettingsForm(new AppSettings { Locale = locale }, dpi);
                settingsForm.Location = new Point(-20_000, -20_000);
                settingsForm.Show();
                System.Windows.Forms.Application.DoEvents();
                using var settingsBitmap = new Bitmap(settingsForm.Width, settingsForm.Height, PixelFormat.Format32bppPArgb);
                settingsForm.DrawToBitmap(settingsBitmap, new Rectangle(Point.Empty, settingsBitmap.Size));
                settingsForm.Hide();
                var path = Path.Combine(outputDirectory, $"native-localization-{locale}-{dpi}dpi.png");
                settingsBitmap.Save(path, ImageFormat.Png);
                Console.WriteLine(path);
            }
        }
    }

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

                    form.SelectPageForRendering("advanced");
                    form.ScrollViewport.AutoScrollPosition = Point.Empty;
                    System.Windows.Forms.Application.DoEvents();
                    using var advanced = CaptureSettingsForm(form);

                    form.SelectPageForRendering("about");
                    System.Windows.Forms.Application.DoEvents();
                    using var bottom = CaptureSettingsForm(form);
                    form.Hide();

                    var gap = Math.Max(16, dpi / 6);
                    using var composite = new Bitmap(
                        top.Width + gap + advanced.Width + gap + bottom.Width,
                        Math.Max(top.Height, Math.Max(advanced.Height, bottom.Height)),
                        PixelFormat.Format32bppPArgb);
                    using (var graphics = Graphics.FromImage(composite))
                    {
                        graphics.Clear(Color.FromArgb(7, 7, 7));
                        graphics.DrawImageUnscaled(top, 0, 0);
                        graphics.DrawImageUnscaled(advanced, top.Width + gap, 0);
                        graphics.DrawImageUnscaled(bottom, top.Width + gap + advanced.Width + gap, 0);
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

    // The "providers" page with the Bar display toggles (synthetic dock items, one hidden), scrolled
    // so the "Bar 显示项目" section is at the top; zh-CN and en at 144 DPI.
    static void RenderSettingsDockCapture(string outputDirectory)
    {
        Directory.CreateDirectory(outputDirectory);
        DockVisibilityEntry[] items =
        [
            new("card:codex-1", "Codex", "1 · a***e@example.com", null, true),
            new("card:codex-2", "Codex", "2 · d***r@example.com", null, false),
            new("card:claude", "Claude", null, null, true),
            new("zgstokenbar.usage.grok", "Grok", null, null, true),
            new("zgstokenbar.usage.antigravity", "Antigravity", null, null, true),
            new("router", "Router", null, null, true),
        ];
        foreach (var locale in new[] { "zh-CN", "en" })
        {
            var settings = new AppSettings { Locale = locale, BackgroundPalette = "midnight", HiddenDockItems = ["card:codex-2"] };
            using var form = new SettingsForm(settings, 144, renderOnly: true, dockItems: items);
            form.Show();
            System.Windows.Forms.Application.DoEvents();
            LayoutControlTree(form);
            form.SelectPageForRendering("providers");
            form.SetScrollOffsetForAcceptance(0);
            System.Windows.Forms.Application.DoEvents();
            var note = DescendantControls(form).OfType<System.Windows.Forms.Label>()
                .First(label => label.Text.StartsWith("Bar 显示项目", StringComparison.Ordinal) || label.Text.StartsWith("Bar items", StringComparison.Ordinal));
            // DrawToBitmap ignores the themed scroll offset, so the rows above the "Bar items" section
            // are hidden for this capture instead; the section then renders at the top of the page.
            var row = note.Parent!;
            var stack = row.Parent!;
            var index = stack.Controls.GetChildIndex(row);
            Check(index > 0, "the Bar display toggles follow the provider toggles");
            for (var i = 0; i < index; i++) stack.Controls[i].Visible = false;
            LayoutControlTree(form);
            form.SetScrollOffsetForAcceptance(0);
            System.Windows.Forms.Application.DoEvents();
            using var bitmap = CaptureSettingsForm(form);
            form.Hide();
            var path = Path.GetFullPath(Path.Combine(outputDirectory, $"settings-dock-items-{locale}-144dpi.png"));
            bitmap.Save(path, ImageFormat.Png);
            Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height}");
        }
    }

    static void RenderSettingsAntigravityCapture(string outputDirectory)
    {
        Directory.CreateDirectory(outputDirectory);
        string[] groups = ["Gemini Models", "Claude and GPT models", "Gemini 4 Argon"];
        foreach (var (locale, primary, groupsOrNone) in new (string, string, string[])[]
                 {
                     ("zh-CN", "argon", groups), ("en", "argon", groups), ("zh-CN", "auto", groups), ("zh-CN", "argon", []),
                 })
        {
            var settings = new AppSettings { Locale = locale, BackgroundPalette = "midnight", AntigravityPrimaryGroup = primary };
            using var form = new SettingsForm(settings, 144, renderOnly: true, antigravityGroups: groupsOrNone);
            form.Show();
            System.Windows.Forms.Application.DoEvents();
            LayoutControlTree(form);
            form.SelectPageForRendering("providers");
            form.SetScrollOffsetForAcceptance(0);
            System.Windows.Forms.Application.DoEvents();
            var combo = DescendantControls(form).First(control => "settings.antigravity.primary-group".Equals(control.Tag));
            var selected = combo.GetType().GetProperty("SelectedItem")!.GetValue(combo)?.ToString() ?? "";
            var choices = string.Join(" | ", ((System.Collections.IEnumerable)combo.GetType().GetProperty("Items")!.GetValue(combo)!).Cast<object>());
            Check(primary == "auto" ? selected.Contains("自动") : selected.Contains("Argon"), "the Antigravity primary group dropdown selects " + primary);
            var row = combo.Parent!;
            var stack = row.Parent!;
            var index = stack.Controls.GetChildIndex(row);
            // Same scroll workaround as the dock capture: show the page from the Antigravity toggle on.
            for (var i = 0; i < Math.Max(0, index - 1); i++) stack.Controls[i].Visible = false;
            LayoutControlTree(form);
            form.SetScrollOffsetForAcceptance(0);
            System.Windows.Forms.Application.DoEvents();
            using var bitmap = CaptureSettingsForm(form);
            form.Hide();
            var suffix = groupsOrNone.Length == 0 ? "-undetected" : "";
            var path = Path.GetFullPath(Path.Combine(outputDirectory, $"settings-antigravity-{primary}-{locale}{suffix}-144dpi.png"));
            bitmap.Save(path, ImageFormat.Png);
            Console.WriteLine($"{path} {bitmap.Width}x{bitmap.Height} selected={selected} choices={choices}");
        }
    }

    static Bitmap CaptureSettingsForm(SettingsForm form)
    {
        var bitmap = new Bitmap(form.Width, form.Height, PixelFormat.Format32bppPArgb);
        form.DrawToBitmap(bitmap, new Rectangle(Point.Empty, bitmap.Size));
        return bitmap;
    }
}
