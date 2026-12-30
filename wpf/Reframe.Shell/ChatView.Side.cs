using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The column at the right: how far the thread is, its scheduled tasks, the files it changed and wrote, its subagents
/// and what it looked at. A click opens the task, the file or the page, or goes to where the subagent was started.</summary>
sealed partial class ChatView
{
    readonly Border side = new()
    {
        Width = 300, Visibility = Visibility.Collapsed, BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(14), Margin = new Thickness(0, 6, 18, 14),
        VerticalAlignment = VerticalAlignment.Top, HorizontalAlignment = HorizontalAlignment.Right,
    };
    readonly StackPanel sideRows = new() { Margin = new Thickness(16, 8, 16, 14) };
    readonly HashSet<string> sideAll = [];
    /// <summary>Rows of a section before "View all".</summary>
    const int SideFew = 5;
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

    /// <summary>Draws the column (as Codex's) from the thread's stage, checklist and tasks and the transcript's tool calls;
    /// only when they changed.</summary>
    void RefreshSide()
    {
        if (!sideOpen) return;
        var calls = CallsOf(model.Items).ToList();
        var stage = thread.Stage();
        var running = thread.RunningWork();
        var tasks = thread.Scheduled();
        var changed = calls.Where(c => c.Succeeded && EditTools.Contains(c.Name)).Select(c => c.Target).Where(s => s.Length > 0).Distinct().ToList();
        var written = calls.Where(c => c.Succeeded && c.Name == "Write").Select(c => c.Target).Where(s => s.Length > 0).Distinct().ToList();
        var agents = calls.Where(c => c.Name is "Task" or "Agent").ToList();
        var sources = calls.Where(c => c.Name is "WebFetch" or "WebSearch" or "Read").Select(c => (c.Name == "WebSearch" ? "search: " : "") + c.Target)
            .Where(s => s.Length > 0).Distinct().ToList();
        var signature = string.Join('\u0001', stage?.Title, stage?.Word, stage?.Count, stage?.Next, stage?.WaitingFor) + '\u0002' + string.Join('\u0001', steps) + '\u0002'
            + string.Join('\u0001', running.Select(r => $"{r.Id}:{r.Kind}:{r.Name}:{r.Since.ToUnixTimeSeconds() / 10}:{r.Until?.ToUnixTimeSeconds() / 10}")) + '\u0002'
            + string.Join('\u0001', tasks.Select(t => t.Look)) + '\u0002' + string.Join('\u0001', changed) + '\u0002' + string.Join('\u0001', written)
            + '\u0002' + string.Join('\u0001', agents.Select(a => a.Id + a.Summary + (a.IsPending ? "…" : a.IsError ? "!" : "✓"))) + '\u0002' + string.Join('\u0001', sources) + '\u0002' + string.Join(',', sideAll);
        if (signature == sideSignature) return;
        sideSignature = signature;
        sideRows.Children.Clear();
        SideProgress(stage);
        if (running.Count > 0)
            SideSection("running", "Running", running.Select(RunningSideRow).ToList(), $"{running.Count}");
        SideSection("scheduled", "Scheduled", tasks.Select(TaskRow).ToList(), "");
        SideSection("changes", "Changes", changed.Select(FileRow).ToList(), "");
        if (written.Count == 0)
        {
            sideRows.Children.Add(SideHead("Outputs", ""));
            sideRows.Children.Add(new TextBlock { Text = "Files the session writes show here", Style = S("Text12"), Foreground = B("mutedBrush"), Opacity = 0.7, Margin = new Thickness(0, 2, 0, 2) });
        }
        else SideSection("outputs", "Outputs", written.Select(FileRow).ToList(), "");
        var done = agents.Count(a => !a.IsPending);
        SideSection("agents", "Subagents", agents.Select(a => new SideRow(a.Summary, a.IsPending ? "working" : a.IsError ? "failed" : "done", a.Summary, _ => ShowCall(a))).ToList(), done > 0 ? $"{done} done" : "");
        SideSection("sources", "Sources", sources.Select(s => s.StartsWith("search: ", StringComparison.Ordinal) ? new SideRow(s, null, s) : FileRow(s)).ToList(), "");
        if (sideRows.Children.Count == 0) sideRows.Children.Add(Note("Nothing yet."));
    }

    static string GlyphOf(string key) => key switch
    {
        "running" => "\uE756",
        "scheduled" => "\uE121",
        "changes" => "\uE70F",
        "outputs" => "\uE8A5",
        "agents" => "\uE77B",
        _ => "\uE774",
    };

    /// <summary>A row: its name, a second line, the tooltip, what a click does (none: it is only told) and its menu.</summary>
    sealed record SideRow(string Name, string? Below, string Tip, Action<FrameworkElement>? Do = null, IReadOnlyList<(string, Action)>? Menu = null);

