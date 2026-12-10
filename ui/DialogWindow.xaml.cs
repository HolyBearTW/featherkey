using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
namespace Shanjie_UI;

internal enum DialogResult { None, Primary, Secondary }

/// <summary>Set <see cref="Cancel"/> to keep the dialog open after a button or a close request.</summary>
internal sealed class DialogClosing { public bool Cancel { get; set; } }

/// <summary>
/// 取代 ContentDialog 的獨立玻璃視窗，版面與更新視窗相同。由 <see cref="Glass.GlassWindow"/> 的 owner 擁有：
/// 開著時停用 owner、置中在它上方、不佔工作列。按鈕與事件比照 ContentDialog：主要、次要與關閉三顆，
/// 按下時先觸發對應事件，事件沒取消才關閉並回傳結果；Esc 等同關閉、Enter 按預設按鈕。
/// </summary>
public sealed partial class DialogWindow : UserControl
{
    const double DialogWidth = 440, ShortestHeight = 200, TallestHeight = 640;
    readonly TaskCompletionSource<DialogResult> done = new();
    DialogResult result;
    Glass.GlassWindow? host;

    internal DialogWindow(string title, object content)
    {
        InitializeComponent();
        TitleText.Text = title;
        Body.Content = content is string text
            ? new TextBlock { Text = text, Style = (Style)Root.Resources["DialogMessage"] }
            : content;
        PrimaryButtonText = SecondaryButtonText = CloseButtonText = "";
    }

    internal string PrimaryButtonText { get => Label(PrimaryButton); set => Label(PrimaryButton, value); }
    internal string SecondaryButtonText { get => Label(SecondaryButton); set => Label(SecondaryButton, value); }
    internal string CloseButtonText { get => Label(DismissButton); set => Label(DismissButton, value); }
    internal bool IsPrimaryButtonEnabled { get => PrimaryButton.IsEnabled; set => PrimaryButton.IsEnabled = value; }
    internal bool IsSecondaryButtonEnabled { get => SecondaryButton.IsEnabled; set => SecondaryButton.IsEnabled = value; }
    /// <summary>The button Enter presses and the one focused on opening; <see cref="DialogResult.None"/> is the close button.</summary>
    internal DialogResult DefaultButton { get; set; } = DialogResult.None;

    internal event Action<DialogWindow, DialogClosing>? PrimaryButtonClick, SecondaryButtonClick, Closing;

    /// <summary>The window while the dialog is open, for checks that look at it.</summary>
    internal Glass.GlassWindow? Host => host;
    internal ScrollViewer ContentScroller => Scroller;
    internal object BodyContent => Body.Content;

    static string Label(Button button) => button.Content as string ?? "";
    static void Label(Button button, string text) { button.Content = text; button.Visibility = text.Length > 0 ? Visibility.Visible : Visibility.Collapsed; }

    internal Task<DialogResult> ShowAsync(Glass.GlassWindow owner, ElementTheme theme)
    {
        if (host is not null) return done.Task;
        Root.RequestedTheme = theme;
        host = new Glass.GlassWindow(this, TitleText.Text, DialogWidth, ShortestHeight, resizable: false, owner: owner) { Tint = owner.Tint, PureBlack = owner.PureBlack };
        host.SetCaption(AppTitleBar);
        host.CanClose = () => Allow(DialogResult.None);
        host.Closed += (_, _) => done.TrySetResult(result);
        Root.Loaded += Fit;
        host.Revealed += (_, _) => Default()?.Focus(FocusState.Programmatic);
        host.Show();
        return done.Task;
    }

    /// <summary>Closes as the close button would, unless <see cref="Closing"/> keeps it open.</summary>
    internal void Hide() { if (host is not null && Allow(DialogResult.None)) host.Close(); }

    /// <summary>Measured at the dialog's width, the window takes the content's height up to <see cref="TallestHeight"/>; longer content scrolls.</summary>
    void Fit(object sender, RoutedEventArgs args)
    {
        Root.Loaded -= Fit;
        Root.Measure(new Windows.Foundation.Size(DialogWidth, double.PositiveInfinity));
        host?.Fit(Math.Clamp(Math.Ceiling(Root.DesiredSize.Height), ShortestHeight, TallestHeight));
    }

    bool Allow(DialogResult closing)
    {
        var request = new DialogClosing();
        Closing?.Invoke(this, request);
        if (request.Cancel) return false;
        result = closing;
        return true;
    }

    void Press(DialogResult button)
    {
        var click = new DialogClosing();
        (button == DialogResult.Primary ? PrimaryButtonClick : button == DialogResult.Secondary ? SecondaryButtonClick : null)?.Invoke(this, click);
        if (!click.Cancel && host is not null && Allow(button)) host.Close();
    }

    Button? Default()
    {
        var button = DefaultButton switch { DialogResult.Primary => PrimaryButton, DialogResult.Secondary => SecondaryButton, _ => DismissButton };
        return button.Visibility == Visibility.Visible && button.IsEnabled ? button : null;
    }

    void Primary(object sender, RoutedEventArgs args) => Press(DialogResult.Primary);
    void Secondary(object sender, RoutedEventArgs args) => Press(DialogResult.Secondary);
    void Dismiss(object sender, RoutedEventArgs args) => Press(DialogResult.None);
    void CloseWindow(object sender, RoutedEventArgs args) => Hide();

    void KeyPressed(object sender, KeyRoutedEventArgs args)
    {
        if (args.Key == Windows.System.VirtualKey.Escape) { args.Handled = true; Hide(); }
        // A focused button already takes Enter itself; elsewhere Enter is the default button.
        else if (args.Key == Windows.System.VirtualKey.Enter && args.OriginalSource is not Microsoft.UI.Xaml.Controls.Primitives.ButtonBase && Default() is { } button)
        { args.Handled = true; Press(button == PrimaryButton ? DialogResult.Primary : button == SecondaryButton ? DialogResult.Secondary : DialogResult.None); }
    }
}
