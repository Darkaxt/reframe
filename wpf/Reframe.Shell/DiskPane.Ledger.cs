using System.Globalization;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The Disk pane's ledger (<see cref="FolderLedger"/>): the roots with their sizes, then each folder in them with
/// its state in words, its end, its maker, what it is for, its size and how much it grew. Nothing is deleted from here.</summary>
public sealed partial class DiskPane
{
    const int FirstFolders = 12;
    bool showAllFolders;

    /// <summary>Shows a report as if it had been measured (captures).</summary>
    internal void Show(DiskReport measured)
    {
        report = measured;
        Render();
    }

    FrameworkElement LedgerSection(LedgerReport ledger)
    {
        var stack = new StackPanel { Margin = new Thickness(0, 0, 0, 16) };
        stack.Children.Add(OverviewPane.Heading("Folders threads make"));
        var inner = new StackPanel();
        var since = ledger.ComparedWith is { } at ? at.ToLocalTime().ToString("d MMM", CultureInfo.InvariantCulture) : null;
        foreach (var root in ledger.Roots) inner.Children.Add(RootRow(root, ledger.Folders.Count(f => f.Root == root.Root), since));
        var intro = OverviewPane.Muted("Past their end, forgotten and undeclared folders come first. Forgotten: a Temp folder whose thread is deleted, ended with it untouched for 3 days, "
            + "or open with it untouched for 14 days. Undeclared: outside Temp and without a " + TempCleanup.KeepFile
            + " file, which says what a folder is for and until when. The weekly cleanup round asks the threads that made them to tidy up; Settings adds folders to look in."
            + (ledger.Roots.Any(r => !r.Listed) ? " Without the Pathweft index only the folders whose making Reframe recorded are listed." : ""));
        intro.TextWrapping = TextWrapping.Wrap;
        intro.Margin = new Thickness(0, 10, 0, 4);
        inner.Children.Add(intro);
        foreach (var folder in showAllFolders ? ledger.Folders : ledger.Folders.Take(FirstFolders)) inner.Children.Add(FolderRow(folder, since));
        if (!showAllFolders && ledger.Folders.Count > FirstFolders)
        {
            var more = new Button
            {
                Style = S("ToolbarButton"), Content = new TextBlock { Text = $"Show all {ledger.Folders.Count} folders", Style = S("Text12") },
                Padding = new Thickness(10, 3, 10, 3), Margin = new Thickness(0, 12, 0, 0), HorizontalAlignment = HorizontalAlignment.Left,
            };
            more.Click += (_, _) => { showAllFolders = true; Render(); };
            inner.Children.Add(more);
        }
        stack.Children.Add(OverviewPane.Card(inner));
        return stack;
    }

    static FrameworkElement RootRow(LedgerRootSize root, int folders, string? since)
    {
        var row = new DockPanel { Margin = new Thickness(0, 2, 0, 2) };
        var size = new TextBlock { FontSize = 13, FontWeight = FontWeights.SemiBold, Foreground = B("textBrush"), Text = root.Bytes is { } bytes ? ThreadFiles.Bytes(bytes) : "" };
        DockPanel.SetDock(size, Dock.Right);
        row.Children.Add(size);
        var detail = OverviewPane.Muted($"{folders} {(root.Listed ? "" : "recorded ")}folder{(folders == 1 ? "" : "s")}{(Grown(root.Growth, since) is { } grown ? " · " + grown : "")}");
        detail.Margin = new Thickness(10, 0, 0, 0);
        detail.VerticalAlignment = VerticalAlignment.Center;
        var left = new StackPanel { Orientation = Orientation.Horizontal };
        left.Children.Add(new TextBlock { Text = root.Root.Path, FontSize = 13, FontWeight = FontWeights.SemiBold, Foreground = B("textBrush") });
        left.Children.Add(detail);
        row.Children.Add(left);
        return row;
    }

