using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// The top bar's Tasks: the scheduled tasks the threads saved (ScheduledTasks), with their thread, schedule, next
/// run and last result; each can be run now, paused or resumed, edited or deleted. Import from Codex brings over the
/// Codex automations whose thread has the name of one of Reframe's threads.
/// </summary>
sealed class TasksDialog : Window
{
    readonly ShellController shell;
    /// <summary>The thread whose tasks the panel shows (opened from its clock), or null for all of them.</summary>
    readonly string? threadId;
    /// <summary>The tasks whose prompt is open, kept while the list is drawn again.</summary>
    readonly HashSet<string> prompts = [];
    /// <summary>A question of the panel is open: losing the focus to it does not close the panel.</summary>
    bool asking;
    bool closing;
    readonly StackPanel list = new();
    readonly Button import;
    readonly Button create, moveHere;

    static Style S(string key) => (Style)Application.Current.FindResource(key);
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);

    TasksDialog(Window? owner, ShellController shell, string? threadId = null, string? taskId = null)
    {
        if (taskId is not null) prompts.Add(taskId);
        this.shell = shell;
        this.threadId = threadId;
        Owner = owner;
        Title = threadId is null ? "Scheduled tasks" : $"Scheduled tasks of {ThreadName(threadId)}";
        Width = threadId is null ? 720 : 600;
        Height = 520;
        WindowStartupLocation = WindowStartupLocation.CenterOwner;
        ShowInTaskbar = false;
        Background = B("surfaceBrush");
        Foreground = B("textBrush");
        FontFamily = (FontFamily)Application.Current.FindResource("FontFamily.Ui");
        FontSize = 13;

        var hint = new TextBlock
        {
            Style = S("Text12"), Foreground = B("mutedBrush"), TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 10),
            Text = "Threads save tasks when you ask them for something later or on a schedule. At each run Reframe types the prompt into the thread (resuming it if it ended) once it is idle. Runs missed while Reframe was closed run once when it opens.",
        };
        import = new Button { Style = S("ButtonBaseStyle"), Content = "Import from Codex…" };
        import.Click += (_, _) => Import();
        // A thread's own panel: a task made here, or one of another thread's handed to it (after a fork, say).
        create = new Button { Style = S("ButtonBaseStyle"), Content = "New task…", Visibility = Visibility.Collapsed };
        create.Click += (_, _) => Create();
        moveHere = new Button { Style = S("ButtonBaseStyle"), Content = "Move a task here…", Margin = new Thickness(8, 0, 0, 0), Visibility = Visibility.Collapsed };
        moveHere.Click += (_, _) => MoveHere();
        var close = new Button { Style = S("PrimaryButton"), Content = "Close", IsCancel = true, Margin = new Thickness(8, 0, 0, 0) };
        close.Click += (_, _) => Close();
        var buttons = new DockPanel { Margin = new Thickness(0, 12, 0, 0), LastChildFill = false };
        DockPanel.SetDock(import, Dock.Left);
        DockPanel.SetDock(create, Dock.Left);
        DockPanel.SetDock(moveHere, Dock.Left);
        DockPanel.SetDock(close, Dock.Right);
        buttons.Children.Add(import);
        buttons.Children.Add(create);
        buttons.Children.Add(moveHere);
        buttons.Children.Add(close);

        var root = new DockPanel { Margin = new Thickness(16) };
        DockPanel.SetDock(hint, Dock.Top);
        DockPanel.SetDock(buttons, Dock.Bottom);
        root.Children.Add(hint);
        root.Children.Add(buttons);
        root.Children.Add(new ScrollViewer { Content = list, VerticalScrollBarVisibility = ScrollBarVisibility.Auto });
        Content = root;
        if (threadId is not null)
        {
            // The floating panel of one thread: no hint nor import, as tall as its tasks, closed when it loses the focus.
            hint.Visibility = Visibility.Collapsed;
            import.Visibility = Visibility.Collapsed;
            create.Visibility = Visibility.Visible;
            moveHere.Visibility = Visibility.Visible;
            SizeToContent = SizeToContent.Height;
            MaxHeight = 480;
            WindowStyle = WindowStyle.ToolWindow;
            Closing += (_, _) => closing = true;
            Deactivated += (_, _) =>
            {
                if (!asking && !closing && IsLoaded) Close();
            };
        }

        shell.TasksChanged += Refresh;
        Closed += (_, _) => shell.TasksChanged -= Refresh;
        Refresh();
    }

    /// <summary>Diagnostics: the list as a picture, without a window.</summary>
    internal static void Capture(ShellController shell, string dir, string state)
    {
        var dialog = new TasksDialog(null, shell);
        var content = (FrameworkElement)dialog.Content;
        dialog.Content = null;
        var frame = new Border { Width = 720, Background = dialog.Background, Child = content };
        System.Windows.Documents.TextElement.SetForeground(frame, dialog.Foreground);
        System.Windows.Documents.TextElement.SetFontFamily(frame, dialog.FontFamily);
        frame.Measure(new Size(720, 600));
        frame.Arrange(new Rect(frame.DesiredSize));
        frame.UpdateLayout();
        DiagCapture.SaveElement(frame, dir, state);
        dialog.Close();
    }

    public static void Open(Window owner, ShellController shell) => new TasksDialog(owner, shell).ShowDialog();

    /// <summary>The floating panel of one thread's tasks, below <paramref name="anchor"/> (a clock), or over the window
    /// (from the thread's menu), with the prompt of <paramref name="taskId"/> open.</summary>
    public static void OpenFor(Window owner, ShellController shell, string threadId, FrameworkElement? anchor, string? taskId = null)
    {
        var panel = new TasksDialog(owner, shell, threadId, taskId);
        if (taskId is not null)
            panel.Loaded += (_, _) => panel.list.Children.OfType<FrameworkElement>().FirstOrDefault(r => r.Tag as string == taskId)?.BringIntoView();
        if (anchor is null)
        {
            panel.Show();
            return;
        }
        panel.WindowStartupLocation = WindowStartupLocation.Manual;
        var corner = anchor.PointToScreen(new Point(0, anchor.ActualHeight));
        if (PresentationSource.FromVisual(anchor)?.CompositionTarget is { } target) corner = target.TransformFromDevice.Transform(corner);
        var area = SystemParameters.WorkArea;
        panel.Left = Math.Max(area.Left, Math.Min(corner.X, area.Right - panel.Width));
        panel.Top = Math.Max(area.Top, Math.Min(corner.Y + 4, area.Bottom - panel.MaxHeight));
        panel.Show();
    }

    string ThreadName(string id) =>
        shell.State.Sessions.TryGetValue(id, out var r) ? StateValues.SessionLabel(r.Name, r.ClaudeName, r.Cwd) : "(thread not in Reframe)";

    void Refresh()
    {
        list.Children.Clear();
        var tasks = shell.ScheduledTasksList.Where(t => threadId is null || t.TargetThreadId == threadId).ToList();
        if (tasks.Count == 0)
            list.Children.Add(new TextBlock
            {
                Style = S("Text13"), Foreground = B("mutedBrush"), TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 8),
                Text = threadId is null ? "No scheduled tasks yet. Ask a thread to do something on a schedule."
                    : "This thread has no scheduled tasks. Make one here, move one of another thread's here, or ask the thread.",
            });
        moveHere.IsEnabled = shell.ScheduledTasksList.Any(t => t.TargetThreadId != threadId && !t.IsWait);
        foreach (var task in tasks) list.Children.Add(Row(task));
        if (threadId is null) import.IsEnabled = shell.CodexTasks().Count > 0;
    }

    /// <summary>When it runs next, as the scheduler takes it: a watch whose source fails waits longer.</summary>
    internal static DateTimeOffset? NextOf(ScheduledTask task, TaskRuns runs) =>
        !task.Active || task.IsWait ? null
        : task.IsWatch ? Watches.NextDue(task, runs, FailuresOf(task))
        : ScheduledTasks.NextDue(task, runs);

    /// <summary>None while the watch's state cannot be read: its time is shown without the longer wait then.</summary>
    static int FailuresOf(ScheduledTask task)
    {
        try
        {
            return Watches.FailuresOf(Watches.ReadState(ShellController.TasksDir, task.Id), task);
        }
        catch (Exception e) when (e is System.IO.IOException or UnauthorizedAccessException)
        {
            return 0;
        }
    }

    UIElement Row(ScheduledTask task)
    {
        var runs = ScheduledTasks.ReadRuns(ShellController.TasksDir, task.Id);
        var next = NextOf(task, runs);
        var when = task.IsWait ? Waits.Listed(task, shell.IsRunPending(task.Id), DateTimeOffset.Now) : shell.IsRunPending(task.Id) ? (task.IsWatch ? "new items waiting for its thread" : "run waiting for its thread")
            : !task.Active ? "paused"
            : next is { } n ? $"next {n.LocalDateTime:ddd d MMM HH:mm}" : "no more runs";
        var info = new StackPanel();
        var title = new TextBlock { Style = S("Text13"), FontWeight = FontWeights.SemiBold, TextWrapping = TextWrapping.Wrap };
        title.Inlines.Add(new System.Windows.Documents.Run(task.Name));
        if (task.IsWatch)
        {
            // A watch: its command (or source) in the marker's tooltip.
            var marker = new System.Windows.Documents.Run("  watch") { FontWeight = FontWeights.Normal, Foreground = B("accentBrush") };
            title.Inlines.Add(marker);
            title.ToolTip = Tip(task.WatchSource ?? Watches.JoinCommand(task.Watch!));
        }
        info.Children.Add(title);
        info.Children.Add(new TextBlock
        {
            Style = S("Text12"), Foreground = B("mutedBrush"), TextWrapping = TextWrapping.Wrap,
            Text = $"{ThreadName(task.TargetThreadId)}{(task.NewChat ? " (new thread each run)" : "")} · {(task.IsWait ? "" : ScheduledTasks.Describe(task.RRule) + " · ")}{when}",
        });
        if (runs.LastResult is { } last)
            info.Children.Add(new TextBlock
            {
                Style = S("Text11"), Foreground = B("mutedBrush"), TextTrimming = TextTrimming.CharacterEllipsis,
                Text = $"Last: {last}{(runs.LastResultAt is { } at ? $" ({DateTimeOffset.FromUnixTimeMilliseconds(at).LocalDateTime:d MMM HH:mm})" : "")}",
            });
        // The prompt (threads write long, precise ones): a short preview in the tooltip, the whole of it opened in the row.
        var prompt = new TextBox
        {
            Text = task.Prompt, IsReadOnly = true, TextWrapping = TextWrapping.Wrap, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, MaxHeight = 220,
            Background = B("bgBrush"), Foreground = B("textBrush"), BorderBrush = B("borderBrush"), Padding = new Thickness(8, 6, 8, 6),
            FontSize = 12, Margin = new Thickness(0, 6, 0, 0), Visibility = prompts.Contains(task.Id) ? Visibility.Visible : Visibility.Collapsed,
        };
        AutomationProperties.SetName(prompt, $"Prompt of {task.Name}");
        var showPrompt = new TextBlock { Style = S("Text12"), Foreground = B("accentBrush"), Text = prompts.Contains(task.Id) ? "Hide prompt" : "Show prompt", Cursor = Cursors.Hand, Margin = new Thickness(0, 4, 0, 0), Background = Brushes.Transparent, HorizontalAlignment = HorizontalAlignment.Left };
        showPrompt.MouseLeftButtonUp += (_, _) =>
        {
            var open = prompts.Add(task.Id) || !prompts.Remove(task.Id);
            prompt.Visibility = open ? Visibility.Visible : Visibility.Collapsed;
            showPrompt.Text = open ? "Hide prompt" : "Show prompt";
        };
        showPrompt.ToolTip = Tip(task.Prompt);
        ToolTipService.SetShowDuration(showPrompt, 20000);
        // A wait has one only when the thread said what it does with the result.
        if (task.Prompt.Length > 0)
        {
            info.Children.Add(showPrompt);
            info.Children.Add(prompt);
        }

        var actions = new StackPanel { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center };
        Button Action(string text, Action click)
        {
            var b = new Button { Style = S("ButtonBaseStyle"), Content = text, Margin = new Thickness(6, 0, 0, 0) };
            AutomationProperties.SetName(b, $"{text} {task.Name}");
            b.Click += (_, _) => click();
            actions.Children.Add(b);
            return b;
        }
        if (task.IsWait) Action("Stop waiting", () => shell.StopWaits([task]));
        else
        {
            Action(task.IsWatch ? "Check now" : "Run now", () => shell.RunTaskNow(task)).IsEnabled = task.IsWatch || !shell.IsRunPending(task.Id);
            Action(task.Active ? "Pause" : "Resume", () => shell.SetTaskStatus(task, !task.Active));
            Action("Edit", () => Edit(task));
            Button? move = null;
            move = Action("Move…", () => MoveMenu(task, move!));
            Action("Delete", () =>
            {
                if (Asking(() => CloseWindowDialog.Confirm(this, null, $"Delete the scheduled task \"{task.Name}\"?", task.Prompt, "Delete"))) shell.DeleteTask(task);
            });
        }

        var row = new DockPanel { Margin = new Thickness(0, 0, 0, 10) };
        DockPanel.SetDock(actions, Dock.Right);
        row.Children.Add(actions);
        row.Children.Add(info);
        return new Border { Tag = task.Id, Child = row, BorderBrush = B("borderBrush"), BorderThickness = new Thickness(0, 0, 0, 1), Padding = new Thickness(0, 0, 0, 8), Margin = new Thickness(0, 0, 0, 8) };
    }

    /// <summary>A tidy tooltip for a long text: wrapped, at most 420 wide, cut after about eight lines.</summary>
    internal static ToolTip Tip(string text)
    {
        var shown = text.Trim();
        if (shown.Length > 480) shown = shown[..480].TrimEnd() + "…";
        return new ToolTip { Content = new TextBlock { Text = shown, TextWrapping = TextWrapping.Wrap, MaxWidth = 420 } };
    }

    /// <summary>The threads a task can go to (the most recent first), as menu items whose action is the thread's id.</summary>
    List<MenuSpec> ThreadItems(string? except) =>
    [
        .. shell.State.Sessions.Values.Where(r => r.Id != except).OrderByDescending(r => r.LastActiveAt).Take(40)
            .Select(r => new MenuSpec("normal", ThreadName(r.Id).Replace("_", "__"), Action: r.Id)),
    ];

    void MoveMenu(ScheduledTask task, FrameworkElement target)
    {
        var menu = ShellMenus.Build(ThreadItems(task.TargetThreadId), _ => true, id => shell.MoveTasks([task], id));
        menu.PlacementTarget = target;
        menu.Placement = System.Windows.Controls.Primitives.PlacementMode.Bottom;
        menu.IsOpen = true;
    }

    /// <summary>The thread panel's "Move a task here…": the other threads' tasks, with their thread.</summary>
    void MoveHere()
    {
        if (threadId is not { } here) return;
        var others = shell.ScheduledTasksList.Where(t => t.TargetThreadId != here && !t.IsWait).ToList();
        if (others.Count == 0) return;
        // The task as the menu shows it, by its place there: another one can have its id once the menu is clicked.
        var items = others.Select((t, n) => new MenuSpec("normal", $"{t.Name}  ·  {ThreadName(t.TargetThreadId)}".Replace("_", "__"), Action: $"{n}"));
        var menu = ShellMenus.Build(items, _ => true, n => shell.MoveTasks([others[int.Parse(n)]], here));
        menu.PlacementTarget = moveHere;
        menu.Placement = System.Windows.Controls.Primitives.PlacementMode.Top;
        menu.IsOpen = true;
    }

    /// <summary>The thread panel's "New task…": the editor with an empty task (every day at 09:00 to start from).</summary>
    void Create()
    {
        if (threadId is not { } here) return;
        var blank = new ScheduledTask("", "heartbeat", "", "", "ACTIVE", "FREQ=DAILY;BYHOUR=9;BYMINUTE=0", here, "important", 0, 0, new Dictionary<string, object>());
        if (Asking(() => TaskEditor.Ask(this, blank)) is { } chosen) shell.CreateTask(here, chosen);
    }

    void Edit(ScheduledTask task)
    {
        if (Asking(() => TaskEditor.Ask(this, task)) is { } changes) shell.ChangeTask(task, changes);
    }

    T Asking<T>(Func<T> question)
    {
        asking = true;
        try
        {
            return question();
        }
        finally
        {
            asking = false;
        }
    }

    void Import()
    {
        var candidates = shell.CodexTasks();
        if (candidates.Count == 0) return;
        var boxes = candidates.Select(c => new CheckBox
        {
            Style = S("SettingCheckBox"), IsChecked = true, Margin = new Thickness(0, 0, 0, 6),
            Content = new TextBlock { Style = S("Text13"), TextWrapping = TextWrapping.Wrap, Text = $"{c.Task.Name} → \"{c.ThreadName}\" ({ScheduledTasks.Describe(c.Task.RRule)}{(c.Task.Active ? "" : ", paused")})" },
        }).ToList();
        var panel = new StackPanel { Margin = new Thickness(16) };
        panel.Children.Add(new TextBlock
        {
            Style = S("Text12"), Foreground = B("mutedBrush"), TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 10),
            Text = "These Codex tasks run in a Codex thread with the name of one of Reframe's threads. Imported copies run in that Reframe thread from now on; Codex's own files are not changed, so pause the Codex task to keep it from running twice.",
        });
        foreach (var b in boxes) panel.Children.Add(b);
        var dialog = new Window
        {
            Owner = this, Title = "Import from Codex", Width = 560, SizeToContent = SizeToContent.Height, MaxHeight = 600, ResizeMode = ResizeMode.NoResize,
            WindowStartupLocation = WindowStartupLocation.CenterOwner, ShowInTaskbar = false, Background = Background, Foreground = Foreground,
            FontFamily = FontFamily, FontSize = FontSize,
        };
        var ok = new Button { Style = S("PrimaryButton"), Content = "Import", IsDefault = true, Margin = new Thickness(8, 0, 0, 0) };
        ok.Click += (_, _) => dialog.DialogResult = true;
        var cancel = new Button { Style = S("ButtonBaseStyle"), Content = "Cancel", IsCancel = true };
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 12, 0, 0) };
        buttons.Children.Add(cancel);
        buttons.Children.Add(ok);
        panel.Children.Add(buttons);
        dialog.Content = new ScrollViewer { Content = panel, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
        if (dialog.ShowDialog() != true) return;
        shell.ImportCodexTasks(candidates.Where((_, i) => boxes[i].IsChecked == true));
    }
}

