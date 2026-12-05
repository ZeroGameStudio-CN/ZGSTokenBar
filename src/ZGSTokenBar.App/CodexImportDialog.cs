using System.Security.Cryptography;
using System.Text.Json;
using ZGSTokenBar.Core;

namespace ZGSTokenBar.App;

internal sealed class CodexImportDialog : Form
{
    private readonly CockpitAccountImport _draft;
    private readonly bool _chinese;
    private readonly CheckedListBox _accounts = new() { Dock = DockStyle.Fill, CheckOnClick = true, IntegralHeight = false };
    private readonly Label _status = new() { AutoSize = true, Dock = DockStyle.Fill };
    private readonly Button _files = new() { AutoSize = true };
    private readonly Button _save = new() { AutoSize = true };
    private readonly Button _cancel = new() { AutoSize = true, DialogResult = DialogResult.Cancel };
    private bool _busy;

    internal CodexImportDialog(CockpitAccountImport draft, bool chinese)
    {
        _draft = draft;
        _chinese = chinese;
        Text = T("从 Cockpit 导入 Codex 账号", "Import Codex accounts from Cockpit");
        StartPosition = FormStartPosition.CenterParent;
        ShowInTaskbar = false;
        MinimizeBox = MaximizeBox = false;
        AutoScaleMode = AutoScaleMode.Font;
        ClientSize = new Size(500, 370);
        MinimumSize = new Size(400, 330);
        var layout = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 5, Padding = new Padding(14) };
        layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
        foreach (var style in new[] { SizeType.AutoSize, SizeType.AutoSize, SizeType.Percent, SizeType.AutoSize, SizeType.AutoSize })
            layout.RowStyles.Add(new RowStyle(style, style == SizeType.Percent ? 100 : 0));
        var help = new Label
        {
            Dock = DockStyle.Fill, AutoSize = true,
            Text = T("在 Cockpit 的 Codex 账号页导出 JSON，然后选择文件并勾选账号。取消勾选已导入的账号会移除它在 TokenBar 保存的登录信息。",
                "Export JSON from Cockpit’s Codex accounts page, choose files, then check the accounts to keep. Unchecking a saved account removes its sign-in from TokenBar."),
        };
        _files.Text = T("选择导出文件…", "Choose export files…");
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
        _status.Text = T("保存后立即生效。闲置账号可从 +N 查看，沿用你的显示档位。",
            "Changes apply on save. Idle accounts appear in +N according to your display filters.");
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
            ReloadChoices(selected);
            _status.Text = skipped == 0
                ? T("勾选要保留的账号，然后保存。", "Check the accounts to keep, then save.")
                : T($"已跳过 {skipped} 个非订阅账号或不完整的登录。", $"Skipped {skipped} entries without a supported subscription sign-in.");
        }
        catch (Exception e) when (IsImportError(e))
        {
            _status.Text = T("无法读取这批文件。请选择 Cockpit 导出的 Codex 账号 JSON（总计最多 32 MB）。",
                "Could not read these files. Choose Codex JSON exported by Cockpit (up to 32 MB total).");
        }
        finally { SetBusy(false); }
    }

    private async void Save(object? sender, EventArgs args)
    {
        var selected = Selected();
        SetBusy(true);
        try
        {
            await Task.Run(() => _draft.Save(selected));
            SetBusy(false);
            DialogResult = DialogResult.OK;
        }
        catch (Exception e) when (IsImportError(e))
        {
            SetBusy(false);
            _status.Text = T("保存失败。每次最多保留 64 个账号，请检查数量和数据目录后重试。",
                "Could not save. Check the data folder and the 64-account limit, then retry.");
        }
    }

    internal static bool IsImportError(Exception e) => e is IOException or JsonException or CryptographicException
        or UnauthorizedAccessException or InvalidDataException or ArgumentException or PlatformNotSupportedException;

    private void SetBusy(bool busy)
    {
        _busy = busy;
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
