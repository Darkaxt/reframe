using System.IO;
using System.Windows;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The Stages pane's toolbar button beside Disk and its wiring to the shell's threads and profile.</summary>
public partial class MainWindow
{
    readonly StagesPane stages = new() { Visibility = Visibility.Collapsed };
    Button? stagesButton;

    Button StagesButton()
    {
        var button = ToolbarButton("list", "Stages", "Stages: where every project stands");
        button.Click += (_, _) => ShowStages(stages.Visibility != Visibility.Visible);
        stagesButton = button;
        return button;
    }

    void AddStages(Grid workspace)
    {
        Grid.SetColumn(stages, 1);
        Panel.SetZIndex(stages, 3);
        workspace.Children.Add(stages);
        stages.StagesDir = () => Path.Combine(App.ProfileDir, "stages");
        stages.ThreadName = id => state.Sessions.TryGetValue(id, out var s)
            ? StateValues.SessionLabel(s.Name, s.ClaudeName, s.Cwd) : null;
        stages.CanShow = CanShow;
        stages.ThreadShown += id =>
        {
            ShowStages(false);
            ShowSession(id);
        };
        Closed += (_, _) => stages.StopTimers();
    }

    void ShowStages(bool show)
    {
        if (show)
        {
            overview.Visibility = Visibility.Collapsed;
            disk.Visibility = Visibility.Collapsed;
        }
        stages.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
        PanesChanged();
    }
}