/// <summary>A scheduled task's name, prompt, rule and notifications, edited; the changed fields, or null.</summary>
sealed class TaskEditor : Window
{
    readonly TextBox name, prompt, rule, watch;
    readonly ComboBox watchKind;
    readonly CheckBox notifyAll;
    readonly TextBlock problem;
    /// <summary>A new-chat task's model and effort for its runs' threads (null for a task that runs in its thread).</summary>
    readonly TextBox? childModel;
    readonly ComboBox? childEffort;

    static Style S(string key) => (Style)Application.Current.FindResource(key);
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);

    TaskEditor(Window owner, ScheduledTask task)
    {
        Owner = owner;
        Title = task.Id.Length == 0 ? "New task" : "Edit task";
        Width = 560;
        SizeToContent = SizeToContent.Height;
        ResizeMode = ResizeMode.NoResize;
        WindowStartupLocation = WindowStartupLocation.CenterOwner;
        ShowInTaskbar = false;
        Background = owner.Background;
        Foreground = owner.Foreground;
        FontFamily = owner.FontFamily;
        FontSize = 13;

        name = new TextBox { Style = S("SearchBox"), Text = task.Name, Tag = "Name", Margin = new Thickness(0, 0, 0, 8) };
        // Not the SearchBox style: its text area is one line high.
        prompt = new TextBox
        {
            Text = task.Prompt, AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, Height = 160, Padding = new Thickness(8, 6, 8, 6),
            VerticalContentAlignment = VerticalAlignment.Top, VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Foreground = B("textBrush"), CaretBrush = B("textBrush"), SelectionBrush = B("accentBrush"), Background = B("bgBrush"),
            BorderBrush = B("border-strongBrush"), FontSize = 13, Margin = new Thickness(0, 0, 0, 8),
        };
        rule = new TextBox { Style = S("SearchBox"), Text = task.RRule.Replace("\n", "\\n"), Tag = "Repeat rule (RRULE)", Margin = new Thickness(0, 0, 0, 4) };
        // The watch: none, a command line, or a built-in GitHub source (its part after "kind:").
        watchKind = new ComboBox { Style = S("SettingComboBox"), Width = 150, Margin = new Thickness(0, 0, 6, 0) };
        foreach (var (label, kind) in WatchKinds) watchKind.Items.Add(new ComboBoxItem { Content = label, Tag = kind });
        var initialKind = task.Watch is not null ? "command" : task.WatchSource is { } src && src.IndexOf(':') is var c and > 0 ? src[..c] : "";
        watchKind.SelectedItem = watchKind.Items.Cast<ComboBoxItem>().FirstOrDefault(i => (string)i.Tag == initialKind) ?? watchKind.Items[0];
        watch = new TextBox
        {
            Style = S("SearchBox"), Width = 360,
            Text = task.Watch is { } argv ? Watches.JoinCommand(argv) : task.WatchSource is { } ws && ws.IndexOf(':') is var at and > 0 ? ws[(at + 1)..] : "",
        };
        void WatchLayout()
        {
            var kind = (string)((ComboBoxItem)watchKind.SelectedItem).Tag;
            watch.IsEnabled = kind.Length > 0;
            watch.Tag = kind switch
            {
                "command" => "e.g. bash D:/tools/watch.sh",
                "github-file" => "owner/repo/path[@ref]",
                "github-releases" => "owner/repo[?stable=only&match=regex&after=tag]",
                "github-commits" => "owner/repo[@branch]",
                "github-tags" => "owner/repo[?stable=only&match=regex]",
                "" => "",
                _ => "owner/repo[?label=x&author=y&state=all&new=only]",
            };
        }
        watchKind.SelectionChanged += (_, _) => WatchLayout();
        WatchLayout();
        AutomationProperties.SetName(watchKind, "Watch source");
        AutomationProperties.SetName(watch, "Watch command or source");
        var watchRow = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 0, 0, 4) };
        watchRow.Children.Add(new TextBlock { Style = S("Text13"), Text = "Watch", Width = 70, VerticalAlignment = VerticalAlignment.Center });
        watchRow.Children.Add(watchKind);
        watchRow.Children.Add(watch);
        var watchHint = new TextBlock
        {
            Style = S("Text12"), Foreground = B("mutedBrush"), TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 8),
            Text = "A watch runs its command at each run instead (no shell, one item per output line, keyed by its first word) and wakes the thread only with new or changed items; the prompt, if any, follows them.",
        };
        var described = new TextBlock { Style = S("Text12"), Opacity = 0.7, Margin = new Thickness(0, 0, 0, 8), TextWrapping = TextWrapping.Wrap };
        problem = new TextBlock { Style = S("Text12"), Foreground = Brushes.IndianRed, TextWrapping = TextWrapping.Wrap };
        var made = DateTimeOffset.FromUnixTimeMilliseconds(task.CreatedAt > 0 ? task.CreatedAt : DateTimeOffset.Now.ToUnixTimeMilliseconds());
        void Describe(string text)
        {
            var ok = Recurrence.Parse(text) is not null;
            var next = ok ? ScheduleForm.NextTimes(text, made, DateTimeOffset.Now, 3) : [];
            described.Text = !ok ? "" : ScheduledTasks.Describe(text)
                + (next.Count > 0 ? " · next: " + string.Join(", ", next.Select(t => t.LocalDateTime.ToString("ddd d MMM HH:mm", System.Globalization.CultureInfo.CurrentCulture))) : " · no more runs");
        }
        Describe(task.RRule);

        // The schedule builder: it writes the rule; a rule typed in is shown in it when it can show all of it.
        var cannotShow = new TextBlock { Style = S("Text12"), Foreground = B("mutedBrush"), TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 6), Text = "This rule has parts the schedule above cannot show (a count, an end date, seconds or a time zone); edit it here, or set the schedule above to replace it." };
        var syncing = false;
        var every = new TextBox { Style = S("SearchBox"), Width = 70, Tag = "N", Margin = new Thickness(6, 0, 6, 0) };
        var unit = new ComboBox { Style = S("SettingComboBox"), Width = 120 };
        foreach (var u in Enum.GetValues<ScheduleUnit>()) unit.Items.Add(new ComboBoxItem { Content = u.ToString().ToLowerInvariant(), Tag = u });
        var dayBoxes = new[] { DayOfWeek.Monday, DayOfWeek.Tuesday, DayOfWeek.Wednesday, DayOfWeek.Thursday, DayOfWeek.Friday, DayOfWeek.Saturday, DayOfWeek.Sunday }
            .Select(d => new CheckBox { Style = S("SettingCheckBox"), Tag = d, Margin = new Thickness(0, 0, 10, 0), Content = new TextBlock { Style = S("Text13"), Text = System.Globalization.CultureInfo.CurrentCulture.DateTimeFormat.GetAbbreviatedDayName(d) } })
            .ToList();
        var monthDays = new TextBox { Style = S("SearchBox"), Tag = "Days of the month, e.g. 1, 15", Width = 220 };
        var times = new TextBox { Style = S("SearchBox"), Tag = "e.g. 20:30", Width = 220 };
        var start = new TextBox { Style = S("SearchBox"), Tag = "yyyy-mm-dd (optional)", Width = 220 };
        static TextBlock Label(string text) => new() { Style = S("Text13"), Text = text, Width = 70, VerticalAlignment = VerticalAlignment.Center };
        StackPanel Row(params UIElement[] items)
        {
            var row = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 0, 0, 6) };
            foreach (var i in items) row.Children.Add(i);
            return row;
        }
        var daysRow = Row([Label("On"), .. dayBoxes]);
        var monthRow = Row(Label("On days"), monthDays);
        var timesLabel = Label("At");
        var timesRow = Row(timesLabel, times);
        var everyRow = Row(Label("Every"), every, unit);
        var startRow = Row(Label("Starting"), start);
        foreach (var (box, label) in new (Control, string)[] { (every, "Every how many"), (unit, "Unit"), (monthDays, "Days of the month"), (times, "At times"), (start, "Starting date") })
            AutomationProperties.SetName(box, label);
        ScheduleUnit Unit() => unit.SelectedItem is ComboBoxItem { Tag: ScheduleUnit u } ? u : ScheduleUnit.Days;
        void Layout()
        {
            var u = Unit();
            daysRow.Visibility = u is ScheduleUnit.Days or ScheduleUnit.Weeks ? Visibility.Visible : Visibility.Collapsed;
            monthRow.Visibility = u == ScheduleUnit.Months ? Visibility.Visible : Visibility.Collapsed;
            timesRow.Visibility = u == ScheduleUnit.Minutes ? Visibility.Collapsed : Visibility.Visible;
            timesLabel.Text = u == ScheduleUnit.Hours ? "At minute" : "At";
            times.Tag = u == ScheduleUnit.Hours ? "Minutes past the hour, e.g. 30" : "e.g. 20:30 (several: 09:30, 20:30)";
        }
        void ShowForm(ScheduleForm form)
        {
            syncing = true;
            every.Text = form.Every.ToString(System.Globalization.CultureInfo.InvariantCulture);
            unit.SelectedItem = unit.Items.Cast<ComboBoxItem>().First(i => (ScheduleUnit)i.Tag == form.Unit);
            foreach (var b in dayBoxes) b.IsChecked = form.Days.Contains((DayOfWeek)b.Tag);
            monthDays.Text = string.Join(", ", form.MonthDays);
            times.Text = form.TimesText();
            start.Text = form.Start?.ToString("yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture) ?? "";
            Layout();
            syncing = false;
        }
        void Build()
        {
            if (syncing) return;
            Layout();
            var u = Unit();
            string? why = null;
            var parsedTimes = ScheduleForm.ParseTimes(times.Text, u);
            var days = monthDays.Text.Split([',', ' '], StringSplitOptions.RemoveEmptyEntries).Select(d => int.TryParse(d, out var day) && day is >= 1 and <= 31 ? day : -1).ToList();
            DateOnly? from = null;
            if (!int.TryParse(every.Text, out var n)) why = "Every takes a number.";
            else if (parsedTimes is null) why = u == ScheduleUnit.Hours ? "At minute takes minutes past the hour, e.g. 30." : "At takes times like 20:30.";
            else if (days.Contains(-1)) why = "Days of the month are numbers from 1 to 31.";
            else if (start.Text.Trim().Length > 0)
            {
                if (DateOnly.TryParseExact(start.Text.Trim(), "yyyy-MM-dd", System.Globalization.CultureInfo.InvariantCulture, System.Globalization.DateTimeStyles.None, out var d)) from = d;
                else why = "Starting takes a date like 2026-12-04.";
            }
            if (why is null)
            {
                var form = new ScheduleForm(u, n, dayBoxes.Where(b => b.IsChecked == true).Select(b => (DayOfWeek)b.Tag).ToList(), days, parsedTimes!, from);
                if (form.ToRule(out why) is { } text)
                {
                    syncing = true;
                    rule.Text = text.Replace("\n", "\\n");
                    syncing = false;
                    cannotShow.Visibility = Visibility.Collapsed;
                    Describe(text);
                }
            }
            problem.Text = why ?? "";
        }
        every.TextChanged += (_, _) => Build();
        unit.SelectionChanged += (_, _) => Build();
        foreach (var b in dayBoxes) { b.Checked += (_, _) => Build(); b.Unchecked += (_, _) => Build(); }
        foreach (var box in new[] { monthDays, times, start }) box.TextChanged += (_, _) => Build();
        if (ScheduleForm.From(task.RRule) is { } initial) ShowForm(initial);
        else ShowForm(new ScheduleForm(ScheduleUnit.Days, 1, [], [], [], null));
        cannotShow.Visibility = ScheduleForm.From(task.RRule) is null ? Visibility.Visible : Visibility.Collapsed;
        rule.TextChanged += (_, _) =>
        {
            var text = rule.Text.Replace("\\n", "\n");
            var ok = Recurrence.Parse(text) is not null;
            Describe(text);
            if (syncing) return;
            problem.Text = ok ? "" : "Not a rule Reframe follows, e.g. FREQ=WEEKLY;BYDAY=MO;BYHOUR=9;BYMINUTE=15";
            var shown = ScheduleForm.From(text);
            if (shown is not null) ShowForm(shown);
            cannotShow.Visibility = shown is null && ok ? Visibility.Visible : Visibility.Collapsed;
        };
        var schedule = new StackPanel { Margin = new Thickness(0, 0, 0, 4) };
        schedule.Children.Add(new TextBlock { Style = S("Text12"), Foreground = B("mutedBrush"), Text = "Schedule (writes the repeat rule below; \"every N\" counts from the starting date, else from when the task was made)", TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 6) });
        foreach (var r in new UIElement[] { everyRow, daysRow, monthRow, timesRow, startRow }) schedule.Children.Add(r);
        notifyAll = new CheckBox
        {
            Style = S("SettingCheckBox"), IsChecked = task.NotificationPolicy == "all", Margin = new Thickness(0, 0, 0, 8),
            Content = new TextBlock { Style = S("Text13"), Text = "Notify after every run (otherwise only when a run could not be delivered)" },
        };
        foreach (var (box, label) in new[] { (name, "Name"), (prompt, "Prompt"), (rule, "Repeat rule") }) AutomationProperties.SetName(box, label);
        // A new-chat task: the model and effort of its runs' threads (empty: the task thread's own).
        StackPanel? childRow = null;
        if (task.NewChat)
        {
            childModel = new TextBox { Style = S("SearchBox"), Width = 200, Text = task.Model ?? "", Tag = "Model (the thread's)", Margin = new Thickness(0, 0, 10, 0) };
            childEffort = new ComboBox { Style = S("SettingComboBox"), Width = 140 };
            childEffort.Items.Add(new ComboBoxItem { Content = "the thread's effort", Tag = "" });
            foreach (var level in NewSession.EffortLevels) childEffort.Items.Add(new ComboBoxItem { Content = level, Tag = level });
            childEffort.SelectedItem = childEffort.Items.Cast<ComboBoxItem>().FirstOrDefault(i => (string)i.Tag == (task.Effort ?? "")) ?? childEffort.Items[0];
            AutomationProperties.SetName(childModel, "Model for the run's thread");
            AutomationProperties.SetName(childEffort, "Effort for the run's thread");
            childRow = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 0, 0, 8) };
            childRow.Children.Add(new TextBlock { Style = S("Text13"), Text = "New thread", Width = 70, VerticalAlignment = VerticalAlignment.Center });
            childRow.Children.Add(childModel);
            childRow.Children.Add(childEffort);
        }

        var save = new Button { Style = S("PrimaryButton"), Content = "Save", Margin = new Thickness(8, 0, 0, 0) };
        save.Click += (_, _) =>
        {
            if (prompt.Text.Trim().Length > ScheduledTasks.MaxPrompt)
            {
                problem.Text = "The prompt is too long; put the details in a file and point to it.";
                return;
            }
            if (WatchProblem() is { } bad)
            {
                problem.Text = bad;
                return;
            }
            if (childModel is not null && childModel.Text.Trim().Any(char.IsWhiteSpace))
            {
                problem.Text = "The model is one name, without spaces.";
                return;
            }
            var watches = (string)((ComboBoxItem)watchKind.SelectedItem).Tag != "";
            if (Recurrence.Parse(rule.Text.Replace("\\n", "\n")) is null || name.Text.Trim().Length == 0 || (prompt.Text.Trim().Length == 0 && !watches))
            {
                if (problem.Text.Length == 0) problem.Text = "A task needs a name, a prompt (or a watch) and a schedule.";
                return;
            }
            DialogResult = true;
        };
        var cancel = new Button { Style = S("ButtonBaseStyle"), Content = "Cancel", IsCancel = true };
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 12, 0, 0) };
        buttons.Children.Add(cancel);
        buttons.Children.Add(save);
        var panel = new StackPanel { Margin = new Thickness(16) };
        foreach (var e in new UIElement?[] { name, prompt, watchRow, watchHint, schedule, rule, cannotShow, described, childRow, notifyAll, problem, buttons })
            if (e is not null) panel.Children.Add(e);
        Content = panel;
        Loaded += (_, _) => Keyboard.Focus(prompt);
    }

    static readonly (string Label, string Kind)[] WatchKinds =
        [("No watch", ""), ("Command", "command"), ("GitHub issues", "github-issues"), ("GitHub PRs", "github-prs"), ("GitHub file", "github-file"),
         ("GitHub releases", "github-releases"), ("GitHub commits", "github-commits"), ("GitHub tags", "github-tags")];

    /// <summary>What is wrong with the watch chosen, or null.</summary>
    string? WatchProblem()
    {
        var kind = (string)((ComboBoxItem)watchKind.SelectedItem).Tag;
        var text = watch.Text.Trim();
        if (kind == "") return null;
        if (kind == "command") return Watches.SplitCommand(text) is [var program, ..] && program.Trim().Length > 0 ? null : "The watch needs a command, e.g. bash D:/tools/watch.sh.";
        return WatchSources.Parse($"{kind}:{text}", out var why) is null ? why : null;
    }

    public static Dictionary<string, object>? Ask(Window owner, ScheduledTask task)
    {
        var editor = new TaskEditor(owner, task);
        if (editor.ShowDialog() != true) return null;
        var kind = (string)((ComboBoxItem)editor.watchKind.SelectedItem).Tag;
        var text = editor.watch.Text.Trim();
        // An empty value removes the field (ScheduledTasks.Update); a new task leaves it out.
        var changes = new Dictionary<string, object>
        {
            ["watch"] = kind == "command" ? Watches.SplitCommand(text) : new List<string>(),
            ["watch_source"] = kind is "" or "command" ? "" : $"{kind}:{text}",
            ["name"] = editor.name.Text.Trim(),
            ["prompt"] = editor.prompt.Text.Trim(),
            ["rrule"] = editor.rule.Text.Trim().Replace("\\n", "\n"),
            ["notification_policy"] = editor.notifyAll.IsChecked == true ? "all" : task.NotificationPolicy == "all" ? "important" : task.NotificationPolicy,
        };
        // A new-chat task's model and effort (an empty one removes it); other tasks keep what they have.
        if (editor.childModel is not null) changes["model"] = editor.childModel.Text.Trim();
        if (editor.childEffort?.SelectedItem is ComboBoxItem { Tag: string effort }) changes["effort"] = effort;
        return changes;
    }
}
