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
        disk.CanMoveImages = t => t.Provider != "gemini" && !Runs(t.SessionId);
        disk.MoveImages = async t =>
        {
            if (Runs(t.SessionId)) return "End the thread first";
            if (ClaudeRegistry.TranscriptFile(home, t.ClaudeSessionId) is not { } file) return "No transcript found";
            var moved = await shell.MoveImagesAsync(t.ClaudeSessionId, file);
            System.Diagnostics.Trace.WriteLine($"images: Disk view moved {moved.Images} image(s) of {t.SessionId} into {moved.Files} file(s): {moved.BytesBefore} -> {moved.BytesAfter} bytes");
            if (moved.LinesArchived > 0)
                System.Diagnostics.Trace.WriteLine($"archive: Disk view archived {moved.LinesArchived} line(s) of {t.SessionId}: {moved.BytesArchived} bytes");
            if (moved.Outputs > 0)
                System.Diagnostics.Trace.WriteLine($"outputs: Disk view moved {moved.Outputs} tool output(s) of {t.SessionId}: {moved.BytesOutputs} bytes");
            if (moved.LinesHistory > 0)
                System.Diagnostics.Trace.WriteLine($"history: Disk view moved {moved.LinesHistory} line(s) of {t.SessionId} to its history: {moved.BytesHistory} bytes");
            if (moved.Images == 0 && moved.LinesArchived == 0 && moved.Outputs == 0 && moved.LinesHistory == 0) return "Nothing to move before the last compaction";
            var parts = new List<string>();
            if (moved.Images > 0) parts.Add($"moved {moved.Images} images into {moved.Files} files");
            if (moved.Outputs > 0) parts.Add($"moved {moved.Outputs:N0} tool outputs ({ThreadFiles.Bytes(moved.BytesOutputs)})");
            if (moved.LinesArchived > 0) parts.Add($"archived {moved.LinesArchived:N0} request records ({ThreadFiles.Bytes(moved.BytesArchived)})");
            if (moved.LinesHistory > 0) parts.Add($"moved {moved.LinesHistory:N0} lines of the earlier conversation to its history ({ThreadFiles.Bytes(moved.BytesHistory)})");
            var said = string.Join(" and ", parts);
            return $"{char.ToUpperInvariant(said[0])}{said[1..]}; the transcript went from {ThreadFiles.Bytes(moved.BytesBefore)} to {ThreadFiles.Bytes(moved.BytesAfter)}";
        };
        disk.ThreadShown += id =>
        {
            ShowDisk(false);
            ShowSession(id);
        };
    }

    void ShowDisk(bool show)
    {
        if (show)
        {
            overview.Visibility = Visibility.Collapsed;
            stages.Visibility = Visibility.Collapsed;
        }
        disk.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
        PanesChanged();
    }
}
