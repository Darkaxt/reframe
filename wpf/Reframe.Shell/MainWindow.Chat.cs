using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Microsoft.Terminal.Wpf;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A tile's chat view, and the button that changes between it and the terminal.</summary>
public partial class MainWindow
{
    /// <summary>The Chat / Terminal choice (a preference, for all threads): every tile of this window follows it.</summary>
    public void ShowChatViews(bool show)
    {
        foreach (var tile in tiles.Values) tile.SetChat?.Invoke(show);
    }

    public void ShowChatThreadsFolded()
    {
        foreach (var tile in tiles.Values) tile.Chat?.Invoke()?.ThreadsChanged();
    }

    (Action<bool> Show, Func<ChatView?> Chat, Button Toggle) ChatOf(string sessionId, TerminalControl control, HostTerminalConnection terminal, FrameworkElement terminalHost, Grid content)
    {
        ChatView? chat = null;
        var toggle = ChatToggle();
        void Show(bool on)
        {
            if (chat is null)
            {
                if (!on) return;
                chat = new ChatView(ChatThreadOf(sessionId, terminal, () =>
                {
                    // This tile only (the Chat / Terminal choice of all threads stays): the prompt is answered there.
                    Show(false);
                    if (FindHost(control) is { } host) FocusTerminal(host);
                })) { Visibility = Visibility.Collapsed };
                content.Children.Add(chat);
            }
            chat.Visibility = on ? Visibility.Visible : Visibility.Collapsed;
            // Hidden, not Collapsed: the terminal keeps its size (a collapsed one was resized to nothing under the session).
            terminalHost.Visibility = on ? Visibility.Hidden : Visibility.Visible;
            ShowToggle(toggle, on);
            tiles.GetValueOrDefault(sessionId)?.Stage.Place();
        }
        toggle.Click += (_, _) =>
        {
            // One choice for every thread, kept across restarts.
            var on = chat?.Visibility != Visibility.Visible;
            shell.SetChatView(on);
            if (!on && FindHost(control) is { } host) FocusTerminal(host);
        };
        return (Show, () => chat, toggle);
    }

    internal static Button ChatToggle()
    {
        var toggle = new Button
        {
            Style = S("IconButton"), VerticalAlignment = VerticalAlignment.Center, Width = double.NaN, MinWidth = 24,
            Content = new TextBlock { Style = S("Text12"), Margin = new Thickness(8, 0, 8, 0) },
        };
        AutomationProperties.SetName(toggle, "Chat view");
        ShowToggle(toggle, false);
        return toggle;
    }

    internal static void ShowToggle(Button toggle, bool on)
    {
        ((TextBlock)toggle.Content).Text = on ? "Terminal" : "Chat";
        toggle.ToolTip = on ? "Back to the terminal" : "Show the conversation as a chat";
    }

    ChatThread ChatThreadOf(string sessionId, HostTerminalConnection terminal, Action showTerminal)
    {
        SessionRecord? Record() => state.Sessions.GetValueOrDefault(sessionId);
        ScheduledTask? TaskOf(string id) => shell.ScheduledTasksList.FirstOrDefault(t => t.Id == id);
        return new ChatThread
        {
            Id = sessionId,
            Drafts = shell.Drafts,
            Conversation = () => Record()?.ClaudeSessionId ?? "",
            Folder = () => Record()?.Cwd,
            Title = () => Record()?.Name ?? "Thread",
            Provider = () => Record()?.Launch.Provider,
            Status = () => shell.StatusOf(sessionId),
            Permission = () => Record()?.Launch.PermissionMode ?? "default",
            PermissionMenu = target =>
            {
                if (Record() is { } own) ShowMenu([.. ContextMenus.PermissionMenu(own, true).Submenu!], target, null, sessionId);
            },
            Scheduled = () => shell.ScheduledTasksList.Where(t => t.TargetThreadId == sessionId).Select(t =>
            {
                if (t.IsWait) return new ChatTask(t.Id, t.Name, "", Waits.Listed(t, shell.IsRunPending(t.Id), DateTimeOffset.Now), true, false, false, Wait: true);
                var next = TasksDialog.NextOf(t, ScheduledTasks.ReadRuns(ShellController.TasksDir, t.Id));
                var waiting = shell.IsRunPending(t.Id);
                return new ChatTask(t.Id, t.Name, ScheduledTasks.Describe(t.RRule),
                    waiting ? "a run waits for this thread" : !t.Active ? "paused" : next is { } n ? $"next {n.LocalDateTime:ddd d MMM HH:mm}" : "no more runs", t.Active, t.IsWatch, waiting);
            }).ToList(),
            OpenTask = (task, below) => TasksDialog.OpenFor(this, shell, sessionId, below, task),
            RunTask = id =>
            {
                if (TaskOf(id) is { } task) shell.RunTaskNow(task);
            },
            PauseTask = id =>
            {
                if (TaskOf(id) is { } task) shell.SetTaskStatus(task, !task.Active);
            },
            StopWait = id =>
            {
                if (TaskOf(id) is { } task) shell.DeleteTask(task);
            },
            Wait = () => shell.WaitOf(sessionId),
            StopWaiting = () => shell.StopWaits(sessionId),
            Stage = () => tiles.GetValueOrDefault(sessionId)?.Stage.Current,
            Model = () => shell.ChatModelOf(sessionId),
            Launch = () => (Record()?.Launch.Model, Record()?.Launch.Effort),
            ChooseModel = (model, effort) => shell.ChooseModel(sessionId, model, effort),
            Send = (text, images) => shell.SendChat(sessionId, text, images),
            Interrupt = () => terminal.WriteInput("\u001b"),
            ShowTerminal = showTerminal,
            Fork = async (uuid, before) =>
            {
                if (await shell.ForkSessionAsync(WindowId, sessionId, uuid, before) is { } fork) OfferTasksToFork(sessionId, fork);
            },
            WrapCode = () => state.Preferences.WrapCode,
            Width = () => ChatWidths.Parse(state.Preferences.ChatWidth),
            WorkingThreads = () => Core.WorkingThreads.Select(sessionId, state.Sessions, shell.DisplayStatusOf, shell.WorkOf, shell.ListedAtWork),
            PausedBelow = () => Core.WorkingThreads.PausedBelow(sessionId, state.Sessions),
            Pause = () => shell.PauseOf(sessionId),
            Continue = () => shell.ContinueThread(sessionId),
            RunningWork = () => shell.RunningWorkOf(sessionId),
            ShowThread = id =>
            {
                if (!shell.FocusExistingWindow(WindowId, id)) ShowSession(id);
            },
            ThreadsFolded = () => state.Preferences.ChatThreadsFolded,
            SetThreadsFolded = shell.SetChatThreadsFolded,
            SignInState = () => ProviderSignIn.ProviderOf(Record()) is { } p ? shell.SignInStateOf(p) : null,
            SignInAct = () =>
            {
                if (ProviderSignIn.ProviderOf(Record()) is { } p) shell.ActOnSignIn(p);
            },
        };
    }
}
