// Foreground /ide open editor picker targeting the host-verified active checkout (#402 T17).
using System.Diagnostics;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

static class AgentIdeDialog
{
    public static (IdeEditorChoice? Choice, string? Message) PickEditor(Window? owner, string threadLabel, string targetPath, IReadOnlyList<IdeEditorChoice>? editors = null)
    {
        var choices = editors ?? AgentIdeDiscovery.Discover();
        if (choices.Count == 0)
            return (null, $"No supported installed editor found in trusted locations. Open manually: {targetPath}");
        if (owner is null)
            return (null, $"No active window to select an editor. Open manually: {targetPath}");

        var dialog = new Window
        {
            Owner = owner,
            Title = $"Open in editor — {threadLabel}",
            Width = 520,
            Height = 320,
            MinWidth = 360,
            MinHeight = 240,
            WindowStartupLocation = WindowStartupLocation.CenterOwner,
        };
        AutomationProperties.SetAutomationId(dialog, "AgentIdeDialog");
        AutomationProperties.SetName(dialog, "Select editor to open active checkout");

        var root = new DockPanel { Margin = new Thickness(16) };
        dialog.Content = root;

        var header = new TextBlock { Text = $"Verified checkout:\n{targetPath}", TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 10) };
        AutomationProperties.SetAutomationId(header, "AgentIdeTargetPath");
        DockPanel.SetDock(header, Dock.Top);
        root.Children.Add(header);

        var footer = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 10, 0, 0) };
        var cancel = new Button { Content = "Cancel", IsCancel = true, Padding = new Thickness(12, 5, 12, 5) };
        var open = new Button { Content = "Open", IsDefault = true, Padding = cancel.Padding, Margin = new Thickness(8, 0, 0, 0) };
        AutomationProperties.SetAutomationId(cancel, "AgentIdeCancelButton");
        AutomationProperties.SetAutomationId(open, "AgentIdeOpenButton");
        footer.Children.Add(cancel);
        footer.Children.Add(open);
        DockPanel.SetDock(footer, Dock.Bottom);
        root.Children.Add(footer);

        var list = new ListBox();
        AutomationProperties.SetAutomationId(list, "AgentIdeEditorList");
        AutomationProperties.SetName(list, "Available editors");
        foreach (var c in choices) list.Items.Add($"{c.Name} ({c.Executable})");
        list.SelectedIndex = 0;
        root.Children.Add(list);

        open.Click += (_, _) => dialog.DialogResult = true;
        list.MouseDoubleClick += (_, _) => { if (list.SelectedIndex >= 0) dialog.DialogResult = true; };
        dialog.ContentRendered += (_, _) => list.Focus();
        var selected = dialog.ShowDialog() == true && list.SelectedIndex >= 0 ? choices[list.SelectedIndex] : null;
        return selected is null ? (null, "Editor launch cancelled.") : (selected, null);
    }

    public static string LaunchEditor(IdeEditorChoice selected, string verifiedTargetPath)
    {
        if (!AgentIdeDiscovery.IsTrustedExecutable(selected.Executable))
            return $"Refused untrusted editor path: {selected.Executable}. Open manually: {verifiedTargetPath}";
        try
        {
            var start = new ProcessStartInfo
            {
                FileName = selected.Executable,
                UseShellExecute = false,
            };
            start.ArgumentList.Add(verifiedTargetPath);
            Process.Start(start);
            return $"Opened {verifiedTargetPath} in {selected.Name}.";
        }
        catch (Exception ex) when (ex is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            return $"Could not launch {selected.Name}: {ex.Message}. Open manually: {verifiedTargetPath}";
        }
    }
}
