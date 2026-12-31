// Sibling workspace history selector with pagination, full read-only replay, reports,
// inert cross-project handoff and paginated branch message selection (#402 T16/T18).
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

static class AgentHistoryDialog
{
    const int PageLimit = 50;

    public sealed record Callbacks(
        Func<string, string?, int, int, Task<(IReadOnlyList<AgentHistorySession> Sessions, string? Error)>> ListAsync,
        Func<string, string, Task<(string? Text, string? Error)>> ReplayAsync,
        Func<string, string, string, Task<(string? Text, string? Error)>> ReportAsync,
        Func<string, string, Task<(AgentHandoffPlan? Plan, string? Error)>> HandoffAsync,
        Func<int, int, Task<(AgentMessagesPage? Page, string? Error)>> MessagesAsync,
        Func<string, string, Task<string?>> ResumeAsync,
        Func<string, bool, Task<string?>> BranchAsync);

    public static void Show(Window owner, string threadLabel, string currentConversationId, Callbacks callbacks)
    {
        var dialog = new Window
        {
            Owner = owner,
            Title = $"Session history — {threadLabel}",
            Width = 880,
            Height = 640,
            MinWidth = 640,
            MinHeight = 460,
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
        };
        AutomationProperties.SetAutomationId(dialog, "AgentHistoryDialog");
        AutomationProperties.SetName(dialog, "Session history selector");

        var root = new DockPanel { Margin = new Thickness(14) };
        dialog.Content = root;

        var top = new DockPanel { Margin = new Thickness(0, 0, 0, 8) };
        var scopeBox = new ComboBox { Width = 170, Margin = new Thickness(0, 0, 8, 0) };
        scopeBox.Items.Add(new ComboBoxItem { Content = "Verified siblings", Tag = "siblings" });
        scopeBox.Items.Add(new ComboBoxItem { Content = "Current workspace", Tag = "current" });
        scopeBox.Items.Add(new ComboBoxItem { Content = "All projects", Tag = "all" });
        scopeBox.SelectedIndex = 0;
        AutomationProperties.SetAutomationId(scopeBox, "AgentHistoryScopeCombo");
        AutomationProperties.SetName(scopeBox, "History scope");

        var queryBox = new TextBox { MinWidth = 220, VerticalContentAlignment = VerticalAlignment.Center, Padding = new Thickness(6, 3, 6, 3) };
        AutomationProperties.SetAutomationId(queryBox, "AgentHistoryQueryBox");
        AutomationProperties.SetName(queryBox, "Filter by text or exact session ID");

        var searchButton = new Button { Content = "Search", Padding = new Thickness(12, 4, 12, 4), Margin = new Thickness(8, 0, 0, 0), IsDefault = true };
        AutomationProperties.SetAutomationId(searchButton, "AgentHistorySearchButton");

        DockPanel.SetDock(scopeBox, Dock.Left);
        DockPanel.SetDock(searchButton, Dock.Right);
        top.Children.Add(scopeBox);
        top.Children.Add(searchButton);
        top.Children.Add(queryBox);
        DockPanel.SetDock(top, Dock.Top);
        root.Children.Add(top);

        var pager = new DockPanel { Margin = new Thickness(0, 6, 0, 0) };
        var prevBtn = ActionButton("Prev page", "AgentHistoryPrevPageButton");
        var nextBtn = ActionButton("Next page", "AgentHistoryNextPageButton");
        var pageStatus = new TextBlock { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(10, 0, 0, 0) };
        AutomationProperties.SetAutomationId(pageStatus, "AgentHistoryPageStatus");
        DockPanel.SetDock(prevBtn, Dock.Left);
        DockPanel.SetDock(nextBtn, Dock.Left);
        pager.Children.Add(prevBtn);
        pager.Children.Add(nextBtn);
        pager.Children.Add(pageStatus);

        var branchBar = new DockPanel { Margin = new Thickness(0, 8, 0, 0) };
        var loadMessagesBtn = ActionButton("Branch messages", "AgentHistoryLoadMessagesButton");
        var branchMessageBox = new TextBox { MinWidth = 240, VerticalContentAlignment = VerticalAlignment.Center, Padding = new Thickness(6, 3, 6, 3), Margin = new Thickness(6, 0, 6, 0), ToolTip = "Message UUID to branch at" };
        AutomationProperties.SetAutomationId(branchMessageBox, "AgentHistoryBranchMessageBox");
        AutomationProperties.SetName(branchMessageBox, "Message UUID to branch at");
        var branchBeforeCheck = new CheckBox { Content = "Before", VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(4, 0, 6, 0) };
        AutomationProperties.SetAutomationId(branchBeforeCheck, "AgentHistoryBranchBeforeCheck");
        AutomationProperties.SetName(branchBeforeCheck, "Branch before selected message");
        var branchBtn = ActionButton("Branch", "AgentHistoryBranchButton");
        DockPanel.SetDock(loadMessagesBtn, Dock.Left);
        DockPanel.SetDock(branchBtn, Dock.Right);
        DockPanel.SetDock(branchBeforeCheck, Dock.Right);
        branchBar.Children.Add(loadMessagesBtn);
        branchBar.Children.Add(branchBtn);
        branchBar.Children.Add(branchBeforeCheck);
        branchBar.Children.Add(branchMessageBox);

        var footer = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 8, 0, 0) };
        var replayBtn = ActionButton("Replay", "AgentHistoryReplayButton");
        var reportMdBtn = ActionButton("Report (MD)", "AgentHistoryReportMdButton");
        var reportJsonBtn = ActionButton("Report (JSON)", "AgentHistoryReportJsonButton");
        var resumeBtn = ActionButton("Resume", "AgentHistoryResumeButton");
        var copyBtn = ActionButton("Copy PowerShell command", "AgentHistoryCopyHandoffButton");
        copyBtn.Visibility = Visibility.Collapsed;
        var closeBtn = new Button { Content = "Close", IsCancel = true, Padding = new Thickness(12, 5, 12, 5), Margin = new Thickness(8, 0, 0, 0) };
        AutomationProperties.SetAutomationId(closeBtn, "AgentHistoryCloseButton");

        foreach (var b in new[] { replayBtn, reportMdBtn, reportJsonBtn, resumeBtn, copyBtn, closeBtn })
            footer.Children.Add(b);
        var bottomStack = new StackPanel();
        bottomStack.Children.Add(pager);
        bottomStack.Children.Add(branchBar);
        bottomStack.Children.Add(footer);
        DockPanel.SetDock(bottomStack, Dock.Bottom);
        root.Children.Add(bottomStack);

        var split = new Grid();
        split.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        split.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });

        var list = new ListBox { Margin = new Thickness(0, 0, 0, 8) };
        AutomationProperties.SetAutomationId(list, "AgentHistoryList");
        AutomationProperties.SetName(list, "Matching sessions or current conversation messages");
        Grid.SetRow(list, 0);

        var detail = new TextBox
        {
            IsReadOnly = true,
            TextWrapping = TextWrapping.Wrap,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            FontFamily = new System.Windows.Media.FontFamily("Consolas"),
            Padding = new Thickness(8),
        };
        AutomationProperties.SetAutomationId(detail, "AgentHistoryDetailBox");
        AutomationProperties.SetName(detail, "Full session replay, report or handoff details");
        Grid.SetRow(detail, 1);

        split.Children.Add(list);
        split.Children.Add(detail);
        root.Children.Add(split);

        var items = new List<AgentHistorySession>();
        var branchMessages = new List<AgentReplayMessage>();
        var showingMessages = false;
        var sessionOffset = 0;
        var messageOffset = 0;
        var messageTotal = 0;
        var messageTruncated = false;
        string? handoffCommand = null;

        string CurrentScope() => (scopeBox.SelectedItem as ComboBoxItem)?.Tag as string ?? "siblings";
        AgentHistorySession? Selected() => !showingMessages && list.SelectedIndex >= 0 && list.SelectedIndex < items.Count ? items[list.SelectedIndex] : null;

        void UpdateButtons()
        {
            var has = Selected() is not null;
            replayBtn.IsEnabled = has;
            reportMdBtn.IsEnabled = has;
            reportJsonBtn.IsEnabled = has;
            resumeBtn.IsEnabled = has;
            branchBtn.IsEnabled = !string.IsNullOrWhiteSpace(branchMessageBox.Text);
            copyBtn.Visibility = string.IsNullOrWhiteSpace(handoffCommand) ? Visibility.Collapsed : Visibility.Visible;
            if (showingMessages)
            {
                prevBtn.IsEnabled = messageOffset > 0;
                nextBtn.IsEnabled = messageTruncated || (messageOffset + branchMessages.Count) < messageTotal;
                pageStatus.Text = branchMessages.Count == 0
                    ? "Messages: 0"
                    : $"Messages {messageOffset + 1}–{messageOffset + branchMessages.Count} of {messageTotal}";
            }
            else
            {
                prevBtn.IsEnabled = sessionOffset > 0;
                nextBtn.IsEnabled = items.Count >= PageLimit;
                pageStatus.Text = items.Count == 0
                    ? $"Sessions ({CurrentScope()}): 0"
                    : $"Sessions {sessionOffset + 1}–{sessionOffset + items.Count} ({CurrentScope()})";
            }
        }

        async Task RefreshSessionsAsync(int offset)
        {
            showingMessages = false;
            sessionOffset = Math.Max(0, offset);
            handoffCommand = null;
            UpdateButtons();
            detail.Text = "Loading sessions…";
            var (sessions, error) = await callbacks.ListAsync(CurrentScope(), queryBox.Text.Trim(), sessionOffset, PageLimit);
            items = [.. sessions];
            list.Items.Clear();
            foreach (var s in items) list.Items.Add(s.DisplayLine());
            detail.Text = error is not null ? "Error: " + error
                : items.Count == 0 ? "No matching sessions found."
                : $"Loaded {items.Count} session(s) in scope '{CurrentScope()}' (offset {sessionOffset}). Select one to replay, report, or resume.";
            UpdateButtons();
        }

        async Task LoadMessagesPageAsync(int offset)
        {
            showingMessages = true;
            messageOffset = Math.Max(0, offset);
            handoffCommand = null;
            UpdateButtons();
            detail.Text = $"Loading messages for current conversation {currentConversationId} (offset {messageOffset})…";
            var (page, error) = await callbacks.MessagesAsync(messageOffset, PageLimit);
            if (error is not null || page is null) { detail.Text = "Error: " + (error ?? "No messages returned."); UpdateButtons(); return; }
            branchMessages = [.. page.Messages];
            messageTotal = page.Total;
            messageTruncated = page.Truncated;
            list.Items.Clear();
            foreach (var m in branchMessages) list.Items.Add(m.DisplayLine());
            detail.Text = branchMessages.Count == 0
                ? "No branchable messages found on this page."
                : $"Loaded {branchMessages.Count} of {messageTotal} message(s). Select a message to populate its UUID, or inspect its full text below.";
            UpdateButtons();
        }

        list.SelectionChanged += (_, _) =>
        {
            handoffCommand = null;
            if (showingMessages && list.SelectedIndex >= 0 && list.SelectedIndex < branchMessages.Count)
            {
                var msg = branchMessages[list.SelectedIndex];
                branchMessageBox.Text = msg.Id;
                detail.Text = msg.FormatFullReplayLine();
            }
            UpdateButtons();
        };
        branchMessageBox.TextChanged += (_, _) => UpdateButtons();
        scopeBox.SelectionChanged += (_, _) => _ = RefreshSessionsAsync(0);
        searchButton.Click += (_, _) => _ = RefreshSessionsAsync(0);
        loadMessagesBtn.Click += (_, _) => _ = LoadMessagesPageAsync(0);
        prevBtn.Click += (_, _) => _ = showingMessages ? LoadMessagesPageAsync(messageOffset - PageLimit) : RefreshSessionsAsync(sessionOffset - PageLimit);
        nextBtn.Click += (_, _) => _ = showingMessages ? LoadMessagesPageAsync(messageOffset + PageLimit) : RefreshSessionsAsync(sessionOffset + PageLimit);

        replayBtn.Click += async (_, _) =>
        {
            if (Selected() is not { } s) return;
            detail.Text = "Loading full read-only replay…";
            var (text, error) = await callbacks.ReplayAsync(s.Id, CurrentScope());
            detail.Text = error is not null ? "Error: " + error : text ?? "";
        };

        reportMdBtn.Click += async (_, _) =>
        {
            if (Selected() is not { } s) return;
            detail.Text = "Generating Markdown report…";
            var (text, error) = await callbacks.ReportAsync(s.Id, CurrentScope(), "markdown");
            detail.Text = error is not null ? "Error: " + error : text ?? "";
        };

        reportJsonBtn.Click += async (_, _) =>
        {
            if (Selected() is not { } s) return;
            detail.Text = "Generating JSON report…";
            var (text, error) = await callbacks.ReportAsync(s.Id, CurrentScope(), "json");
            detail.Text = error is not null ? "Error: " + error : text ?? "";
        };

        resumeBtn.Click += async (_, _) =>
        {
            if (Selected() is not { } s) return;
            handoffCommand = null;
            UpdateButtons();
            detail.Text = "Checking handoff plan…";
            var (plan, error) = await callbacks.HandoffAsync(s.Id, CurrentScope());
            if (error is not null || plan is null) { detail.Text = "Error: " + (error ?? "No handoff plan returned."); return; }
            if (!plan.IsInPlace)
            {
                handoffCommand = plan.CopyablePowerShellCommand;
                detail.Text = plan.FormatInertHandoff();
                UpdateButtons();
                return;
            }
            detail.Text = $"Resuming {s.Id} in place…";
            var switchError = await callbacks.ResumeAsync(s.Id, plan.RecordedCwd ?? s.RecordedCwd);
            if (switchError is null) dialog.Close();
            else detail.Text = "Resume failed: " + switchError;
        };

        branchBtn.Click += async (_, _) =>
        {
            var atUuid = branchMessageBox.Text.Trim();
            if (string.IsNullOrWhiteSpace(atUuid)) { detail.Text = "Enter or select a message UUID to branch at."; return; }
            var before = branchBeforeCheck.IsChecked == true;
            detail.Text = $"Branching current conversation at {atUuid} (before={before})…";
            var err = await callbacks.BranchAsync(atUuid, before);
            if (err is null) dialog.Close();
            else detail.Text = "Branch failed: " + err;
        };

        copyBtn.Click += (_, _) =>
        {
            if (!string.IsNullOrWhiteSpace(handoffCommand))
            {
                Clipboard.SetText(handoffCommand);
                detail.Text += "\n\nCopied handoff command to clipboard.";
            }
        };

        dialog.Loaded += (_, _) => _ = RefreshSessionsAsync(0);
        dialog.ShowDialog();
    }

    static Button ActionButton(string content, string automationId)
    {
        var btn = new Button { Content = content, Padding = new Thickness(10, 5, 10, 5), Margin = new Thickness(6, 0, 0, 0) };
        AutomationProperties.SetAutomationId(btn, automationId);
        return btn;
    }
}
