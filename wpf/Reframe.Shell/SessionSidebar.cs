using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Shapes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// SessionSidebar.tsx: the search field and the PINNED, PROJECTS and RECENTS sections, drawn as styles.css draws them
/// (.sidebar, .sidebar-row, .folder-workspace, …). Each section's rows are a ListBox, so keyboard and UI automation see
/// list items named after the chats. A click selects a row and asks to open it (<see cref="Open"/>), a right click asks for its menu (<see cref="RowMenu"/>); a
/// project opens or closes locally (<see cref="ProjectToggled"/>); the per-project + is inert.
/// </summary>
sealed class SessionSidebar : Border
{
    public TextBox Search { get; }
    public ScrollViewer Scroll { get; }
    /// <summary>The subscription quota at the list's foot (.sidebar-quota).</summary>
    public QuotaPanel Quota { get; } = new();
    public ProxyPanel Proxy { get; } = new();
    readonly StackPanel content = new();
    readonly Dictionary<string, Border> rows = [];
    /// <summary>Each chat row's background line and status dot (by the row's key), updated in place.</summary>
    readonly Dictionary<string, (ChatRow Chat, TextBlock Line, StatusDot Mark)> backgroundLines = [];
    /// <summary>Each shown chat row's item by the row's key (<c>key|section</c>) with what it shows: drawing the list
    /// again keeps the items of rows that show the same, and builds only new or changed ones.</summary>
    Dictionary<string, (string Signature, ListBoxItem Item, TextBlock Line, StatusDot Mark)> chatItems = [];
    Dictionary<string, (string Signature, ListBoxItem Item, TextBlock Line, StatusDot Mark)> reusable = [];
    readonly List<ListBox> chatLists = [];
    // The projects' header rows as drawn (by project id), kept while they show the same.
    Dictionary<string, (string Signature, DockPanel Header, Border Row)> projectHeaders = [];
    Dictionary<string, (string Signature, DockPanel Header, Border Row)> reusableHeaders = [];

