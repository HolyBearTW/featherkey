using System.Text.RegularExpressions;
using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Media;
namespace Shanjie_UI.Controls;

/// <summary>
/// Release notes as GitHub shows them, reduced to what the notes use: section headings, nested lists, paragraphs,
/// <c>**bold**</c> and <c>`code`</c>. The level-one title repeats the window title and is left out. Text takes the
/// control's <see cref="Control.Foreground"/>.
/// </summary>
internal sealed partial class ReleaseNotesView : UserControl
{
    static readonly FontFamily Mono = new("Cascadia Mono, Consolas");
    readonly StackPanel panel = new() { Spacing = 4 };

    internal ReleaseNotesView()
    {
        IsTabStop = false;
        Content = panel;
    }

    internal bool IsEmpty => panel.Children.Count == 0;

    internal void Show(string markdown)
    {
        panel.Children.Clear();
        var paragraph = new List<string>();
        void Flush()
        {
            if (paragraph.Count == 0) return;
            Add(Text(string.Join("\n", paragraph), 13, false), 6);
            paragraph.Clear();
        }
        foreach (string raw in markdown.Replace("\r", "").Split('\n'))
        {
            if (raw.Trim().Length == 0) { Flush(); continue; }
            if (Regex.Match(raw, @"^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$") is { Success: true } heading)
            {
                Flush();
                int level = heading.Groups[1].Length;
                if (level > 1) Add(Text(heading.Groups[2].Value, level == 2 ? 16 : 14, true), level == 2 ? 16 : 10);
                continue;
            }
            if (Regex.Match(raw, @"^(\s*)([-*+]|\d+[.)])\s+(.*)$") is { Success: true } item)
            {
                Flush();
                int depth = Math.Min(3, item.Groups[1].Value.Replace("\t", "    ").Length / 2);
                string marker = item.Groups[2].Value is "-" or "*" or "+" ? (depth == 0 ? "•" : "◦") : item.Groups[2].Value;
                Add(Item(marker, item.Groups[3].Value, depth), 2);
                continue;
            }
            paragraph.Add(Regex.Replace(raw, @"^\s{0,3}>\s?", "").Trim());
        }
        Flush();
    }

    void Add(FrameworkElement element, double gap)
    {
        if (panel.Children.Count > 0) element.Margin = new Thickness(element.Margin.Left, gap, 0, 0);
        panel.Children.Add(element);
    }

    static Grid Item(string marker, string text, int depth)
    {
        var grid = new Grid { Margin = new Thickness(depth * 18, 0, 0, 0), ColumnSpacing = 6 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(12) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        var bullet = new TextBlock { Text = marker, FontSize = 13, LineHeight = 21, HorizontalAlignment = HorizontalAlignment.Center };
        var content = Text(text, 13, false);
        Grid.SetColumn(content, 1);
        grid.Children.Add(bullet);
        grid.Children.Add(content);
        return grid;
    }

    static TextBlock Text(string text, double size, bool heading)
    {
        var block = new TextBlock
        {
            FontSize = size, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true,
            LineHeight = heading ? 0 : 21, FontWeight = heading ? FontWeights.SemiBold : FontWeights.Normal,
        };
        foreach (var part in Regex.Split(text, @"(\*\*[^*]+\*\*|`[^`]+`)"))
        {
            if (part.Length == 0) continue;
            if (part.Length > 4 && part.StartsWith("**") && part.EndsWith("**"))
                block.Inlines.Add(new Run { Text = part[2..^2], FontWeight = FontWeights.SemiBold });
            else if (part.Length > 2 && part[0] == '`' && part[^1] == '`')
                block.Inlines.Add(new Run { Text = part[1..^1], FontFamily = Mono });
            else
                block.Inlines.Add(new Run { Text = part.Replace("\\", "") });
        }
        return block;
    }
}
