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
    /// <summary>What the thread waits for ("Waiting for …, since 14:05"), or null.</summary>
    public Func<ChatRow, string?>? Waits { get; set; }

    /// <summary>Without a text the line keeps its place, so that no row gets higher or lower and the list stays where it is.</summary>
    void ShowState(ChatRow chat, ListBoxItem item, TextBlock line, StatusDot mark)
    {
        var pause = Pause?.Invoke(chat);
        var text = BackgroundText?.Invoke(chat);
        mark.Paused = pause?.Icon == true;
        List<string> told = [.. new[] { pause?.Text, Waits?.Invoke(chat) }.OfType<string>()];
        var name = string.Join(", ", told.Prepend(chat.Label));
        if (AutomationProperties.GetName(item) != name)
        {
            AutomationProperties.SetName(item, name);
            item.ToolTip = string.Join("\n", told.Append(chat.Tooltip));
            line.Foreground = B(pause is null ? "mutedBrush" : "textBrush");
        }
        line.Text = text ?? "";
        line.ToolTip = text;
        mark.Detail = text;
    }

    /// <summary>The third line of every shown chat row read again and set in place: no row is built again.</summary>
    public void UpdateBackground()
    {
        foreach (var (id, row) in chatItems)
            if (rows.GetValueOrDefault(id)?.Tag is ChatRow chat) ShowState(chat, row.Item, row.Line, row.Mark);
    }
}