    /// <summary>What the last <see cref="Show"/> did: rows built and reused (chat rows and project headers).</summary>
    public (int Built, int Reused) LastShowCounts { get; private set; }
    int built, reused;
    /// <summary>The selected chats (keys), the Shift+click anchor, and the rows in the order shown.</summary>
    List<string> selected = [];
    string? anchor;
    List<ChatRow> order = [];
    /// <summary>.sidebar-selection: "n selected", Selected chat actions, Clear selection (shown for two or more).</summary>
    readonly WrapPanel selectionBar = new() { Margin = new Thickness(12, 6, 12, 2), Visibility = Visibility.Collapsed };
    readonly TextBlock selectionCount = new() { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 6, 6) };
    readonly Button selectionActions;
    /// <summary>The archive being restored (its row says Restoring…, the others wait), and the last restore's error.</summary>
    string? restoring;
    string archiveError = "";
    SidebarSections? shown;
    bool archivesOpen;

    public event Action<ChatRow>? Open;
    /// <summary>The row's context menu is asked for (right click, the menu key or Shift+F10): the chat and its item.</summary>
    public event Action<ChatRow, FrameworkElement>? RowMenu;
    /// <summary>The menu of the selected chats (two or more): Selected chat actions, or a right click on one of them.</summary>
    public event Action<IReadOnlyList<ChatRow>, FrameworkElement>? SelectionMenu;
    /// <summary>An archived chat's row is clicked (restoreArchive); the task's result is its error, or null.</summary>
    public event Func<ArchiveEntry, Task<string?>>? RestoreArchive;
    /// <summary>Start beside a stopped WSL distribution.</summary>
    public event Action<string>? StartWsl;
    public event Action<string>? ProjectToggled;
    /// <summary>A project's "+": New session there.</summary>
    public event Action<ProjectRow>? NewSessionIn;
    public event Action<string>? QueryChanged;
    /// <summary>The number of scheduled tasks of a chat's thread (its row shows a clock when there are any).</summary>
    public Func<ChatRow, int>? TaskCount { get; set; }
    /// <summary>Whether a task is running in a chat's thread (its clock pulses).</summary>
    public Func<ChatRow, bool>? TaskRunning { get; set; }
    /// <summary>The row's bell: null for none, true crossed (muted), false on.</summary>
    public Func<ChatRow, bool?>? Bell { get; set; }
    /// <summary>Whether the chat holds a message you did not send.</summary>
    public Func<ChatRow, bool>? Unsent { get; set; }
    /// <summary>A row's bell is clicked: mute or unmute the thread.</summary>
    public event Action<ChatRow>? BellClicked;
    const string BellTag = "bell-mark";
    /// <summary>What a background chat's thread runs ("Background: python x.py · 14 min"), or null; shown under its title.</summary>
    public Func<ChatRow, string?>? BackgroundText { get; set; }
    /// <summary>A row's clock is clicked: the thread's tasks.</summary>
    public event Action<ChatRow, FrameworkElement>? TasksClicked;

    const string TasksMarkTag = "tasks-mark";
    const string SubagentsTag = "subagents-mark";

    /// <summary>A parent row's subagent count is clicked: show or hide its subagents.</summary>
    public event Action<ChatRow>? SubagentsToggled;

    /// <summary>A parent row's subagent count is right-clicked: its menu (delete the ended ones).</summary>
    public event Action<ChatRow, FrameworkElement>? SubagentsMenu;

    /// <summary>Whether a thread's row may be dropped under another's (null: at the top level), and the drop.</summary>
    public Func<ChatRow, ChatRow?, bool>? CanMove { get; set; }
    public event Action<ChatRow, ChatRow?>? Moved;

    /// <summary>A thread's row pressed (and dragged once past the system's threshold) to list it under another thread
    /// or at its project's top level; Target is the row it would go under, TopLevel when it would go to the top.</summary>
    sealed class RowDrag(ChatRow chat, Point start)
    {
        public ChatRow Chat { get; } = chat;
        public Point Start { get; } = start;
        public bool Moving { get; set; }
        public ChatRow? Target { get; set; }
        public bool TopLevel { get; set; }
        public bool Dropped { get; set; }
    }
    /// <summary>The data format of a sidebar row's drag (the window's drag watch leaves it alone).</summary>
    public const string RowDragFormat = "reframe-sidebar-row";
    RowDrag? rowDrag;
    const string DropZoneTag = "drop-zone";

    /// <summary>The clock of a thread with scheduled tasks (Codex's mark), Segoe Fluent's clock at 12 px.</summary>
    public static TextBlock TasksMark(int count, bool running = false)
    {
        var mark = new TextBlock
        {
            Text = "\uE823", FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"), FontSize = 12, Tag = TasksMarkTag,
            Foreground = B(running ? "accentBrush" : "mutedBrush"), VerticalAlignment = VerticalAlignment.Center, Cursor = Cursors.Hand,
            ToolTip = (count == 1 ? "1 scheduled task" : $"{count} scheduled tasks") + (running ? ", running now" : ""),
        };
        // A task is at work in the thread: the clock pulses until it is done.
        if (running) mark.IsVisibleChanged += (_, _) => Pulse.Set(mark, true, 0.3, 0.7);
        return mark;
    }

    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    public SessionSidebar()
    {
        Width = 270;
        Background = B("surfaceBrush");
        BorderBrush = B("borderBrush");
        BorderThickness = new Thickness(0, 0, 1, 0);
        AutomationProperties.SetName(this, "Session list");

        Search = new TextBox { Style = S("SearchBox"), Tag = "Search sessions", Margin = new Thickness(8) };
        AutomationProperties.SetName(Search, "Search sessions");
        Search.TextChanged += (_, _) => QueryChanged?.Invoke(Search.Text);
        CommandBindings.Add(new CommandBinding(SearchCommands.Clear, (_, _) => Search.Clear()));
        PreviewKeyDown += (_, e) =>
        {
            if (e.Key != Key.Escape || selected.Count < 2) return;
            selected = [];
            UpdateSelection();
            e.Handled = true;
        };

        AutomationProperties.SetName(selectionBar, "Selected chats");
        selectionCount.Style = S("Text13");
        selectionBar.Children.Add(selectionCount);
        selectionActions = BarButton("Selected chat actions");
        selectionActions.Click += (_, _) => SelectionMenu?.Invoke(Chosen(), selectionActions);
        selectionBar.Children.Add(selectionActions);
        var clear = BarButton("Clear selection");
        clear.Click += (_, _) =>
        {
            selected = [];
            UpdateSelection();
        };
        selectionBar.Children.Add(clear);

        Scroll = new ScrollViewer
        {
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
            Focusable = false,
            Content = content,
        };
        content.Margin = new Thickness(6, 0, 6, 8);
        var panel = new DockPanel();
        DockPanel.SetDock(Search, Dock.Top);
        panel.Children.Add(Search);
        DockPanel.SetDock(selectionBar, Dock.Top);
        panel.Children.Add(selectionBar);
        DockPanel.SetDock(Quota, Dock.Bottom);
        panel.Children.Add(Quota);
        DockPanel.SetDock(Proxy, Dock.Bottom);
        panel.Children.Add(Proxy);
        panel.Children.Add(Scroll);
        Child = panel;
        // A press that never moved far enough stays a click (the row's own handler opens it).
        PreviewMouseLeftButtonUp += (_, _) =>
        {
            if (rowDrag is { Moving: false }) rowDrag = null;
        };
        // The drag itself is Windows' drag and drop (DoDragDrop): its own loop ends it however the button is released
        // (anywhere, even outside the window) or on Esc, so no capture of the sidebar's can outlive it.
        AllowDrop = true;
        DragOver += (_, e) => DragOverRows(e);
        DragEnter += (_, e) => DragOverRows(e);
        DragLeave += (_, e) =>
        {
            if (rowDrag is not { Moving: true } drag) return;
            (drag.Target, drag.TopLevel) = (null, false);
            ShowDrop();
        };
        Drop += (_, e) =>
        {
            if (rowDrag is not { Moving: true } drag || !e.Data.GetDataPresent(RowDragFormat)) return;
            DragOverRows(e);
            drag.Dropped = drag.Target is not null || drag.TopLevel;
            e.Handled = true;
        };
    }

    // ---------- dragging a thread under another ----------

    /// <summary>A pressed row moved: past the system's threshold, the drag starts (and runs until it ends).</summary>
    void DragMove(MouseEventArgs e, DependencyObject source)
    {
        if (rowDrag is not { Moving: false } drag) return;
        if (e.LeftButton != MouseButtonState.Pressed)
        {
            rowDrag = null;
            return;
        }
        var p = e.GetPosition(content);
        if (Math.Abs(p.X - drag.Start.X) < SystemParameters.MinimumHorizontalDragDistance
            && Math.Abs(p.Y - drag.Start.Y) < SystemParameters.MinimumVerticalDragDistance) return;
        drag.Moving = true;
        ShowDrop();
        try
        {
            DragDrop.DoDragDrop(source, new DataObject(RowDragFormat, drag.Chat.Key), DragDropEffects.Move);
        }
        finally
        {
            rowDrag = null;
            ShowDrop();
        }
        // After the drag's loop: the move redraws the list, which must not happen under it.
        if (drag.Dropped) Moved?.Invoke(drag.Chat, drag.Target);
        e.Handled = true;
    }

    void DragOverRows(DragEventArgs e)
    {
        e.Handled = true;
        if (rowDrag is not { Moving: true } drag || !e.Data.GetDataPresent(RowDragFormat))
        {
            e.Effects = DragDropEffects.None;
            return;
        }
        (drag.Target, drag.TopLevel) = DropAt(drag, e.GetPosition(content), e.GetPosition);
        e.Effects = drag.Target is not null || drag.TopLevel ? DragDropEffects.Move : DragDropEffects.None;
        ShowDrop();
    }

    /// <summary>What lies under the pointer: a row of the same project (its middle third: under that thread; its top or
    /// bottom third: between rows, the top level), or the project's header or free space (the top level).</summary>
    (ChatRow? Target, bool TopLevel) DropAt(RowDrag drag, Point p, Func<IInputElement, Point> at)
    {
        for (var node = content.InputHitTest(p) as DependencyObject; node is not null; node = VisualTreeHelper.GetParent(node))
        {
            if (node is Border { Tag: ChatRow row } border && rows.ContainsKey(row.Key + "|" + row.Section))
            {
                if (!SameWorkspace(drag.Chat, row)) return (null, false);
                var y = at(border).Y;
                var middle = y > border.ActualHeight / 3 && y < border.ActualHeight * 2 / 3;
                if (middle && row.Key != drag.Chat.Key) return CanMove?.Invoke(drag.Chat, row) == true ? (row, false) : (null, false);
                return (null, CanMove?.Invoke(drag.Chat, null) == true);
            }
            if (node is Border { Tag: ProjectRow project })
                return (null, drag.Chat.Section == "project:" + project.Id && CanMove?.Invoke(drag.Chat, null) == true);
            if (node is FrameworkElement { Tag: DropZoneTag } zone)
                return (null, AutomationProperties.GetItemType(zone) == drag.Chat.Section && CanMove?.Invoke(drag.Chat, null) == true);
        }
        return (null, false);
    }

    /// <summary>Within a project's rows; in Recents (which mixes projects), rows of the same project.</summary>
    static bool SameWorkspace(ChatRow a, ChatRow b) =>
        a.Section == b.Section && (a.Section != "recents" || Workspaces.WorkspaceKey(a.Chat.Cwd) == Workspaces.WorkspaceKey(b.Chat.Cwd));

    /// <summary>The drag drawn: the dragged row faded, the row it would go under ringed in the accent colour, or for
    /// the top level the project's header ringed (in Recents, the dragged row itself). The cursor is drag and drop's.</summary>
    void ShowDrop()
    {
        foreach (var row in rows.Values)
        {
            Paint(row);
            if (row.Tag is ChatRow) row.Opacity = 1;
        }
        if (rowDrag is not { Moving: true } drag) return;
        var own = rows.GetValueOrDefault(drag.Chat.Key + "|" + drag.Chat.Section);
        if (own is not null) own.Opacity = 0.5;
        var ring = drag.Target is { } target ? rows.GetValueOrDefault(target.Key + "|" + target.Section)
            : !drag.TopLevel ? null
            : drag.Chat.Section.StartsWith("project:", StringComparison.Ordinal) ? rows.GetValueOrDefault("project|" + drag.Chat.Section["project:".Length..])
            : own;
        if (ring is null) return;
        ring.BorderBrush = B("accentBrush");
        ring.Background = B("selectedBrush");
    }

    /// <summary>The chat row (its tag) of a visible row by label.</summary>
    public ChatRow? ChatOf(string label) => RowOf(label)?.Tag as ChatRow;

    /// <summary>The row of a chat in a section ("pinned", "recents", "project:&lt;id&gt;"), or its first one.</summary>
    public FrameworkElement? RowOf(string label) =>
        rows.Values.FirstOrDefault(r => r.Tag is ChatRow row && row.Label == label);

    static Button BarButton(string text)
    {
        var button = new Button { Style = S("ButtonBaseStyle"), Content = new TextBlock { Text = text, Style = S("Text13") }, MinHeight = 30, Margin = new Thickness(0, 0, 6, 6) };
        AutomationProperties.SetName(button, text);
        return button;
    }

    /// <summary>The selected rows (among those shown), in the order shown.</summary>
    public List<ChatRow> Chosen() => [.. order.Where(r => selected.Contains(r.Key))];

    /// <summary>Selects the chats with these labels as Ctrl+clicks would (the capture's selection).</summary>
    public void SelectLabels(IEnumerable<string> labels)
    {
        foreach (var label in labels)
            if (order.FirstOrDefault(r => r.Label == label) is { } row)
                (selected, anchor, _) = SidebarView.Click(order.Select(r => r.Key).ToList(), selected, anchor, row.Key, shift: false, ctrl: true);
        UpdateSelection();
    }

    public void Show(SidebarSections sections)
    {
        using var doing = UiWatchdog.Enter("drawing the sidebar");
        shown = sections;
        order = sections.Ordered();
        // The shown rows' items are taken out of their lists first, so the new lists can take the unchanged ones.
        reusable = chatItems;
        chatItems = [];
        reusableHeaders = projectHeaders;
        projectHeaders = [];
        built = reused = 0;
        foreach (var old in chatLists) old.Items.Clear();
        chatLists.Clear();
        rows.Clear();
        backgroundLines.Clear();
        content.Children.Clear();
        Heading("Pinned");
        if (sections.Pinned.Count > 0) content.Children.Add(List("Pinned", sections.Pinned));
        else Empty("Pin chats from their context menu.");
        Heading("Projects");
        if (sections.Projects.Count == 0) Empty("No projects yet.");
        var projects = new StackPanel();
        AutomationProperties.SetName(projects, "Projects");
        foreach (var project in sections.Projects) projects.Children.Add(Project(project));
        content.Children.Add(projects);
        Heading("Recents");
        if (sections.Recents.Count > 0) content.Children.Add(DropZone(List("Recents", sections.Recents), "recents"));
        else Empty("No matching chats.");
        if (sections.HasMore)
        {
            var more = new Button { Style = S("ButtonBaseStyle"), Content = "Show more", HorizontalAlignment = HorizontalAlignment.Left, Margin = new Thickness(6) };
            content.Children.Add(more);
        }
        if (sections.Archives.Count > 0) content.Children.Add(Archives(sections.Archives));
        if (archiveError != "")
            content.Children.Add(new TextBlock
            {
                Text = archiveError, Style = S("Text13"), Foreground = B("dangerBrush"), TextWrapping = TextWrapping.Wrap, Margin = new Thickness(6, 0, 6, 6),
            });
        foreach (var distro in sections.WslStopped) content.Children.Add(WslNote(distro));
        reusable = [];
        reusableHeaders = [];
        LastShowCounts = (built, reused);
        UpdateSelection();
        // Drawn again mid-drag (a status changed): the drag's marks on the new rows.
        if (rowDrag is { Moving: true }) ShowDrop();
    }

    /// <summary>.sidebar-archives: "Archived chats (n)" (a details summary, muted); its rows restore the chat.</summary>
    FrameworkElement Archives(IReadOnlyList<ArchiveEntry> archives)
    {
        var list = new StackPanel();
        AutomationProperties.SetName(list, "Archived chats");
        // The rows are built only while the list is open (a closed one shows just its count).
        foreach (var archive in archivesOpen ? archives : Array.Empty<ArchiveEntry>())
        {
            var grid = new Grid();
            foreach (var w in new[] { 16.0, 8 }) grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(w) });
            grid.ColumnDefinitions.Add(new ColumnDefinition());
            grid.Children.Add(Provider(archive.Provider));
            var text = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
            text.Children.Add(new TextBlock { Text = archive.Label, Style = S("Text13"), Foreground = B("textBrush"), TextTrimming = TextTrimming.CharacterEllipsis });
            text.Children.Add(new TextBlock { Text = restoring == archive.Id ? "Restoring…" : "Restore chat", Style = S("Text12"), Foreground = B("mutedBrush") });
            Grid.SetColumn(text, 2);
            grid.Children.Add(text);
            var row = Row(grid, archive, "archive|" + archive.Id);
            var tooltip = string.Join("\n", archive.Label, archive.Cwd, archive.Archive);
            var button = new Button { Content = row, Template = BareTemplate(), ToolTip = tooltip, IsEnabled = restoring is null, FocusVisualStyle = null };
            if (restoring is not null) row.Opacity = 0.55;
            AutomationProperties.SetName(button, archive.Label);
            AutomationProperties.SetHelpText(button, tooltip);
            button.Click += async (_, _) =>
            {
                if (restoring is not null || RestoreArchive is null) return;
                archiveError = "";
                restoring = archive.Id;
                Rerender();
                try
                {
                    archiveError = await RestoreArchive(archive) ?? "";
                }
                finally
                {
                    restoring = null;
                    Rerender();
                }
            };
            list.Children.Add(button);
        }
        list.Visibility = archivesOpen ? Visibility.Visible : Visibility.Collapsed;
        var summary = new Button
        {
            Template = BareTemplate(), Cursor = Cursors.Hand, FocusVisualStyle = null,
            Content = new TextBlock
            {
                Text = $"{(archivesOpen ? "▾" : "▸")} Archived chats ({archives.Count})", Style = S("Text13"), Foreground = B("mutedBrush"),
                Margin = new Thickness(0, 6, 0, 6),
            },
        };
        AutomationProperties.SetName(summary, $"Archived chats ({archives.Count})");
        AutomationProperties.SetItemStatus(summary, archivesOpen ? "expanded" : "collapsed");
        summary.Click += (_, _) =>
        {
            archivesOpen = !archivesOpen;
            Rerender();
        };
        var panel = new StackPanel { Margin = new Thickness(6, 14, 6, 14) };
        panel.Children.Add(summary);
        panel.Children.Add(list);
        return panel;
    }

    /// <summary>Opens the archived chats' list (a capture shows it open).</summary>
    public void OpenArchives()
    {
        archivesOpen = true;
        Rerender();
    }

    void Rerender()
    {
        if (shown is not null) Show(shown);
    }

    /// <summary>.sidebar-note: the stopped distribution's text (12 px, muted) and its Start button, 8 apart.</summary>
    FrameworkElement WslNote(string distro)
    {
        var grid = new Grid { Margin = new Thickness(6, 2, 6, 6) };
        grid.ColumnDefinitions.Add(new ColumnDefinition());
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.Children.Add(new TextBlock
        {
            Text = SidebarView.WslStoppedText(distro), Style = S("Text12"), Foreground = B("mutedBrush"), TextWrapping = TextWrapping.Wrap,
            VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 8, 0),
        });
        var start = BarButton("Start");
        start.Margin = new Thickness(0);
        start.VerticalAlignment = VerticalAlignment.Center;
        AutomationProperties.SetName(start, $"Start {distro}");
        start.Click += (_, _) => StartWsl?.Invoke(distro);
        Grid.SetColumn(start, 1);
        grid.Children.Add(start);
        AutomationProperties.SetName(grid, distro);
        return grid;
    }

    /// <summary>The note of a stopped distribution (for the capture).</summary>
    public FrameworkElement? WslNoteOf(string distro) =>
        content.Children.OfType<Grid>().FirstOrDefault(g => AutomationProperties.GetName(g) == distro);

    void Heading(string text)
    {
        // .sidebar-heading: margin 10px 6px 4px; 11px, 600, letter-spacing .06em, upper case, muted. An empty text's
        // margins collapse with the heading's in CSS (4 below it, 10 above the next), hence no vertical margin on
        // .sidebar-empty here.
        content.Children.Add(new SpacedText
        {
            Text = text.ToUpperInvariant(), FontSize = 11, FontWeight = FontWeights.SemiBold, LineHeight = 15.4,
            Foreground = B("mutedBrush"), Margin = new Thickness(6, 10, 6, 4), HorizontalAlignment = HorizontalAlignment.Left,
        });
    }

    void Empty(string text) => content.Children.Add(new TextBlock
    {
        Text = text, Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(6, 0, 6, 0), TextWrapping = TextWrapping.Wrap,
    });

    ListBox List(string name, IEnumerable<ChatRow> chats)
    {
        var list = new ListBox { Style = S("PlainList") };
        AutomationProperties.SetName(list, name);
        foreach (var chat in chats) list.Items.Add(Item(chat));
        chatLists.Add(list);
        return list;
    }

    ListBoxItem Item(ChatRow chat)
    {
        var id = chat.Key + "|" + chat.Section;
        var signature = $"{SidebarSections.RowSignature(chat)}|{TaskCount?.Invoke(chat)}|{TaskRunning?.Invoke(chat)}|{Bell?.Invoke(chat)}|{Unsent?.Invoke(chat)}";
        if (reusable.Remove(id, out var kept) && kept.Signature == signature && kept.Item.Content is Border keptRow)
        {
            // Shows the same: kept as drawn, with the row's newest record (its handlers read it from the row).
            keptRow.Tag = chat;
            rows[id] = keptRow;
            backgroundLines[id] = (chat, kept.Line, kept.Mark);
            SetBackground(kept.Line, kept.Mark, BackgroundText?.Invoke(chat));
            chatItems[id] = kept;
            reused++;
            return kept.Item;
        }
        built++;
        var row = ChatVisual(chat);
        var (_, backgroundLine, statusMark) = backgroundLines[id];
        var item = new ListBoxItem { Content = row, ToolTip = chat.Tooltip };
        chatItems[id] = (signature, item, backgroundLine, statusMark);
        ChatRow Current() => row.Tag as ChatRow ?? chat;
        AutomationProperties.SetName(item, chat.Label);
        AutomationProperties.SetHelpText(item, chat.Tooltip);
        item.PreviewMouseLeftButtonUp += (_, e) =>
        {
            if (e.OriginalSource is FrameworkElement { Tag: TasksMarkTag } mark)
            {
                TasksClicked?.Invoke(Current(), mark);
                e.Handled = true;
                return;
            }
            if (e.OriginalSource is FrameworkElement { Tag: BellTag })
            {
                BellClicked?.Invoke(Current());
                e.Handled = true;
                return;
            }
            if (e.OriginalSource is FrameworkElement { Tag: SubagentsTag })
            {
                SubagentsToggled?.Invoke(Current());
                e.Handled = true;
                return;
            }
            Click(Current(), Keyboard.Modifiers);
            e.Handled = true;
        };
        item.PreviewMouseLeftButtonDown += (_, e) =>
        {
            // Only reframe's own threads move, in a project or Recents; a press on the row's marks is theirs.
            var current = Current();
            if (e.ClickCount > 1 || current.Ref.Kind != ListItemKind.App || current.Section == "pinned"
                || e.OriginalSource is FrameworkElement { Tag: TasksMarkTag or BellTag or SubagentsTag }) return;
            rowDrag = new RowDrag(current, e.GetPosition(content));
        };
        item.PreviewMouseMove += (_, e) => DragMove(e, item);
        item.MouseRightButtonUp += (_, e) =>
        {
            Menu(Current(), item);
            e.Handled = true;
        };
        item.KeyDown += (_, e) =>
        {
            if (e.Key == Key.Apps || (Keyboard.Modifiers == ModifierKeys.Shift && (e.Key == Key.F10 || e.SystemKey == Key.F10)))
            {
                Menu(Current(), item);
                e.Handled = true;
                return;
            }
            if (e.Key is not (Key.Enter or Key.Space)) return;
            Choose(Current());
            e.Handled = true;
        };
        return item;
    }

    void Choose(ChatRow chat) => Click(chat, ModifierKeys.None);

    /// <summary>onRowClick: Shift selects a range from the anchor, Ctrl adds or removes the row, a click opens it.</summary>
    void Click(ChatRow chat, ModifierKeys modifiers)
    {
        var (next, nextAnchor, open) = SidebarView.Click(order.Select(r => r.Key).ToList(), selected, anchor, chat.Key,
            modifiers.HasFlag(ModifierKeys.Shift), modifiers.HasFlag(ModifierKeys.Control));
        selected = next;
        anchor = nextAnchor;
        UpdateSelection();
        if (open) Open?.Invoke(chat);
    }

    /// <summary>onRowMenu: a row of the selection asks for the selection's menu, another row is selected alone.</summary>
    void Menu(ChatRow chat, FrameworkElement target)
    {
        var chosen = Chosen();
        if (chosen.Count > 1 && chosen.Any(r => r.Key == chat.Key))
        {
            SelectionMenu?.Invoke(chosen, target);
            return;
        }
        selected = [chat.Key];
        anchor = chat.Key;
        UpdateSelection();
        RowMenu?.Invoke(chat, target);
    }

    public void Select(string? key)
    {
        selected = key is null ? [] : [key];
        UpdateSelection();
    }

    void UpdateSelection()
    {
        foreach (var row in rows.Values) Paint(row);
        var count = Chosen().Count;
        selectionCount.Text = $"{count} selected";
        selectionBar.Visibility = count > 1 ? Visibility.Visible : Visibility.Collapsed;
    }

    void Paint(Border row)
    {
        var chosen = row.Tag is ChatRow chat && selected.Contains(chat.Key);
        var current = row.Tag is ProjectRow { Current: true };
        row.Background = chosen ? B("selectedBrush") : row.IsMouseOver || current ? B("surface-2Brush") : Brushes.Transparent;
        row.BorderBrush = chosen ? B("selectedBorderBrush") : null;
    }

    /// <summary>.sidebar-row of a chat: status dot (or the running mark), provider icon, title (wrapping) with the
    /// time at its right, and the meta line.</summary>
    Border ChatVisual(ChatRow chat)
    {
        var grid = new Grid();
        foreach (var w in new[] { 8.0, 8, 16, 8 }) grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(w) });
        grid.ColumnDefinitions.Add(new ColumnDefinition());
        // A claude running in another terminal is "detached" (Electron's green ▶ before).
        var mark = new StatusDot { Status = chat.Status, VerticalAlignment = VerticalAlignment.Center };
        AutomationProperties.SetName(mark, SidebarView.StatusLabels.GetValueOrDefault(chat.Status, chat.Status));
        grid.Children.Add(mark);
        var icon = Provider(chat.Provider);
        Grid.SetColumn(icon, 2);
        grid.Children.Add(icon);

        var titleLine = new Grid();
        titleLine.ColumnDefinitions.Add(new ColumnDefinition());
        titleLine.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        titleLine.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        titleLine.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        titleLine.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        titleLine.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        titleLine.Children.Add(new TextBlock { Text = chat.Label, Style = S("Text13"), Foreground = B("textBrush"), TextWrapping = TextWrapping.Wrap });
        if (TaskCount?.Invoke(chat) is > 0 and var count)
        {
            var clock = TasksMark(count, TaskRunning?.Invoke(chat) == true);
            clock.Margin = new Thickness(6, 2, 0, 0);
            clock.VerticalAlignment = VerticalAlignment.Top;
            AutomationProperties.SetName(clock, "Scheduled tasks");
            Grid.SetColumn(clock, 1);
            titleLine.Children.Add(clock);
        }
        if (Unsent?.Invoke(chat) == true)
        {
            var pencil = new TextBlock
            {
                Text = "\uE70F", FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"), FontSize = 12, Foreground = B("textBrush"),
                Margin = new Thickness(6, 2, 0, 0), VerticalAlignment = VerticalAlignment.Top, ToolTip = "A message you did not send",
            };
            AutomationProperties.SetName(pencil, "A message you did not send");
            Grid.SetColumn(pencil, 5);
            titleLine.Children.Add(pencil);
        }
        if (Bell?.Invoke(chat) is { } muted)
        {
            // Segoe Fluent's Ringer (E7ED) and RingerOff (E7EE, the crossed bell).
            var bell = new TextBlock
            {
                Text = muted ? "\uE7EE" : "\uE7ED", FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"), FontSize = 12, Tag = BellTag,
                Foreground = B("mutedBrush"), Margin = new Thickness(6, 2, 0, 0), VerticalAlignment = VerticalAlignment.Top, Cursor = Cursors.Hand,
                ToolTip = muted ? "Notifications muted (click to turn them on)" : "Notifications on (click to mute)",
            };
            AutomationProperties.SetName(bell, muted ? "Unmute notifications" : "Mute notifications");
            Grid.SetColumn(bell, 4);
            titleLine.Children.Add(bell);
        }
        if (chat.Stamp != "")
        {
            // .sidebar-used: 11px, muted, on the title's baseline (gap 8).
            var stamp = new TextBlock { Text = chat.Stamp, Style = S("Text11"), Foreground = B("mutedBrush"), Margin = new Thickness(8, 2, 0, 0), VerticalAlignment = VerticalAlignment.Top };
            Grid.SetColumn(stamp, 2);
            titleLine.Children.Add(stamp);
        }
        if (chat.Subagents + chat.SubagentsEnded > 0)
        {
            var more = chat.Subagents + chat.SubagentsEnded - SidebarView.MaxSubagentRows;
            var label = (chat.Subagents, chat.SubagentsEnded) switch
            {
                (0, var e) => $"{e} ended",
                (var n, 0) => $"{n} agent{(n == 1 ? "" : "s")}",
                (var n, var e) => $"{n} agent{(n == 1 ? "" : "s")} · {e} ended",
            };
            // "▾ 3": the subagents this thread opened, shown under it (click to hide) or hidden (click to show).
            var subagents = new TextBlock
            {
                Text = $"{(chat.SubagentsShown ? "▾" : "▸")} {label}{(chat.SubagentsShown && more > 0 ? $" (first {SidebarView.MaxSubagentRows})" : "")}", Style = S("Text12"), Foreground = B("textBrush"), Tag = SubagentsTag,
                Background = B("surfaceBrush"), Padding = new Thickness(6, 1, 6, 1),
                Margin = new Thickness(8, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center, Cursor = Cursors.Hand,
                ToolTip = $"{label}: click to {(chat.SubagentsShown ? "hide" : "show")}; right-click to delete the ended ones",
            };
            subagents.MouseRightButtonUp += (_, e) =>
            {
                SubagentsMenu?.Invoke(chat, subagents);
                e.Handled = true;
            };
            AutomationProperties.SetName(subagents, $"{label}, {(chat.SubagentsShown ? "shown" : "hidden")}");
            Grid.SetColumn(subagents, 3);
            titleLine.Children.Add(subagents);
        }
        var text = new StackPanel { VerticalAlignment = VerticalAlignment.Center };
        text.Children.Add(titleLine);
        text.Children.Add(new TextBlock { Text = chat.Meta, Style = S("Text12"), Foreground = B("mutedBrush"), TextTrimming = TextTrimming.CharacterEllipsis });
        // Always there (collapsed without work), so the background text can change without building the row again.
        var line = new TextBlock { Style = S("Text12"), Foreground = B("mutedBrush"), TextTrimming = TextTrimming.CharacterEllipsis };
        text.Children.Add(line);
        SetBackground(line, mark, BackgroundText?.Invoke(chat));
        Grid.SetColumn(text, 4);
        grid.Children.Add(text);
        var id = chat.Key + "|" + chat.Section;
        backgroundLines[id] = (chat, line, mark);
        var visual = Row(grid, chat, id);
        // A subagent sits under its parent, indented.
        if (chat.Depth > 0) visual.Margin = new Thickness(16 * chat.Depth, 0, 0, 0);
        return visual;
    }

    static void SetBackground(TextBlock line, StatusDot mark, string? background)
    {
        if (line.Text == (background ?? "") && mark.Detail == background) return;
        line.Text = background ?? "";
        line.ToolTip = background;
        line.Visibility = background is null ? Visibility.Collapsed : Visibility.Visible;
        mark.Detail = background;
    }

    /// <summary>The background text of every shown chat row read again (<see cref="BackgroundText"/>) and set in place:
    /// no row is built again.</summary>
    public void UpdateBackground()
    {
        foreach (var (chat, line, mark) in backgroundLines.Values) SetBackground(line, mark, BackgroundText?.Invoke(chat));
    }

    Border Row(UIElement child, object tag, string id)
    {
        var row = new Border
        {
            Child = child, CornerRadius = new CornerRadius(6), Background = Brushes.Transparent,
            BorderThickness = new Thickness(1), Tag = tag, Cursor = Cursors.Hand, SnapsToDevicePixels = true,
        };
        // padding 6px; the selection's inset 1px box-shadow is the border, so the padding is 5 inside it.
        row.Padding = new Thickness(5);
        row.MouseEnter += (_, _) => Paint(row);
        row.MouseLeave += (_, _) => Paint(row);
        rows[id] = row;
        return row;
    }

    /// <summary>ProviderIcon.tsx: the provider's mark at 16 px in its colour; "?" when unknown.</summary>
    static FrameworkElement Provider(string? provider)
    {
        FrameworkElement icon = provider switch
        {
            "chatgpt" => new VectorIcon { Kind = "chatgpt", Size = 16, Foreground = B("providerChatgptBrush") },
            "anthropic" => new VectorIcon { Kind = "anthropic", Size = 16, Foreground = B("providerAnthropicBrush") },
            "gemini" => new VectorIcon { Kind = "gemini", Size = 16, Foreground = B("providerGeminiBrush") },
            _ => new TextBlock { Text = "?", FontSize = 12, Foreground = B("providerUnknownBrush"), HorizontalAlignment = HorizontalAlignment.Center },
        };
        icon.VerticalAlignment = VerticalAlignment.Center;
        AutomationProperties.SetName(icon, provider switch { "chatgpt" => "ChatGPT", "anthropic" => "Claude", "gemini" => "Gemini", _ => "Unknown provider" });
        return icon;
    }

    /// <summary>A project (.sidebar-project): the folder-workspace row and its + button, then its chats when expanded.</summary>
    FrameworkElement Project(ProjectRow project)
    {
        var panel = DropZone(new StackPanel(), "project:" + project.Id);
        panel.Children.Add(ProjectHeader(project));
        if (project.Expanded)
        {
            var chats = new Border
            {
                Margin = new Thickness(16, 0, 0, 0), Padding = new Thickness(6, 0, 0, 0),
                BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1, 0, 0, 0),
            };
            if (project.Chats.Count > 0) chats.Child = List($"{project.Name} chats", project.Chats);
            else chats.Child = new TextBlock { Text = "No matching chats.", Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(6, 4, 6, 4) };
            panel.Children.Add(chats);
        }
        return panel;
    }

    /// <summary>The project's row and its + button: kept as drawn while it shows the same (each new element costs UI
    /// Automation work while a client listens), with the newest record in the row's tag for its handlers.</summary>
    DockPanel ProjectHeader(ProjectRow project)
    {
        var id = "project|" + project.Id;
        var signature = string.Join("|", project.Name, project.Cwd, project.Count, project.Activity, project.StateLabel, project.Expanded, project.Current, project.Tooltip);
        if (reusableHeaders.Remove(project.Id, out var kept) && kept.Signature == signature)
        {
            if (kept.Header.Parent is Panel parent) parent.Children.Remove(kept.Header);
            kept.Row.Tag = project;
            rows[id] = kept.Row;
            Paint(kept.Row);
            projectHeaders[project.Id] = kept;
            reused++;
            return kept.Header;
        }
        built++;
        var busy = project.Activity;
        var grid = new Grid();
        foreach (var w in new[] { 14.0, 8, 14, 8 }) grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(w) });
        grid.ColumnDefinitions.Add(new ColumnDefinition());
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

        // .project-chevron: the collapse arrow turned to point right (closed) or down (open).
        var chevron = new VectorIcon
        {
            Kind = "collapse", Size = 14, Foreground = B("textBrush"), VerticalAlignment = VerticalAlignment.Center,
            RenderTransformOrigin = new Point(0.5, 0.5), RenderTransform = new RotateTransform(project.Expanded ? -90 : 180),
        };
        grid.Children.Add(chevron);
        var folder = new VectorIcon { Kind = "folder", Size = 14, Foreground = B("mutedBrush"), VerticalAlignment = VerticalAlignment.Center };
        Grid.SetColumn(folder, 2);
        grid.Children.Add(folder);

        var title = new TextBlock
        {
            Style = S("Text13"), Foreground = B("textBrush"), TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center,
            FontWeight = busy is null ? FontWeights.Normal : FontWeights.SemiBold,
        };
        title.Inlines.Add(new Run(project.Name));
        if (busy is not null)
            title.Inlines.Add(new Run($" ({busy.Count})") { Foreground = CountBrush(busy.Status) });
        Grid.SetColumn(title, 4);
        grid.Children.Add(title);
        if (busy is not null)
        {
            var state = StateMark(busy.Status);
            state.Margin = new Thickness(8, 0, 0, 0);
            state.ToolTip = project.StateLabel;
            AutomationProperties.SetName(state, project.StateLabel);
            Grid.SetColumn(state, 5);
            grid.Children.Add(state);
        }
        var count = new TextBlock { Text = project.Count.ToString(), Style = S("Text13"), Foreground = B("mutedBrush"), Margin = new Thickness(8, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center };
        Grid.SetColumn(count, 6);
        grid.Children.Add(count);

        var row = Row(grid, project, id);
        ProjectRow Current() => row.Tag as ProjectRow ?? project;
        row.MinHeight = 44;
        row.ToolTip = project.Tooltip;
        Paint(row);
        var button = new Button { Content = row, Template = BareTemplate(), Focusable = true, FocusVisualStyle = null };
        AutomationProperties.SetName(button, project.Name);
        AutomationProperties.SetHelpText(button, project.Tooltip);
        AutomationProperties.SetItemStatus(button, project.Expanded ? "expanded" : "collapsed");
        button.Click += (_, _) => ProjectToggled?.Invoke(Current().Id);

        var plus = new Button { Style = S("IconButton"), Content = new VectorIcon { Kind = "plus", Size = 14 }, ToolTip = $"New session in {project.Name}", Margin = new Thickness(2, 0, 0, 0) };
        AutomationProperties.SetName(plus, $"New session in {project.Name}");
        plus.Click += (_, _) => NewSessionIn?.Invoke(Current());
        var header = new DockPanel();
        DockPanel.SetDock(plus, Dock.Right);
        header.Children.Add(plus);
        header.Children.Add(button);
        projectHeaders[project.Id] = (signature, header, row);
        return header;
    }

    /// <summary>A section's area a dragged row may be dropped on to go to the top level (its free space too, hence the
    /// clear background); the section is kept as its automation item type.</summary>
    static T DropZone<T>(T zone, string section) where T : FrameworkElement
    {
        zone.Tag = DropZoneTag;
        AutomationProperties.SetItemType(zone, section);
        if (zone is Panel panel) panel.Background = Brushes.Transparent;
        return zone;
    }

    static ControlTemplate BareTemplate()
    {
        var template = new ControlTemplate(typeof(Button)) { VisualTree = new FrameworkElementFactory(typeof(ContentPresenter)) };
        template.Seal();
        return template;
    }

    static Brush CountBrush(string status) => status switch
    {
        "idle" => B("okBrush"),
        "busy" => B("orangeBrush"),
        "background" => new SolidColorBrush(((SolidColorBrush)B("orangeBrush")).Color) { Opacity = 0.6 },
        "scheduled" => B("accentBrush"),
        _ => B("dangerBrush"),
    };

    /// <summary>.project-state: idle a dot, busy a diamond (dimmed: background work), waiting a square, error a "!" badge.</summary>
    static FrameworkElement StateMark(string status)
    {
        FrameworkElement mark = status switch
        {
            "idle" => new Ellipse { Width = 8, Height = 8, Fill = B("okBrush") },
            "scheduled" => new Ellipse { Width = 8, Height = 8, Stroke = B("accentBrush"), StrokeThickness = 1.5 },
            "busy" or "background" => new Rectangle
            {
                Width = 7, Height = 7, Fill = B("orangeBrush"), Opacity = status == "background" ? 0.45 : 1,
                RenderTransformOrigin = new Point(0.5, 0.5), RenderTransform = new RotateTransform(45),
            },
            "waiting" => new Rectangle { Width = 8, Height = 8, Fill = B("dangerBrush") },
            _ => new Border
            {
                Width = 13, Height = 13, CornerRadius = new CornerRadius(6.5), Background = B("dangerBrush"),
                Child = new TextBlock { Text = "!", FontSize = 10, FontWeight = FontWeights.Bold, Foreground = B("bgBrush"), HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center },
            },
        };
        mark.VerticalAlignment = VerticalAlignment.Center;
        return mark;
    }
}
