using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Shapes;
using System.Windows.Shell;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Which threads are paused, continuing and resumed: in the list's rows, the tiles, the strip of collapsed threads and
/// beside the top bar's Pause and Continue (docs/pause-display-spec.md).</summary>
public partial class MainWindow
{
    readonly TextBlock pauseCount = new() { Style = S("Text12"), VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(4, 0, 6, 0), Visibility = Visibility.Collapsed };

    /// <summary>What is shown of these threads' pauses changed.</summary>
    public void PausesChanged(IReadOnlyCollection<string> sessionIds)
    {
        foreach (var id in sessionIds) UpdateTileStatus(id);
        NotifyChatThreads();
        sidebar.UpdateBackground();
        ShowPauseCount();
    }

    /// <summary>A paused thread that stops working goes from pausing to paused, also where its row shows the same status.</summary>
    void PauseFollowsStatus(string sessionId)
    {
        if (shell.PauseOf(sessionId) is null) return;
        sidebar.UpdateBackground();
        ShowPauseCount();
    }

    // ---------- rows and tiles ----------

    static string? ThreadOf(ChatRow chat) => chat.Ref is { Kind: ListItemKind.App, SessionId: { } id } ? id : null;

    PauseDisplay? PauseOfRow(ChatRow chat) => ThreadOf(chat) is { } id ? shell.PauseOf(id) : null;

    /// <summary>A row's third line: its pause, with the error of its last turn and what it waits for beside it; else its background work, wake-up or error.</summary>
    string? RowText(ChatRow chat)
    {
        if (ThreadOf(chat) is not { } id) return null;
        if (shell.PauseOf(id) is { } pause)
            return string.Join(" · ", new[] { pause.Line, shell.TurnFailureOf(id)?.Line, WaitOfRow(chat) }.OfType<string>());
        return chat.Status is "background" or "scheduled" or "idle" ? shell.BackgroundTextOf(id)?.Text : chat.Status == "ended" ? WaitOfRow(chat) : null;
    }

    /// <summary>The pause in the tile's header, beside whatever else it says. After <see cref="ShowBackground"/>, whose tooltip it replaces.</summary>
    void ShowPause(TileView view)
    {
        var pause = shell.PauseOf(view.SessionId);
        view.Dot.Paused = pause?.Icon == true;
        view.Header.ShowPause(pause?.Line, pause?.Text);
        if (pause is not null)
            view.Dot.Detail = shell.WaitOf(view.SessionId) is { } wait ? $"{pause.Text}\n{wait.Line(DateTimeOffset.Now)}" : pause.Text;
    }

    // ---------- the strip of collapsed threads ----------

    static readonly string[] Urgency = ["waiting", "error", "busy", "starting", "background", "scheduled", "idle", "ended"];

    /// <summary>The icon and the tooltip of a collapsed thread, or of a group: the most urgent status, and the pause bars when none of
    /// them works or asks something.</summary>
    void ShowDockItem(Border item)
    {
        if (item is not { Tag: DockEntry entry, Child: StackPanel { Children: [StatusDot dot, ..] } }) return;
        var ids = LayoutActions.DockSessions(entry).ToList();
        var statuses = ids.Select(StatusOf).ToList();
        var pauses = ids.Select(shell.PauseOf).OfType<PauseDisplay>().ToList();
        dot.Status = Urgency.FirstOrDefault(statuses.Contains) ?? "ended";
        dot.Paused = dot.Status is "scheduled" or "idle" or "ended" && pauses.Exists(p => p.Icon);
        var waits = ids.Select(id => shell.WaitOf(id)?.Line(DateTimeOffset.Now)).OfType<string>().ToList();
        string text;
        if (entry is DockGroup group)
        {
            var paused = pauses.Count(p => p.State != PauseState.Resumed);
            text = $"Show group {group.Node.Name} again ({ids.Count})" + (paused > 0 ? $"\n{paused} paused" : "") + (waits.Count > 0 ? $"\n{waits.Count} waiting for work that lets them go on" : "");
        }
        else
        {
            var told = string.Join("\n", pauses.Select(p => p.Text).Concat(waits));
            text = $"Show {LabelOf(ids[0])} again" + (told.Length > 0 ? "\n" + told : "");
            dot.Detail = told.Length > 0 ? told : null;
        }
        item.ToolTip = text;
        AutomationProperties.SetName(item, text.Replace("\n", ", "));
    }