    SideRow RunningSideRow(RunningWork work)
    {
        var now = DateTimeOffset.Now;
        var parts = new List<string> { WorkingThreads.KindWord(work.Kind) };
        if (now - work.Since is { Ticks: > 0 } took) parts.Add(Span(took));
        if (work.Until is { } until && until - now is { Ticks: > 0 } left) parts.Add("ends in " + Span(left));
        return new(work.Name, string.Join(" · ", parts), work.Command ?? work.Name, _ => OpenRunningItem(work.Id));
    }

    SideRow TaskRow(ChatTask shown)
    {
        var task = shown.Task;
        void Open(FrameworkElement at) => thread.OpenTask(task.Id, at);
        if (task.IsWait) return new(task.Name, shown.Next, "Click to see or stop it", Open, [("Stop waiting", () => thread.StopWaits([task]))]);
        var menu = new List<(string, Action)>();
        // A run that waits is not asked for again; a watch may look at any time.
        if (task.IsWatch || !shown.Waiting) menu.Add((task.IsWatch ? "Check now" : "Run now", () => thread.RunTask(task)));
        menu.Add((task.Active ? "Pause" : "Resume", () => thread.PauseTask(task)));
        return new(task.Name, $"{(task.IsWatch ? "Watch · " : "")}{shown.Schedule} · {shown.Next}", "Click to see, change or delete it", Open, menu);
    }

    /// <summary>A file it touched or a page it read: opened as a link in a message is.</summary>
    SideRow FileRow(string target)
    {
        var file = FileOf(target);
        return file.Kind switch
        {
            PathKind.Web => new(file.Path, null, file.Path, _ => Browse(file.Path), [("Open", () => Browse(file.Path)), ("Copy address", () => ToClipboard(file.Path))]),
            PathKind.Local => new(System.IO.Path.GetFileName(file.Path) is { Length: > 0 } name ? name : file.Path, null, file.Path, _ => { var opening = OpenAsync(file.Path, false); }, FileChoices(file)),
            _ => new(System.IO.Path.GetFileName(target) is { Length: > 0 } name ? name : target, null, target, null, [("Copy path", () => ToClipboard(target))]),
        };
    }

    /// <summary>Goes to the turn a call was made in.</summary>
    void ShowCall(ToolCallItem call)
    {
        // By its id: an earlier part of the conversation loaded since makes every item anew.
        var turn = turns.FindIndex(t => t.Calls.Any(c => c == call || (call.Id.Length > 0 && c.Id == call.Id)));
        if (turn < 0) return;
        following = false;
        scroll.ScrollToVerticalOffset(Math.Max(0, scroll.VerticalOffset + Top(turn) - 8));
    }

    static DockPanel SideHead(string title, string count)
    {
        var head = new DockPanel { Margin = new Thickness(0, 14, 0, 6) };
        if (count.Length > 0)
        {
            var right = Text(count);
            DockPanel.SetDock(right, Dock.Right);
            head.Children.Add(right);
        }
        head.Children.Add(Text(title));
        return head;
    }

    /// <summary>A row that does something: it lights up under the mouse and is reached by Tab.</summary>
    static Button SideButton(FrameworkElement content, string name, Action click, string tip)
    {
        var button = Bare(content, name, click);
        (button.Padding, button.Margin) = (new Thickness(8, 4, 8, 4), new Thickness(-8, 0, -8, 0));
        button.ToolTip = TasksDialog.Tip(tip);
        button.MouseEnter += (_, _) => button.Background = B("surface-2Brush");
        button.MouseLeave += (_, _) => button.Background = Brushes.Transparent;
        return button;
    }

    void SideSection(string key, string title, List<SideRow> items, string count)
    {
        if (items.Count == 0) return;
        sideRows.Children.Add(SideHead(title, count));
        foreach (var item in items.Take(sideAll.Contains(key) ? 200 : SideFew))
        {
            var row = new DockPanel();
            var glyph = Glyph(GlyphOf(key));
            glyph.Width = 22;
            row.Children.Add(glyph);
            var words = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
            words.Children.Add(Text(item.Name, "textBrush", "Text13"));
            if (item.Below is { } below) words.Children.Add(Text(below, wrap: true));
            row.Children.Add(words);
            FrameworkElement shown = row;
            if (item.Do is { } act)
            {
                Button button = null!;
                shown = button = SideButton(row, item.Name, () => act(button), item.Tip);
            }
            else (row.Margin, row.ToolTip, row.Background) = (new Thickness(0, 4, 0, 4), TasksDialog.Tip(item.Tip), Brushes.Transparent);
            if (item.Menu is { } menu) shown.ContextMenu = MenuOf(menu);
            sideRows.Children.Add(shown);
        }
        SideMore(key, items.Count);
    }

    void SideMore(string key, int count)
    {
        if (count <= SideFew) return;
        var more = Word(sideAll.Contains(key) ? "Show less" : "View all", () =>
        {
            if (!sideAll.Remove(key)) sideAll.Add(key);
            sideSignature = "";
            RefreshSide();
        });
        more.HorizontalAlignment = HorizontalAlignment.Left;
        more.Margin = new Thickness(-8, 2, 0, 0);
        sideRows.Children.Add(more);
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
