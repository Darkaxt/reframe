// Foreground worktree exit confirmation dialog adapted from OpenClaude src/components/WorktreeExitDialog.tsx @ 2fb88b8.
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

static class AgentWorktreeExitDialog
{
    public static AgentWorktreeExitChoice Show(Window owner, string threadLabel, AgentWorktreeExitPreview preview)
    {
        var choice = AgentWorktreeExitChoice.Cancel;
        var dialog = new Window
        {
            Owner = owner,
            Title = $"Exiting worktree session — {threadLabel}",
            Width = 640,
            MinWidth = 420,
            SizeToContent = SizeToContent.Height,
            MaxHeight = 520,
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
            ResizeMode = ResizeMode.NoResize,
        };
        AutomationProperties.SetAutomationId(dialog, "AgentWorktreeExitDialog");
        AutomationProperties.SetName(dialog, "Exiting worktree session");

        var root = new DockPanel { Margin = new Thickness(18) };
        dialog.Content = root;

        var buttons = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 14, 0, 0) };
        var cancel = new Button { Content = "Cancel", IsCancel = true, Padding = new Thickness(14, 6, 14, 6) };
        AutomationProperties.SetAutomationId(cancel, "WorktreeExitCancelButton");
        AutomationProperties.SetName(cancel, "Cancel and return to chat");

        var remove = new Button
        {
            Content = "Remove worktree",
            IsEnabled = preview.CanRemove,
            Padding = cancel.Padding,
            Margin = new Thickness(10, 0, 0, 0),
            ToolTip = preview.RemoveWarning(),
        };
        AutomationProperties.SetAutomationId(remove, "WorktreeExitRemoveButton");
        AutomationProperties.SetName(remove, "Remove worktree");

        var keep = new Button
        {
            Content = "Keep worktree",
            IsDefault = true,
            Padding = cancel.Padding,
            Margin = new Thickness(10, 0, 0, 0),
            ToolTip = string.IsNullOrWhiteSpace(preview.Path) ? "Keep the worktree" : $"Stays at {preview.Path}",
        };
        AutomationProperties.SetAutomationId(keep, "WorktreeExitKeepButton");
        AutomationProperties.SetName(keep, "Keep worktree (default)");

        cancel.Click += (_, _) => { choice = AgentWorktreeExitChoice.Cancel; dialog.DialogResult = false; };
        keep.Click += (_, _) => { choice = AgentWorktreeExitChoice.Keep; dialog.DialogResult = true; };
        remove.Click += (_, _) => { choice = AgentWorktreeExitChoice.Remove; dialog.DialogResult = true; };

        buttons.Children.Add(cancel);
        buttons.Children.Add(remove);
        buttons.Children.Add(keep);
        DockPanel.SetDock(buttons, Dock.Bottom);
        root.Children.Add(buttons);

        var body = new StackPanel();
        var summary = new TextBlock { Text = preview.FormatSummary(), TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 10) };
        AutomationProperties.SetAutomationId(summary, "WorktreeExitSummaryText");
        body.Children.Add(summary);

        var warning = new TextBlock { Text = "Remove: " + preview.RemoveWarning(), TextWrapping = TextWrapping.Wrap, Opacity = 0.85 };
        AutomationProperties.SetAutomationId(warning, "WorktreeExitRemoveWarning");
        body.Children.Add(warning);

        root.Children.Add(body);
        dialog.ContentRendered += (_, _) => keep.Focus();
        return dialog.ShowDialog() == true ? choice : AgentWorktreeExitChoice.Cancel;
    }
}
