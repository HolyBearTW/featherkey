using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Shanjie_UI.Setup;

namespace Shanjie_UI;

// 關於：名片顯示版本與一行更新狀態，按「檢查更新」一律開對話框，結果、說明、下載進度與重試都在裡面。
// 第一次打開「關於」時自動查一次；背景排程與卡片見 UpdateNotice。
public sealed partial class MainWindow
{
    private UpdateService? updates;
    private CancellationTokenSource? updateWork;
    private ContentDialog? updateDialog;
    private TextBlock? updateDialogStatus, updateDialogNotes;
    private ProgressBar? updateDialogProgress;
    private HyperlinkButton? updateDialogSwitch;
    private bool updateDialogPending;

    private void StartUpdateCheck()
    {
        if (updates is not null) return;
        updates = new UpdateService(UpdateService.RunningVersion(), UpdateService.DataFolder());
        updates.Changed += (_, _) => DispatcherQueue.TryEnqueue(RenderUpdate);
        Closed += (_, _) => { updateWork?.Cancel(); updates.Dispose(); };
        UpdateChannelChoice.SelectedIndex = (int)updates.Channel;
        UpdateChannelChoice.RegisterPropertyChangedCallback(Controls.Segmented.SelectedIndexProperty, (_, _) => ChangeUpdateChannel());
        var notice = new UpdateNotice(UpdateService.DataFolder());
        AutoUpdateToggle.IsOn = notice.Enabled;
        AutoUpdateToggle.RegisterPropertyChangedCallback(Controls.SettingToggle.IsOnProperty, (_, _) => notice.Enabled = AutoUpdateToggle.IsOn);
        RenderUpdate();
        RunUpdate(updates.CheckAsync);
    }

    /// <summary>右下角卡片的「查看更新」：切到「關於」並開更新對話框。視窗還沒載入時等載入後再開。</summary>
    internal void ShowUpdate()
    {
        ShowSection(Pages.About);
        if (Root.XamlRoot is not null) { _ = OpenUpdateDialog(); return; }
        if (updateDialogPending) return;
        updateDialogPending = true;
        Root.Loaded += OpenWhenLoaded;
        void OpenWhenLoaded(object sender, RoutedEventArgs args) { Root.Loaded -= OpenWhenLoaded; updateDialogPending = false; _ = OpenUpdateDialog(); }
    }

    private void ChangeUpdateChannel()
    {
        if (updates is not { } u) return;
        // 選項順序與 UpdateChannel 相同：正式版、開發版。
        var channel = (UpdateChannel)Math.Clamp(UpdateChannelChoice.SelectedIndex, 0, (int)UpdateChannel.Nightly);
        if (channel != u.Channel && u.SetChannel(channel)) RunUpdate(u.CheckAsync);
    }

    private void RunUpdate(Func<CancellationToken, Task> work)
    {
        updateWork?.Cancel();
        updateWork = new CancellationTokenSource();
        _ = Guard(work(updateWork.Token));
        // 失敗由服務放進 State／Error。
        static async Task Guard(Task task) { try { await task; } catch (Exception) { } }
    }

    private static string Size(long bytes) => $"{bytes / 1024.0 / 1024:0.#} MB";
    private static string ReleaseName(UpdateRelease r) => $"{r.Label} {r.Version}";

    private void RenderUpdate()
    {
        if (updates is not { } u) return;
        var latest = u.Latest;
        string? status = u.State switch
        {
            UpdateState.Checking => "正在檢查更新…",
            UpdateState.UpToDate => "已是最新版本",
            UpdateState.Available or UpdateState.Ready when latest is not null => $"有新版本 {latest.Version}",
            UpdateState.Downloading when latest is not null => $"正在下載 {latest.Version}：{u.DownloadProgress:P0}",
            UpdateState.Installing => "正在開啟安裝程式…",
            UpdateState.Failed => "更新未完成",
            _ => null,
        };
        AboutVersion.Text = status is null ? $"版本 {u.CurrentVersion}" : $"版本 {u.CurrentVersion} · {status}";
        UpdateButton.Style = ButtonStyle(u.State);
        UpdateChannelChoice.IsEnabled = u.State is not (UpdateState.Checking or UpdateState.Downloading or UpdateState.Installing);
        RenderUpdateDialog();
    }

    /// <summary>有動作可做（下載、安裝）時用強調色；其餘狀態用主題的一般按鈕。不可設成 null，那會退回系統原生按鈕。</summary>
    internal static Style ButtonStyle(UpdateState state) =>
        (Style)Application.Current.Resources[state is UpdateState.Available or UpdateState.Ready ? "SjAccentButton" : "SjTextButton"];

    private void UpdateAction(object sender, RoutedEventArgs args) => _ = OpenUpdateDialog();

