using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The column at the right: this thread's scheduled tasks, the files it changed and wrote, its subagents and what it
/// looked at.</summary>
sealed partial class ChatView
{
    readonly Border side = new()
    {
        Width = 300, Visibility = Visibility.Collapsed, BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(14), Margin = new Thickness(0, 6, 18, 14),
        VerticalAlignment = VerticalAlignment.Top, HorizontalAlignment = HorizontalAlignment.Right,
    };
    readonly StackPanel sideRows = new() { Margin = new Thickness(16, 8, 16, 14) };
    readonly HashSet<string> sideAll = [];
    static bool sideOpen;
    string sideSignature = "";

    void BuildSide()
    {
        side.BorderBrush = B("borderBrush");
        side.Background = B("surfaceBrush");
        side.Child = new ScrollViewer { VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Content = sideRows };
        side.Effect = new System.Windows.Media.Effects.DropShadowEffect { BlurRadius = 24, ShadowDepth = 4, Opacity = 0.45, Color = Colors.Black };
    }

    void ToggleSide()
    {
        sideOpen = !sideOpen;
        if (sideOpen) ShowTimeline(false);
        side.Visibility = sideOpen ? Visibility.Visible : Visibility.Collapsed;
        sideSignature = "";
        RefreshSide();
    }

    static readonly string[] EditTools = ["Edit", "MultiEdit", "NotebookEdit"];

    /// <summary>The column at the right (as Codex's): this thread's scheduled tasks, the files it changed and wrote, its
    /// subagents and the links and files it looked at. Built from the transcript's tool calls; rebuilt only when they changed.</summary>
    void RefreshSide()
    {
        if (!sideOpen) return;
        var calls = CallsOf(model.Items).ToList();
        var tasks = thread.Scheduled();
        var changed = calls.Where(c => c.Succeeded && EditTools.Contains(c.Name)).Select(c => c.Summary).Where(s => s.Length > 0).Distinct().ToList();
        var written = calls.Where(c => c.Succeeded && c.Name == "Write").Select(c => c.Summary).Where(s => s.Length > 0).Distinct().ToList();
        var agents = calls.Where(c => c.Name is "Task" or "Agent").ToList();
        var sources = calls.Where(c => c.Name is "WebFetch" or "WebSearch" or "Read").Select(c => (c.Name == "WebSearch" ? "search: " : "") + c.Summary)
            .Where(s => s.Length > 0).Distinct().ToList();
        var signature = string.Join('\u0001', tasks.Select(t => t.Name + t.Detail)) + '\u0002' + string.Join('\u0001', changed) + '\u0002' + string.Join('\u0001', written)
            + '\u0002' + string.Join('\u0001', agents.Select(a => a.Summary + (a.IsPending ? "…" : a.IsError ? "!" : "✓"))) + '\u0002' + string.Join('\u0001', sources) + '\u0002' + string.Join(',', sideAll);
        if (signature == sideSignature) return;
        sideSignature = signature;
        sideRows.Children.Clear();
        SideSection("scheduled", "Scheduled", tasks.Select(t => (t.Name + " · " + t.Detail, t.Name + Environment.NewLine + t.Detail)).ToList(), "");
        SideSection("changes", "Changes", changed.Select(f => (System.IO.Path.GetFileName(f), f)).ToList(), "");
        if (written.Count == 0)
        {
            sideRows.Children.Add(new TextBlock { Text = "Outputs", Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(0, 14, 0, 6) });
            sideRows.Children.Add(new TextBlock { Text = "Files the session writes show here", Style = S("Text12"), Foreground = B("mutedBrush"), Opacity = 0.7, Margin = new Thickness(0, 2, 0, 2) });
        }
        else SideSection("outputs", "Outputs", written.Select(f => (System.IO.Path.GetFileName(f), f)).ToList(), "");
        var done = agents.Count(a => !a.IsPending);
        SideSection("agents", "Subagents", agents.Select(a => ((a.IsPending ? "… " : a.IsError ? "✕ " : "✓ ") + a.Summary, a.Summary)).ToList(), done > 0 ? $"{done} done" : "");
        SideSection("sources", "Sources", sources.Select(s => (System.IO.Path.GetFileName(s).Length > 0 && !s.StartsWith("search: ") && !s.Contains("://") ? System.IO.Path.GetFileName(s) : s, s)).ToList(), "");
        if (sideRows.Children.Count == 0) sideRows.Children.Add(Note("Nothing yet."));
    }

    static string GlyphOf(string key) => key switch
    {
        "scheduled" => "\uE121",
        "changes" => "\uE70F",
        "outputs" => "\uE8A5",
        "agents" => "\uE77B",
        _ => "\uE774",
    };

    void SideSection(string key, string title, List<(string Name, string Detail)> items, string count)
    {
        if (items.Count == 0) return;
        var head = new DockPanel { Margin = new Thickness(0, 14, 0, 6) };
        if (count.Length > 0)
        {
            var right = new TextBlock { Text = count, Style = S("Text12"), Foreground = B("mutedBrush") };
            DockPanel.SetDock(right, Dock.Right);
            head.Children.Add(right);
        }
        head.Children.Add(new TextBlock { Text = title, Style = S("Text12"), Foreground = B("mutedBrush") });
        sideRows.Children.Add(head);
        var all = sideAll.Contains(key);
        foreach (var (name, detail) in items.Take(all ? 200 : 5))
        {
            var row = new DockPanel { Margin = new Thickness(0, 4, 0, 4), ToolTip = TasksDialog.Tip(detail) };
            var glyph = Glyph(GlyphOf(key));
            glyph.Width = 22;
            row.Children.Add(glyph);
            row.Children.Add(new TextBlock { Text = name, Style = S("Text13"), Foreground = B("textBrush"), TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center });
            sideRows.Children.Add(row);
        }
        if (items.Count > 5)
        {
            var more = Word(all ? "Show less" : "View all", () =>
            {
                if (!sideAll.Remove(key)) sideAll.Add(key);
                sideSignature = "";
                RefreshSide();
            });
            more.HorizontalAlignment = HorizontalAlignment.Left;
            more.Margin = new Thickness(-8, 2, 0, 0);
            sideRows.Children.Add(more);
        }
    }

    static IEnumerable<ToolCallItem> CallsOf(IEnumerable<ChatItem> items)
    {
        foreach (var item in items)
        {
            if (item is ToolGroupItem group) foreach (var call in group.Calls) yield return call;
            else if (item is ToolCallItem single) yield return single;
        }
    }
}