    static FrameworkElement FolderRow(LedgerFolder folder, string? since)
    {
        var row = new DockPanel { Margin = new Thickness(0, 12, 0, 0) };
        var numbers = new StackPanel { Margin = new Thickness(16, 0, 0, 0) };
        numbers.Children.Add(new TextBlock { Text = ThreadFiles.Bytes(folder.Bytes), FontSize = 12, FontWeight = FontWeights.SemiBold, Foreground = B("textBrush"), TextAlignment = TextAlignment.Right });
        if (Grown(folder.Growth, since) is { } grown)
        {
            var growth = OverviewPane.Muted(grown);
            growth.TextAlignment = TextAlignment.Right;
            numbers.Children.Add(growth);
        }
        DockPanel.SetDock(numbers, Dock.Right);
        row.Children.Add(numbers);

        // The state is a word in a column of its own, heavier when the folder wants a look.
        var word = new TextBlock
        {
            Text = StateWord(folder.State), FontSize = 12, Width = 92, Foreground = B("textBrush"),
            FontWeight = folder.State is FolderState.Expired or FolderState.Forgotten or FolderState.Undeclared ? FontWeights.Bold : FontWeights.Normal,
        };
        DockPanel.SetDock(word, Dock.Left);
        row.Children.Add(word);

        var text = new StackPanel();
        text.Children.Add(new TextBox
        {
            Text = folder.Path, IsReadOnly = true, BorderThickness = new Thickness(0), Background = Brushes.Transparent, Padding = new Thickness(0),
            FontSize = 12, Foreground = B("textBrush"), TextWrapping = TextWrapping.Wrap,
        });
        if (folder.Term.Purpose.Length > 0)
            text.Children.Add(new TextBlock { Text = folder.Term.Purpose, FontSize = 12, Foreground = B("textBrush"), TextWrapping = TextWrapping.Wrap });
        var detail = OverviewPane.Muted(Details(folder));
        detail.TextWrapping = TextWrapping.Wrap;
        text.Children.Add(detail);
        row.Children.Add(text);
        AutomationProperties.SetName(row, $"{folder.Path}, {StateWord(folder.State)}, {ThreadFiles.Bytes(folder.Bytes)}");
        return row;
    }

    /// <summary>"until 2027-01-31 · made by Parser rewrite for D:\Projects\Alpha on 3 Dec · untouched 9 d".</summary>
    static string Details(LedgerFolder folder)
    {
        var parts = new List<string>();
        if (folder.Term.Kind != TermKind.None) parts.Add(folder.End);
        var made = folder.CreatedUtc == DateTime.MinValue ? "" : " on " + folder.CreatedUtc.ToLocalTime().ToString(folder.CreatedUtc.Year == DateTime.UtcNow.Year ? "d MMM" : "d MMM yyyy", CultureInfo.InvariantCulture);
        parts.Add(folder.ThreadId is null ? "maker unknown" + (made.Length > 0 ? ", made" + made : "")
            : $"made by {folder.ThreadName ?? "a deleted thread"}{(folder.Project is { Length: > 0 } project ? " for " + project : "")}{made}");
        parts.Add("untouched " + Untouched(folder.NewestUtc));
        return string.Join(" · ", parts);
    }

    static string StateWord(FolderState state) => state switch
    {
        FolderState.Expired => "Past its end",
        FolderState.Forgotten => "Forgotten",
        FolderState.Undeclared => "Undeclared",
        FolderState.Kept => "Kept",
        _ => "Disposable",
    };

    static string? Grown(long? growth, string? since) => (growth, since) switch
    {
        (null, _) or (_, null) => null,
        ( > -1024 and < 1024, _) => $"same as on {since}",
        ( > 0, _) => $"+{ThreadFiles.Bytes(growth.Value)} since {since}",
        _ => $"\u2212{ThreadFiles.Bytes(-growth.Value)} since {since}",
    };
}
