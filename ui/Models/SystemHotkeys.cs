using Microsoft.Win32;
namespace Shanjie_UI.Models;

/// <summary>
/// The Windows input-language hotkeys a single Shift tap can be confused with, read (never written) from
/// <c>HKCU\Keyboard Layout\Toggle</c> as upstream's settings do (BopoMola #269): code 1 is left Alt+Shift,
/// 2 is Ctrl+Shift, 3 is unassigned. <c>Language Hotkey</c> wins over the legacy <c>Hotkey</c>.
/// </summary>
public static class SystemHotkeys
{
    [Flags]
    public enum Shift { None = 0, AltShift = 1, CtrlShift = 2 }

    public static Shift Classify(string? language, string? legacy, string? layout)
    {
        static string? Clean(string? value) => string.IsNullOrWhiteSpace(value) ? null : value.Trim();
        string? lang = Clean(language) ?? Clean(legacy), lay = Clean(layout);
        bool Has(string code) => lang == code || lay == code;
        return (Has("1") ? Shift.AltShift : Shift.None) | (Has("2") ? Shift.CtrlShift : Shift.None);
    }

    public static Shift Read()
    {
        try
        {
            using var key = Registry.CurrentUser.OpenSubKey(@"Keyboard Layout\Toggle", false);
            if (key is null) return Shift.None;
            string? Text(string name) => key.GetValue(name) as string is { Length: <= 32 } s ? s : null;
            return Classify(Text("Language Hotkey"), Text("Hotkey"), Text("Layout Hotkey"));
        }
        catch (Exception ex) when (ex is System.Security.SecurityException or UnauthorizedAccessException or IOException) { return Shift.None; }
    }

    /// <summary>The note under the Shift choice, or empty when no system hotkey uses Shift.</summary>
    public static string Note(Shift active, bool rightOnly)
    {
        string keys = active switch
        {
            Shift.AltShift | Shift.CtrlShift => "左 Alt＋Shift 與 Ctrl＋Shift",
            Shift.AltShift => "左 Alt＋Shift",
            Shift.CtrlShift => "Ctrl＋Shift",
            _ => "",
        };
        if (keys.Length == 0) return "";
        string fix = rightOnly ? "可" : "可改選「僅右 Shift」，或";
        return $"Windows 已用「{keys}」切換輸入語言，可能被誤觸；{fix}到 Windows 設定 › 時間與語言 › 輸入 › 進階鍵盤設定 › 輸入語言快速鍵更改。";
    }
}
