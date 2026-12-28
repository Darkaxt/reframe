using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Interop;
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
            return (new DiskPlaces(home, Antigravity.Home(), runtime, shell.LedgerPlaces()), shell.DiskThreads());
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

    /// <summary>The Disk pane with a synthetic ledger: a folder in every state.</summary>
    async Task CaptureDiskAsync(HwndSource popup, string dir)
    {
        const long mb = 1L << 20;
        var now = DateTimeOffset.UtcNow;
        var (temp, projects) = (new LedgerRoot(@"D:\Temp", true), new LedgerRoot(@"D:\Projects", false));
        LedgerFolder Folder(LedgerRoot root, string name, string? thread, string? project, double madeDays, long bytes, double untouchedDays, string file, FolderState state, string end, long? growth) =>
            new(root.Path + "\\" + name, root, thread is null ? null : "id-" + thread, thread, project, now.UtcDateTime.AddDays(-madeDays), bytes, now.UtcDateTime.AddDays(-untouchedDays),
                file.Length > 0 ? FolderTerm.Parse(file) : FolderTerm.None, state, end, growth);
        var ledger = new LedgerReport(
        [
            Folder(projects, "alpha-release-1.4.0", "Release notes", @"D:\Projects\Alpha", 40, 5200 * mb, 21, "until: release 1.4.0\nThe signed build, until it can be downloaded.", FolderState.Expired, "until release 1.4.0 of Acme/Alpha, which is published", 0),
            Folder(temp, "parser-worktree", "Parser rewrite", @"D:\Projects\Alpha", 30, 2300 * mb, 16, "", FolderState.Forgotten, "disposable", 0),
            Folder(projects, "beta-experiment", null, null, 90, 760 * mb, 3, "", FolderState.Undeclared, "", 310 * mb),
            Folder(temp, "query-bench", "Query planner", @"D:\Projects\Beta", 2, 9400 * mb, 0, "", FolderState.Disposable, "disposable", 9400 * mb),
            Folder(projects, "alpha", null, null, 400, 4100 * mb, 0, "The main checkout.", FolderState.Kept, "permanent", -120 * mb),
            Folder(projects, "alpha-nightly-20261227", "Nightly builds", @"D:\Projects\Alpha", 1, 900 * mb, 1, "keep: last 3\nNightly builds to compare with.", FolderState.Kept, "the last 3 of its kind are kept", 900 * mb),
        ], [new(temp, 118_000 * mb, 9100 * mb, true), new(projects, 64_000 * mb, 1090 * mb, true)], now.AddDays(-7));
        // Before the page shows: without a report it would measure this computer.
        disk.Show(new DiskReport([], ledger, now));
        ShowDisk(true);
        await DiagCapture.SettleAsync(Dispatcher, 500);
        DiagCapture.Save(popup, root, dir, "disk");
        ShowDisk(false);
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
