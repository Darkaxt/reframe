using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;

namespace Reframe.Shell;

sealed partial class AgentHistoryDialog
{
    Window dialog = null!;
    readonly ComboBox scopeBox = new() { Width = 170 };
    readonly TextBox queryBox = new() { MinWidth = 160 };
    readonly Button searchButton = Button("Search", "SearchButton");
    readonly Button prevBtn = Button("Prev page", "PrevPageButton");
    readonly Button nextBtn = Button("Next page", "NextPageButton");
    readonly TextBlock pageStatus = new() { VerticalAlignment = VerticalAlignment.Center };
    readonly Button loadMessagesBtn = Button("Branch messages", "LoadMessagesButton");
    readonly TextBox branchMessageBox = new() { MinWidth = 230, ToolTip = "Optional message UUID to branch at" };
    readonly TextBox branchNameBox = new() { MinWidth = 125, ToolTip = "Optional branch conversation title" };
    readonly CheckBox branchBeforeCheck = new() { Content = "Before", VerticalAlignment = VerticalAlignment.Center };
    readonly Button branchBtn = Button("Branch", "BranchButton");
    readonly Button replayBtn = Button("Replay", "ReplayButton");
    readonly Button reportMdBtn = Button("Report (MD)", "ReportMdButton");
    readonly Button reportJsonBtn = Button("Report (JSON)", "ReportJsonButton");
    readonly Button resumeBtn = Button("Resume", "ResumeButton");
    readonly Button archiveBtn = Button("Archive", "ArchiveButton");
    readonly Button archivedBtn = Button("Archived sessions", "ArchivedSessionsButton");
    readonly Button copyBtn = Button("Copy PowerShell command", "CopyHandoffButton");
    readonly ListBox list = new() { DisplayMemberPath = nameof(Row.Text), Margin = new Thickness(0, 0, 0, 8) };
    readonly TextBox detail = new() { IsReadOnly = true, TextWrapping = TextWrapping.Wrap, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Padding = new Thickness(8) };

    void BuildView(Window owner, string label)
    {
        dialog = Identified(new Window
        {
            Owner = owner, Title = $"Session history — {label}", Width = 880, Height = 640,
            MinWidth = 640, MinHeight = 460, WindowStartupLocation = WindowStartupLocation.CenterOwner,
        }, "Dialog", "Session history selector");
        var root = new DockPanel { Margin = new Thickness(14) };
        dialog.Content = root;
        scopeBox.Items.Add(new ComboBoxItem { Content = "Verified siblings", Tag = "siblings" });
        scopeBox.Items.Add(new ComboBoxItem { Content = "Current workspace", Tag = "current" });
        scopeBox.Items.Add(new ComboBoxItem { Content = "All projects", Tag = "all" });
        scopeBox.SelectedIndex = 0;
        searchButton.IsDefault = intent == "/sessions";
        replayBtn.IsDefault = intent == "/replay";
        resumeBtn.IsDefault = intent == "/resume";
        var top = Bar(Identified(scopeBox, "ScopeCombo", "History scope"),
            Identified(queryBox, "QueryBox", "Filter by text or exact session ID"), searchButton);
        if (exactQuery is not null) top.Children.Add(new TextBlock { Text = $"Exact ID or title: {exactQuery}", TextWrapping = TextWrapping.Wrap });
        DockPanel.SetDock(top, Dock.Top);
        root.Children.Add(top);

        var close = Button("Close", "CloseButton");
        close.IsCancel = true;
        var bottom = new StackPanel();
        bottom.Children.Add(Bar(prevBtn, nextBtn, Identified(pageStatus, "PageStatus"), archivedBtn));
        bottom.Children.Add(Bar(loadMessagesBtn,
            Identified(branchMessageBox, "BranchMessageBox", "Message UUID to branch at"),
            Identified(branchBeforeCheck, "BranchBeforeCheck", "Branch before selected message"),
            Identified(branchNameBox, "BranchNameBox", "Optional branch conversation title"), branchBtn));
        bottom.Children.Add(Bar(replayBtn, reportMdBtn, reportJsonBtn, resumeBtn, archiveBtn, copyBtn, close));
        DockPanel.SetDock(bottom, Dock.Bottom);
        root.Children.Add(bottom);

        var split = new Grid();
        split.RowDefinitions.Add(new RowDefinition());
        split.RowDefinitions.Add(new RowDefinition());
        split.Children.Add(Identified(list, "List", "Matching sessions or current conversation messages"));
        split.Children.Add(Identified(detail, "DetailBox", "History details, report or handoff"));
        Grid.SetRow(detail, 1);
        root.Children.Add(split);
        UpdateButtons();
    }

    static WrapPanel Bar(params UIElement[] controls)
    {
        var panel = new WrapPanel { Margin = new Thickness(0, 4, 0, 4) };
        foreach (var control in controls) panel.Children.Add(control);
        return panel;
    }

    static Button Button(string text, string suffix) => Identified(new Button
    {
        Content = text, Padding = new Thickness(10, 5, 10, 5), Margin = new Thickness(3),
    }, suffix);

    static T Identified<T>(T element, string suffix, string? name = null) where T : UIElement
    {
        AutomationProperties.SetAutomationId(element, "AgentHistory" + suffix);
        if (name is not null) AutomationProperties.SetName(element, name);
        return element;
    }
}
