using System.Security.Cryptography;
using System.Text.Json;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed class CodexImportDialog : Form
{
    private readonly CockpitAccountImport _draft;
    private readonly bool _chinese;
    private readonly CheckedListBox _accounts = new()
    {
        Dock = DockStyle.Fill, CheckOnClick = true, IntegralHeight = false,
        BackColor = UiTokens.WindowSurface, ForeColor = UiTokens.Text, BorderStyle = BorderStyle.FixedSingle,
    };
    private readonly Label _status = new() { AutoSize = true, Dock = DockStyle.Fill, ForeColor = UiTokens.Muted };
    private readonly RouterButton _files = new() { AutoSize = true };
    private readonly RouterButton _save = new() { AutoSize = true, Kind = RouterButtonKind.Primary };
    private readonly RouterButton _cancel = new() { AutoSize = true, DialogResult = DialogResult.Cancel };
    private bool _busy;

    internal CodexImportDialog(CockpitAccountImport draft, bool chinese)
    {
        _draft = draft;
        _chinese = chinese;
        Text = T("同步 Cockpit 的 Codex 账号", "Sync Codex accounts from Cockpit");
        StartPosition = FormStartPosition.CenterParent;
        ShowInTaskbar = false;
        MinimizeBox = MaximizeBox = false;
        AutoScaleMode = AutoScaleMode.Font;
        BackColor = UiTokens.WindowContent;
        ForeColor = UiTokens.Text;
        UiDarkWindow.EnableDarkTitleBar(this);
        ClientSize = new Size(500, 370);
        MinimumSize = new Size(400, 330);
        var layout = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 5, Padding = new Padding(14) };
        layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
        foreach (var style in new[] { SizeType.AutoSize, SizeType.AutoSize, SizeType.Percent, SizeType.AutoSize, SizeType.AutoSize })
            layout.RowStyles.Add(new RowStyle(style, style == SizeType.Percent ? 100 : 0));
        var help = new Label
        {
            Dock = DockStyle.Fill, AutoSize = true,
            Text = T("勾选要同步的账号，再保存。TokenBar 会持续读取所选账号的额度，闲置账号在 +N 里查看。",
                "Select the accounts to sync and save. TokenBar keeps their quotas up to date. Open +N for idle accounts."),
        };
        _files.Text = T("导入 JSON 备份…", "Import JSON backup…");
        _files.Click += ChooseFiles;
        _accounts.AccessibleName = T("要保留的 Codex 账号", "Codex accounts to keep");
        _accounts.DisplayMember = nameof(CodexImportChoice.Label);
        _accounts.ItemCheck += (_, change) =>
        {
            if (_busy) return;
            var selected = Selected();
            var id = ((CodexImportChoice)_accounts.Items[change.Index]).AccountId;
            if (change.NewValue == CheckState.Checked) selected.Add(id);
            else selected.Remove(id);
            _save.Enabled = _draft.HasChanges(selected);
        };
        _save.Text = T("保存选择", "Save selection");
        _save.Click += Save;
        _cancel.Text = T("取消", "Cancel");
        var buttons = new FlowLayoutPanel { AutoSize = true, Dock = DockStyle.Fill, FlowDirection = FlowDirection.RightToLeft };
        buttons.Controls.Add(_cancel);
        buttons.Controls.Add(_save);
        layout.Controls.Add(help, 0, 0);
        layout.Controls.Add(_files, 0, 1);
        layout.Controls.Add(_accounts, 0, 2);
        layout.Controls.Add(_status, 0, 3);
        layout.Controls.Add(buttons, 0, 4);
        Controls.Add(layout);
        AcceptButton = _save;
        CancelButton = _cancel;
        ReloadChoices(draft.Choices.Where(choice => choice.AlreadyImported).Select(choice => choice.AccountId).ToHashSet());
        Shown += LoadCockpit;
    }

    private async void LoadCockpit(object? sender, EventArgs args)
    {
        var selected = Selected();
        SetBusy(true);
        _status.Text = T("正在读取本机 Cockpit 账号…", "Reading local Cockpit accounts…");
        try
        {
            var count = await Task.Run(_draft.ReadCockpit);
            if (IsDisposed || Disposing) return;
            ReloadChoices(selected);
            _status.Text = count == 0 ? T("本机 Cockpit 中没有可同步的 Codex 订阅账号。", "No Codex subscription accounts were found in the local Cockpit library.")
                : T($"找到 {count} 个本机 Cockpit 账号。", $"Found {count} local Cockpit accounts.");
        }
        catch (Exception e) when (IsImportError(e))
        {
            if (!IsDisposed && !Disposing)
                _status.Text = T("无法读取本机 Cockpit 账号。", "Could not read local Cockpit accounts.");
        }
        catch (Exception e)
        {
            AppDiagnostics.Record("codex-import", e);
            if (!IsDisposed && !Disposing)
                _status.Text = T("无法读取本机 Cockpit 账号。", "Could not read local Cockpit accounts.");
        }
        finally { SetBusy(false); }
    }

    private string T(string chinese, string english) => _chinese ? chinese : english;
    private HashSet<string> Selected() => _accounts.CheckedItems.Cast<CodexImportChoice>()
        .Select(choice => choice.AccountId).ToHashSet(StringComparer.Ordinal);

    private void ReloadChoices(HashSet<string> selected)
    {
        _accounts.BeginUpdate();
        _accounts.Items.Clear();
        foreach (var choice in _draft.Choices.OrderBy(choice => choice.Label, StringComparer.CurrentCultureIgnoreCase))
            _accounts.Items.Add(choice, selected.Contains(choice.AccountId));
        _accounts.EndUpdate();
        _save.Enabled = !_busy && _draft.HasChanges(selected);
    }

    private async void ChooseFiles(object? sender, EventArgs args)
    {
        using var picker = new OpenFileDialog
        {
            Title = T("选择 Cockpit 导出的 Codex 账号", "Choose Codex accounts exported by Cockpit"),
            Filter = "JSON (*.json)|*.json", Multiselect = true, CheckFileExists = true, RestoreDirectory = true,
        };
        if (picker.ShowDialog(this) != DialogResult.OK) return;
        var files = picker.FileNames;
        var selected = Selected();
        SetBusy(true);
        try
        {
            var skipped = await Task.Run(() => _draft.ReadExports(files));
            if (IsDisposed || Disposing) return;
            ReloadChoices(selected);
            _status.Text = skipped == 0
                ? T("勾选要保留的账号，然后保存。", "Check the accounts to keep, then save.")
                : T($"已跳过 {skipped} 个非订阅账号或不完整的登录。", $"Skipped {skipped} entries without a supported subscription sign-in.");
        }
        catch (Exception e) when (IsImportError(e))
        {
            if (!IsDisposed && !Disposing)
                _status.Text = T("无法读取这批文件。请选择 Cockpit 导出的 Codex 账号 JSON（总计最多 32 MB）。",
                    "Could not read these files. Choose Codex JSON exported by Cockpit (up to 32 MB total).");
        }
        catch (Exception e)
        {
            AppDiagnostics.Record("codex-import", e);
            if (!IsDisposed && !Disposing)
                _status.Text = T("无法读取这批文件，请重试。", "Could not read these files. Please try again.");
        }
        finally { SetBusy(false); }
    }

    private async void Save(object? sender, EventArgs args)
    {
        var selected = Selected();
        SetBusy(true);
        var saved = false;
        try
        {
            await Task.Run(() => _draft.Save(selected));
            saved = true;
        }
        catch (Exception e) when (IsImportError(e))
        {
            if (!IsDisposed && !Disposing)
                _status.Text = T("保存失败。每次最多保留 64 个账号，请检查数量和数据目录后重试。",
                    "Could not save. Check the data folder and the 64-account limit, then retry.");
        }
        catch (Exception e)
        {
            AppDiagnostics.Record("codex-import", e);
            if (!IsDisposed && !Disposing)
                _status.Text = T("保存失败，请重试。", "Could not save. Please try again.");
        }
        finally
        {
            SetBusy(false);
        }
        if (saved && !IsDisposed && !Disposing) DialogResult = DialogResult.OK;
    }

    internal static bool IsImportError(Exception e) => e is IOException or JsonException or CryptographicException
        or UnauthorizedAccessException or InvalidDataException or ArgumentException or PlatformNotSupportedException;

    private void SetBusy(bool busy)
    {
        _busy = busy;
        if (IsDisposed || Disposing) return;
        UseWaitCursor = busy;
        _files.Enabled = _accounts.Enabled = _cancel.Enabled = !busy;
        _save.Enabled = !busy && _draft.HasChanges(Selected());
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        if (_busy && e.CloseReason == CloseReason.UserClosing) e.Cancel = true;
        base.OnFormClosing(e);
    }
}
