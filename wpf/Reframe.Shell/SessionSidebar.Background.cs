using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What changes in a chat's row without building it again: its third line (its pause, else its background work), and with
/// it the status icon and what a screen reader says.</summary>
sealed partial class SessionSidebar
{
    /// <summary>What a chat's thread does or waits for ("⏸ Paused since 04:13", "Background: python x.py · 14 min"), or null; shown under its title.</summary>
    public Func<ChatRow, string?>? BackgroundText { get; set; }
    /// <summary>What is shown of the thread's pause, or null.</summary>
    public Func<ChatRow, PauseDisplay?>? Pause { get; set; }

    /// <summary>True when the row got a line more or less.</summary>
    bool ShowState(ChatRow chat, ListBoxItem item, TextBlock line, StatusDot mark)
    {
        var pause = Pause?.Invoke(chat);
        var text = BackgroundText?.Invoke(chat);
        mark.Paused = pause?.Icon == true;
        var name = pause is null ? chat.Label : $"{chat.Label}, {pause.Text}";
        if (AutomationProperties.GetName(item) != name)
        {
            AutomationProperties.SetName(item, name);
            item.ToolTip = pause is null ? chat.Tooltip : $"{pause.Text}\n{chat.Tooltip}";
            line.Foreground = B(pause is null ? "mutedBrush" : "textBrush");
        }
        if (line.Text == (text ?? "") && mark.Detail == text) return false;
        line.Text = text ?? "";
        line.ToolTip = text;
        mark.Detail = text;
        var shown = text is null ? Visibility.Collapsed : Visibility.Visible;
        if (line.Visibility == shown) return false;
        line.Visibility = shown;
        return true;
    }

    /// <summary>The third line of every shown chat row read again and set in place: no row is built again. The rows in view stay
    /// where they are when rows above them get higher or lower.</summary>
    public void UpdateBackground()
    {
        double Y(Border row) => row.TranslatePoint(default, Scroll).Y;
        var first = Scroll.VerticalOffset > 0 ? rows.Values.FirstOrDefault(r => r.IsDescendantOf(Scroll) && Y(r) >= 0) : null;
        var was = first is null ? 0 : Y(first);
        var resized = false;
        foreach (var (id, row) in chatItems)
            if (rows.GetValueOrDefault(id)?.Tag is ChatRow chat) resized |= ShowState(chat, row.Item, row.Line, row.Mark);
        if (!resized || first is null) return;
        Scroll.UpdateLayout();
        Scroll.ScrollToVerticalOffset(Scroll.VerticalOffset + Y(first) - was);
    }
}
