using System.IO;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Shapes;
using System.Windows.Shell;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// The Overview (backlog #14): a toolbar button beside Sessions that shows the Overview pane over the layout, and the
/// host's <c>overview</c> index configured once attached as the primary client (the cache in the profile, Claude Code's
/// home), done by ShellController once attached.
/// </summary>
public partial class MainWindow
{
    readonly OverviewPane overview = new() { Visibility = Visibility.Collapsed };
    Button? overviewButton;

    Button OverviewButton()
    {
        // A small calendar glyph of four squares (none of the Electron icons fits; icons.tsx has no chart).
        var glyph = new UniformGrid { Rows = 2, Columns = 2, Width = 12, Height = 12, VerticalAlignment = VerticalAlignment.Center };
        foreach (var level in new[] { 4, 2, 1, 3 })
            glyph.Children.Add(new Rectangle { Fill = new SolidColorBrush(OverviewPane.Levels[level]), Margin = new Thickness(0.75), RadiusX = 1, RadiusY = 1 });
        var content = new StackPanel { Orientation = Orientation.Horizontal };
        content.Children.Add(glyph);
        content.Children.Add(new TextBlock { Text = "Overview", Style = S("Text13"), Margin = new Thickness(6, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center });
        var button = new Button { Style = S("ToolbarButton"), Content = content, ToolTip = "Overview: your thread activity", Margin = new Thickness(0, 0, 8, 0) };
        AutomationProperties.SetName(button, "Overview");
        WindowChrome.SetIsHitTestVisibleInChrome(button, true);
        button.Click += (_, _) => ShowOverview(overview.Visibility != Visibility.Visible);
        overviewButton = button;
        return button;
    }

    /// <summary>What the Overview covers: the layout, whose terminals are windows of their own that WPF cannot draw over
    /// (they showed through the pane), so the layout is hidden while the pane shows.</summary>
    UIElement? overviewCovers;

    void AddOverview(Grid workspace, UIElement layout)
    {
        overviewCovers = layout;
        Grid.SetColumn(overview, 1);
        Panel.SetZIndex(overview, 3);
        workspace.Children.Add(overview);
        overview.CanOpen = claudeSessionId => SessionOfThread(claudeSessionId) is { } id && CanShow(id);
        overview.OpenCreatedAt = () => state.Sessions.Values.Where(s => s.Lifecycle == "open").Select(s => s.CreatedAt);
        overview.ThreadOpened += thread =>
        {
            if (SessionOfThread(thread.SessionId) is not { } id) return;
            ShowOverview(false);
            ShowSession(id);
        };
    }

    /// <summary>The reframe session (if any) whose Claude Code thread this is.</summary>
    string? SessionOfThread(string claudeSessionId) =>
        state.Sessions.Values.FirstOrDefault(s => s.ClaudeSessionId == claudeSessionId && s.Lifecycle == "open")?.Id;

    void ShowOverview(bool show)
    {
        // The host's index (a capture sets its fixture's instead).
        if (show && fixture is null) overview.SetSource(services?.Overview);
        if (show)
        {
            disk.Visibility = Visibility.Collapsed;
            stages.Visibility = Visibility.Collapsed;
        }
        overview.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
        PanesChanged();
    }

    /// <summary>The Overview, Disk or Stages pane shown (one at a time): the layout hidden under it, its button lit.</summary>
    void PanesChanged()
    {
        if (overviewButton is not null) overviewButton.BorderBrush = overview.Visibility == Visibility.Visible ? B("accentBrush") : B("border-strongBrush");
        if (diskButton is not null) diskButton.BorderBrush = disk.Visibility == Visibility.Visible ? B("accentBrush") : B("border-strongBrush");
        if (stagesButton is not null) stagesButton.BorderBrush = stages.Visibility == Visibility.Visible ? B("accentBrush") : B("border-strongBrush");
        var covered = overview.Visibility == Visibility.Visible || disk.Visibility == Visibility.Visible || stages.Visibility == Visibility.Visible;
        // Hidden, not collapsed: the tiles keep their size. Shown again, they are fitted (a snapshot that came while
        // hidden kept its own size).
        if (overviewCovers is null || overviewCovers.Visibility == (covered ? Visibility.Hidden : Visibility.Visible)) return;
        overviewCovers.Visibility = covered ? Visibility.Hidden : Visibility.Visible;
        if (!covered) Relayout();
    }

    /// <summary>--diag-capture with tools/visual/fixtures/overview.json: the pane from the fixture's answers, complete
    /// ("overview"), while the first pass runs ("overview-indexing"), and the Quota use card variants. No host, no transcripts.</summary>
    async Task CaptureOverviewAsync(HwndSource popup, string dir, string fixtureFile)
    {
        var source = new FixtureOverviewSource(JsonNode.Parse(File.ReadAllText(fixtureFile))!["overview"]!.AsObject(), DateOnly.FromDateTime(DateTime.Now));
        overview.SetSource(source);
        ShowOverview(true);
        await overview.RefreshAsync();
        await overview.QuotaCard.SelectAsync("claude", QuotaRange.Hours24, QuotaGrouping.Thread);
        await DiagCapture.SettleAsync(Dispatcher, 500);
        DiagCapture.Save(popup, root, dir, "overview");
        DiagCapture.Save(popup, overview.QuotaCard, dir, "overview-quota-threads-24h");

        await overview.QuotaCard.SelectAsync("claude", QuotaRange.Days7, QuotaGrouping.Model);
        await DiagCapture.SettleAsync(Dispatcher, 500);
        DiagCapture.Save(popup, overview.QuotaCard, dir, "overview-quota-model-7d");

        source.UsageNoReading = true;
        await overview.QuotaCard.RefreshAsync();
        await overview.QuotaCard.SelectAsync("claude", QuotaRange.Hours24, QuotaGrouping.Thread);
        await DiagCapture.SettleAsync(Dispatcher, 500);
        DiagCapture.Save(popup, overview.QuotaCard, dir, "overview-quota-no-reading");

        source.UsageNoReading = false;
        source.Indexing = true;
        await overview.RefreshAsync();
        await overview.QuotaCard.RefreshAsync();
        await DiagCapture.SettleAsync(Dispatcher, 500);
        DiagCapture.Save(popup, root, dir, "overview-indexing");
    }
}
