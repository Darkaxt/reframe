using System.IO;
using System.Windows;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The Disk pane's toolbar button beside the Overview and its inputs: the shell's threads and where their
/// files are (Claude Code's home, agy's, the profile's temporary folder, the host's scratch ownership).</summary>
public partial class MainWindow
{
    readonly DiskPane disk = new() { Visibility = Visibility.Collapsed };
    Button? diskButton;

    Button DiskButton()
    {
        var button = ToolbarButton("folder", "Disk", "Disk: what each thread takes on disk");
        button.Click += (_, _) => ShowDisk(disk.Visibility != Visibility.Visible);
        diskButton = button;
        return button;
    }

    void AddDisk(Grid workspace)
    {
        Grid.SetColumn(disk, 1);
        Panel.SetZIndex(disk, 3);
        workspace.Children.Add(disk);
        disk.Inputs = () =>
        {
            var runtime = Environment.GetEnvironmentVariable("REFRAME_RUNTIME") is { Length: > 0 } r ? r : Path.GetTempPath();
            var places = new DiskPlaces(home, Antigravity.Home(), runtime, Path.Combine(HostFiles.HostDir(App.ProfileDir), "scratch-owners.json"));
            var threads = state.Sessions.Values
                .Select(s => new DiskThreadInfo(s.Id, s.ClaudeSessionId, StateValues.SessionLabel(s.Name, s.ClaudeName, s.Cwd), s.Lifecycle, s.Launch.Provider))
                .ToList();
            return (places, threads);
        };
        disk.CanShow = CanShow;
        disk.TidyUp = shell.CleanupRoundAsync;
        disk.Tidying = () => shell.CleanupRunning;
        disk.ThreadShown += id =>
        {
            ShowDisk(false);
            ShowSession(id);
        };
    }

    void ShowDisk(bool show)
    {
        if (show) overview.Visibility = Visibility.Collapsed;
        disk.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
        PanesChanged();
    }
}