    void UpdateDockItems(string sessionId)
    {
        foreach (var item in dockItems.Children.OfType<Border>())
            if (item.Tag is DockEntry entry && LayoutActions.DockSessions(entry).Contains(sessionId)) ShowDockItem(item);
    }

    // ---------- the top bar ----------

    Panel? toolbarLeft, toolbarRight;

    /// <summary>The counts beside Pause and Continue follow the room the top bar has.</summary>
    void WatchToolbar(Panel left, Panel right)
    {
        (toolbarLeft, toolbarRight) = (left, right);
        WindowChrome.SetIsHitTestVisibleInChrome(pauseCount, true);
        AutomationProperties.SetLiveSetting(pauseCount, AutomationLiveSetting.Polite);
        ((FrameworkElement)left.Parent).SizeChanged += (_, _) => ShowPauseCount();
        left.SizeChanged += (_, _) => ShowPauseCount();
        right.SizeChanged += (_, _) => ShowPauseCount();
        ShowPauseCount();
    }

    /// <summary>The counts in the first form that has room: the whole text, the short one, else a mark on Pause and on Continue
    /// themselves, which takes none. The room is what the others leave, whatever is shown now, so the form does not go back and forth.</summary>
    void ShowPauseCount()
    {
        if (toolbarLeft is not { Parent: FrameworkElement toolbar } left || toolbarRight is not { } right) return;
        var counts = shell.PauseCounts();
        // As last laid out, before the text is another one.
        var room = toolbar.ActualWidth - left.DesiredSize.Width - (right.DesiredSize.Width - pauseCount.DesiredSize.Width);
        bool Fits(string text)
        {
            var shown = new TextBlock { Style = S("Text12"), Text = text, Margin = pauseCount.Margin };
            shown.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
            return shown.DesiredSize.Width <= room;
        }
        var text = counts is null ? null : Fits(counts.Text) ? counts.Text : Fits(counts.Short) ? counts.Short : null;
        pauseMark?.Show(text is null ? counts?.Held : null, counts?.Tooltip);
        continueMark?.Show(text is null ? counts?.Continued : null, counts?.Tooltip);
        pauseCount.Visibility = text is null ? Visibility.Collapsed : Visibility.Visible;
        if (text is null) return;
        if (pauseCount.Text != text) pauseCount.Text = text;
        AutomationProperties.SetName(pauseCount, counts!.Text);
        if (pauseCount.ToolTip is not TextBlock tip || tip.Text != counts.Tooltip) pauseCount.ToolTip = Tip(counts.Tooltip);
    }

    static TextBlock Tip(string text) => new() { Text = text, TextWrapping = TextWrapping.Wrap, MaxWidth = 480 };

    PauseMark? pauseMark, continueMark;

    /// <summary>A dot at the corner of Pause or Continue while threads are paused or continued; the counts are in the button's
    /// tooltip and name.</summary>
    sealed class PauseMark
    {
        readonly Button button;
        readonly string name;
        readonly object tooltip;
        readonly Ellipse dot = new()
        {
            Width = 7, Height = 7, Fill = B("textBrush"), HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Top,
            Margin = new Thickness(0, -3, -5, 0), Visibility = Visibility.Collapsed,
        };

        public PauseMark(Button button)
        {
            (this.button, name, tooltip) = (button, AutomationProperties.GetName(button), button.ToolTip);
            var glyph = (UIElement)button.Content;
            button.Content = null;
            button.Content = new Grid { Children = { glyph, dot } };
        }

        public void Show(string? counts, string? names)
        {
            dot.Visibility = counts is null ? Visibility.Collapsed : Visibility.Visible;
            AutomationProperties.SetName(button, counts is null ? name : $"{name}, {counts}");
            button.ToolTip = counts is null ? tooltip : Tip($"{names}\n\n{tooltip}");
        }
    }

    // ---------- diagnostics ----------

    async Task CapturePauseAsync(IReadOnlyDictionary<string, PauseState?> pauses)
    {
        // Today, and for one that is paused since yesterday the day too.
        var now = DateTimeOffset.Now;
        foreach (var (id, pause) in pauses) shell.SetCapturedPause(id, pause, pause == PauseState.Paused ? now.AddDays(-1) : now);
        await DiagCapture.SettleAsync(Dispatcher, 400);
    }