    /// <summary>開更新對話框；手上沒有結果（沒查過、已是最新或查詢失敗）時順便重查一次。</summary>
    private async Task OpenUpdateDialog()
    {
        StartUpdateCheck();
        if (updates is not { } u || updateDialog is not null) return;
        if (u.State is UpdateState.Idle or UpdateState.UpToDate || u.State is UpdateState.Failed && u.Latest is null) RunUpdate(u.CheckAsync);
        updateDialogStatus = new TextBlock { Style = (Style)Application.Current.Resources["SjBody"], TextWrapping = TextWrapping.Wrap };
        updateDialogProgress = new ProgressBar { Minimum = 0, Maximum = 1, Margin = new Thickness(0, 4, 0, 0) };
        updateDialogSwitch = new HyperlinkButton { Padding = new Thickness(0) };
        updateDialogSwitch.Click += (_, _) => { if (updates is { } s && s.Choices.FirstOrDefault(c => c != s.Latest) is { } other) s.Choose(other); };
        updateDialogNotes = new TextBlock { Style = (Style)Application.Current.Resources["SjBody"], TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };
        var panel = new StackPanel { Spacing = 8, MinWidth = 420 };
        panel.Children.Add(updateDialogStatus);
        panel.Children.Add(updateDialogProgress);
        panel.Children.Add(updateDialogSwitch);
        panel.Children.Add(new ScrollViewer { Content = updateDialogNotes, MaxHeight = 360, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled, Padding = new Thickness(0, 0, 12, 0) });
        var dialog = new ContentDialog { XamlRoot = Root.XamlRoot, Content = panel, SecondaryButtonText = "在 GitHub 查看", DefaultButton = ContentDialogButton.Primary };
        // 兩個按鈕都不關窗：下載在對話框裡跑，GitHub 頁開在瀏覽器。
        dialog.PrimaryButtonClick += (_, e) => { e.Cancel = true; StartInstall(); };
        dialog.SecondaryButtonClick += (_, e) => { e.Cancel = true; OpenReleasePage(); };
        updateDialog = dialog;
        RenderUpdateDialog();
        try { await dialog.ShowAsync(); }
        catch (Exception) { } // 另一個對話框開著時無法再開；名片仍顯示狀態，可以稍後再按。
        finally { updateDialog = null; updateDialogStatus = updateDialogNotes = null; updateDialogProgress = null; updateDialogSwitch = null; }
    }

    private void RenderUpdateDialog()
    {
        if (updates is not { } u || updateDialog is not { } dialog || updateDialogStatus is null || updateDialogNotes is null || updateDialogProgress is null || updateDialogSwitch is null) return;
        var latest = u.Latest;
        bool offer = latest is not null && u.State is UpdateState.Available or UpdateState.Ready or UpdateState.Failed;
        dialog.Title = latest is not null && u.State is not UpdateState.UpToDate ? $"輕羽注音 {ReleaseName(latest)}" : "檢查更新";
        updateDialogStatus.Text = u.State switch
        {
            UpdateState.Checking or UpdateState.Idle => "正在向 GitHub 查詢…",
            UpdateState.UpToDate => $"目前的 {u.CurrentVersion} 已是最新版本。",
            UpdateState.Available or UpdateState.Ready when latest is not null => $"目前 {u.CurrentVersion}。新版 {Size(latest.SizeBytes)}，{latest.PublishedAt.LocalDateTime:M 月 d 日}發布；個人詞庫、學習與設定都會保留。",
            UpdateState.Downloading when latest is not null => $"正在下載：{u.DownloadProgress:P0}",
            UpdateState.Installing => "正在開啟安裝程式；裝完會自動開啟新版。",
            UpdateState.Failed => u.Error ?? "更新未完成，稍後再試。",
            _ => "",
        };
        updateDialogProgress.Visibility = u.State is UpdateState.Checking or UpdateState.Downloading or UpdateState.Installing ? Visibility.Visible : Visibility.Collapsed;
        updateDialogProgress.IsIndeterminate = u.State is not UpdateState.Downloading;
        updateDialogProgress.Value = u.DownloadProgress;
        var other = u.Choices.FirstOrDefault(c => c != latest);
        updateDialogSwitch.Visibility = other is not null && offer ? Visibility.Visible : Visibility.Collapsed;
        updateDialogSwitch.Content = other is null ? "" : $"改選{ReleaseName(other)}";
        updateDialogNotes.Text = latest is not null && u.State is not UpdateState.UpToDate ? latest.Notes : "";
        updateDialogNotes.Visibility = updateDialogNotes.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        dialog.PrimaryButtonText = !offer ? "" : u.State is UpdateState.Failed ? "重試" : "下載並安裝";
        dialog.IsPrimaryButtonEnabled = offer;
        dialog.CloseButtonText = offer ? "稍後" : u.State is UpdateState.Downloading ? "在背景繼續" : "關閉";
    }

    private void StartInstall()
    {
        if (updates is not { } u || u.Latest is null) return;
        if (u.State is UpdateState.Available or UpdateState.Ready or UpdateState.Failed) RunUpdate(token => DownloadAndInstall(u, token));
    }

    /// <summary>下載並開啟安裝程式；右下角的通知卡片隨即關閉。安裝視窗出現後才關閉設定，失敗時留在對話框可重試。</summary>
    private async Task DownloadAndInstall(UpdateService u, CancellationToken token)
    {
        using var started = new EventWaitHandle(false, EventResetMode.ManualReset, UpdateService.UpdateStartedEvent);
        started.Set();
        if (await u.DownloadAndInstallAsync(token)) DispatcherQueue.TryEnqueue(Close);
        else started.Reset();
    }

    /// <summary>有新版時開它的 Release；已是最新時開目前版本的（開發版的舊 tag 會被刪，改開 Releases 列表）。</summary>
    private void OpenReleasePage()
    {
        if (updates is not { } u) return;
        string page = u.Latest is { } latest && u.State is not UpdateState.UpToDate ? latest.PageUrl
            : UpdateService.IsNightly(u.CurrentVersion) ? "https://github.com/tavricccc/featherkey/releases"
            : $"https://github.com/tavricccc/featherkey/releases/tag/v{u.CurrentVersion}";
        Open(page);
    }

    private void OpenLicenses(object sender, RoutedEventArgs args) =>
        Open(Path.GetFullPath(Path.Combine(AppContext.BaseDirectory, "..", "LICENSES")));

    private static void Open(string target)
    {
        try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(target) { UseShellExecute = true })?.Dispose(); }
        catch (Exception) { }
    }
}