    /// <summary>--diag-capture sessions: every state of a pause in the rows, the tiles, the chat view and the top bar, there also with
    /// room for its whole text.</summary>
    async Task CapturePausesAsync(HwndSource popup, string dir)
    {
        const string Idle = "vs-checkout-fix", Busy = "vs-rate-limiter", Asks = "vs-db-migration", Ended = "vs-release-notes";
        string[] all = [Idle, Busy, Asks, Ended];
        var toolbar = (FrameworkElement)toolbarLeft!.Parent;
        foreach (var (name, pauses) in new (string, Dictionary<string, PauseState?>)[]
        {
            ("paused", new() { [Idle] = PauseState.Paused, [Busy] = PauseState.Pausing, [Asks] = PauseState.Paused, [Ended] = PauseState.Paused }),
            ("continuing", new() { [Idle] = PauseState.Continuing, [Busy] = PauseState.Continuing, [Asks] = PauseState.Continuing, [Ended] = null }),
            ("one-resumed", new() { [Idle] = PauseState.Resumed }),
            ("resumed", new() { [Busy] = PauseState.Resumed, [Asks] = PauseState.Resumed }),
        })
        {
            await CapturePauseAsync(pauses);
            DiagCapture.Save(popup, root, dir, $"main-{name}");
            DiagCapture.Save(popup, toolbar, dir, $"topbar-{name}");
            toolbarLeft.Visibility = Visibility.Collapsed;
            // Hidden, it tells no other size.
            toolbarLeft.UpdateLayout();
            ShowPauseCount();
            await DiagCapture.SettleAsync(Dispatcher, 200);
            DiagCapture.Save(popup, toolbar, dir, $"topbar-{name}-wide");
            toolbarLeft.Visibility = Visibility.Visible;
            toolbarLeft.UpdateLayout();
            ShowPauseCount();
            // The narrowest a window and a tile get their whole buttons in.
            root.Width = 1240;
            tiles[Idle].Head.Width = 258;
            await DiagCapture.SettleAsync(Dispatcher, 200);
            DiagCapture.Save(popup, toolbar, dir, $"topbar-{name}-1240");
            DiagCapture.Save(popup, tiles[Idle].Head, dir, $"tile-{name}-250");
            root.Width = DiagCapture.Width;
            tiles[Idle].Head.Width = double.NaN;
            await DiagCapture.SettleAsync(Dispatcher, 200);
            foreach (var id in all) await SaveRowAsync(popup, dir, $"sidebar-row-{name}-{StatusOf(id)}", LabelOf(id));
            // The other threads stand below the first one meanwhile, for the strip of threads at work.
            foreach (var id in all.Skip(1)) state.Sessions[id].OpenedBy = Idle;
            foreach (var tile in tiles.Values) tile.SetChat?.Invoke(true);
            await DiagCapture.SettleAsync(Dispatcher, 400);
            DiagCapture.Save(popup, root, dir, $"chat-{name}");
            foreach (var tile in tiles.Values) tile.SetChat?.Invoke(false);
            foreach (var id in all.Skip(1)) state.Sessions[id].OpenedBy = null;
        }
        await CapturePauseAsync(all.ToDictionary(id => id, _ => (PauseState?)null));
    }

    /// <summary>--diag-capture tabs: paused threads in the strip of collapsed ones, a thread at work, one that does not work and a
    /// group; and a tile that fills the window.</summary>
    async Task CaptureDockPausesAsync(HwndSource popup, string dir)
    {
        await CapturePauseAsync(state.Sessions.Keys.ToDictionary(id => id, _ => (PauseState?)PauseState.Paused));
        Act(new LayoutAction.TileCollapse("vt-ios-crash"));
        Act(new LayoutAction.GroupCollapse("visual-backend"));
        await DiagCapture.SettleAsync(Dispatcher, 800);
        DiagCapture.Save(popup, dockStrip, dir, "dock-strip-paused");
        DiagCapture.Save(popup, root, dir, "tile-paused-full");
        Act(new LayoutAction.GroupExpand("visual-backend"));
        Act(new LayoutAction.TileExpand("vt-ios-crash"));
        await CapturePauseAsync(state.Sessions.Keys.ToDictionary(id => id, _ => (PauseState?)null));
    }
}
