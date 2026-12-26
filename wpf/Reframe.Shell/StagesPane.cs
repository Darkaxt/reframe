using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// The Stages pane (R9), beside the Disk pane: per tracked repository, shows active stages (title, milestone, next
/// action, owner thread, update age, stale warning), blocked stages, count of not-started stages, and up to 5 open
/// bugs. Reads GitHub through <see cref="StageBoard"/> only while visible and at most once every 5 minutes.
/// </summary>
public sealed class StagesPane : Border
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    static readonly TimeSpan HeaderTick = TimeSpan.FromSeconds(15);

    readonly StackPanel body = new() { MaxWidth = 980, Margin = new Thickness(24, 20, 24, 24) };
    readonly ScrollViewer scroll;
    readonly DispatcherTimer timer = new() { Interval = HeaderTick };
    readonly Dictionary<string, StageRepoSnapshot> snapshots = new(StringComparer.OrdinalIgnoreCase);
    readonly List<(TextBlock Text, StageRepoSnapshot Snap)> errorLines = [];
    IReadOnlyList<string> trackedRepos = [];
    DateTimeOffset? lastAttemptAt;
    bool loading, fixtureMode;
    CancellationTokenSource? readCts;
    Button? refreshButton;
    TextBlock? statusText;

    /// <summary>Where <c>stages/*.json</c> records live (read-only).</summary>
    public Func<string>? StagesDir { get; set; }
    /// <summary>Display name of a thread id, or null if the thread no longer exists.</summary>
    public Func<string, string?> ThreadName { get; set; } = _ => null;
    /// <summary>Whether a thread is open in this shell and can be shown.</summary>
    public Func<string, bool> CanShow { get; set; } = _ => false;
    /// <summary>Clock override for tests.</summary>
    public Func<DateTimeOffset> Now { get; set; } = () => DateTimeOffset.Now;
    /// <summary>Optional repository reader override for tests.</summary>
    public Func<string, IReadOnlyDictionary<string, string>, CancellationToken, Task<StageRepoResult>>? FetchRepo { get; set; }
    /// <summary>Opens a validated https://github.com/ URL in the browser.</summary>
    public Action<string> OpenUrl { get; set; } = OpenGitHubUrl;

    public event Action<string>? ThreadShown;

    public FrameworkElement Page => body;

    public StagesPane()
    {
        Background = B("bgBrush");
        // Focusable (not a tab stop) so refresh can hand focus here when the Refresh button is disabled.
        scroll = new ScrollViewer
        {
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Content = body,
            Focusable = true,
            IsTabStop = false,
            FocusVisualStyle = null,
        };
        Child = scroll;
        AutomationProperties.SetName(this, "Stages");
        timer.Tick += async (_, _) => await OnTickAsync();
        IsVisibleChanged += async (_, _) =>
        {
            if (fixtureMode) return;
            if (IsVisible)
            {
                timer.Start();
                UpdateHeader();
                if (StageBoard.CanRefresh(lastAttemptAt, Now())) await RefreshAsync();
            }
            else
            {
                timer.Stop();
            }
        };
        Unloaded += (_, _) => StopTimers();
        Render();
    }

    /// <summary>Loads synthetic data for diagnostic visual capture without calling GitHub.</summary>
    public void SetFixtureData(IReadOnlyList<StageRepoSnapshot> data, DateTimeOffset attemptAt, DateTimeOffset now)
    {
        StopTimers();
        fixtureMode = true;
        Now = () => now;
        trackedRepos = data.Select(s => s.Repo).ToList();
        snapshots.Clear();
        foreach (var snap in data) snapshots[snap.Repo] = snap;
        lastAttemptAt = attemptAt;
        loading = false;
        Render();
    }

    public void StopTimers()
    {
        timer.Stop();
        readCts?.Cancel();
        readCts?.Dispose();
        readCts = null;
    }

    async Task OnTickAsync()
    {
        if (!IsVisible || fixtureMode)
        {
            timer.Stop();
            return;
        }
        UpdateHeader();
        if (!loading && StageBoard.CanRefresh(lastAttemptAt, Now())) await RefreshAsync();
    }

    public async Task RefreshAsync()
    {
        if (loading || fixtureMode || StagesDir is null) return;
        if (!StageBoard.CanRefresh(lastAttemptAt, Now()))
        {
            UpdateHeader();
            return;
        }
        loading = true;
        UpdateHeader();
        readCts?.Cancel();
        readCts?.Dispose();
        var cts = new CancellationTokenSource();
        readCts = cts;
        try
        {
            var dir = StagesDir();
            var records = await Task.Run(() => StageBoard.ScanRecords(dir), cts.Token);
            var previous = new Dictionary<string, StageRepoSnapshot>(snapshots, StringComparer.OrdinalIgnoreCase);
            var readAt = Now();
            var updated = await StageBoard.ReadAllAsync(records.Repositories, records.Owners, previous, FetchRepo, readAt, cts.Token);
            trackedRepos = records.Repositories;
            snapshots.Clear();
            foreach (var snap in updated) snapshots[snap.Repo] = snap;
            lastAttemptAt = readAt;
        }
        catch (OperationCanceledException)
        {
            // Window closed or pane torn down during read.
        }
        catch (Exception e)
        {
            // Never escape into the WPF dispatcher from an async event handler.
            Trace.WriteLine($"stages: refresh failed: {e.Message}");
        }
        finally
        {
            loading = false;
            Render();
        }
    }

    bool AllFailed => trackedRepos.Count > 0 && trackedRepos.All(r => snapshots.TryGetValue(r, out var s) && s.Error is not null);

    void UpdateHeader()
    {
        var now = Now();
        if (statusText is not null) statusText.Text = StageBoard.HeaderStatus(loading, lastAttemptAt, AllFailed, now);
        foreach (var (text, snap) in errorLines) text.Text = StageBoard.RepoErrorLine(snap, now);
        if (refreshButton is null) return;
        var canRefresh = !loading && StageBoard.CanRefresh(lastAttemptAt, now);
        refreshButton.IsEnabled = canRefresh;
        refreshButton.ToolTip = RefreshTooltip(now, canRefresh);
    }

    string RefreshTooltip(DateTimeOffset now, bool canRefresh)
    {
        if (loading) return "Reading stages from GitHub";
        if (canRefresh || StageBoard.NextRefreshAt(lastAttemptAt) is not { } next) return "Read stages from GitHub";
        var remaining = Math.Max(1, (int)Math.Ceiling((next - now).TotalMinutes));
        return $"Refresh available at {next.ToLocalTime():HH:mm} (in {remaining} min)";
    }

    void Render()
    {
        var hadFocus = IsKeyboardFocusWithin;
        body.Children.Clear();
        errorLines.Clear();
        var now = Now();
        body.Children.Add(Header(now));

        if (trackedRepos.Count == 0)
        {
            if (lastAttemptAt is not null)
            {
                var empty = OverviewPane.Muted("A stage appears here once a thread names it with update_stage.", 13);
                empty.TextWrapping = TextWrapping.Wrap;
                body.Children.Add(empty);
            }
        }
        else
        {
            foreach (var repo in trackedRepos)
            {
                if (snapshots.TryGetValue(repo, out var snap)) body.Children.Add(RepoSection(snap, now));
            }
        }

        if (hadFocus)
        {
            if (refreshButton is { IsEnabled: true }) refreshButton.Focus();
            else scroll.Focus();
        }
    }

    FrameworkElement Header(DateTimeOffset now)
    {
        var head = new DockPanel { Margin = new Thickness(0, 0, 0, 16), LastChildFill = true };
        var title = new TextBlock { Text = "Stages", FontSize = 18, FontWeight = FontWeights.Bold, Margin = new Thickness(0, 0, 16, 0) };
        DockPanel.SetDock(title, Dock.Left);
        head.Children.Add(title);

        var canRefresh = !loading && StageBoard.CanRefresh(lastAttemptAt, now);
        var refresh = new Button
        {
            Style = S("ToolbarButton"),
            Content = new TextBlock { Text = "Refresh", Style = S("Text12") },
            Padding = new Thickness(10, 3, 10, 3),
            IsEnabled = canRefresh,
            ToolTip = RefreshTooltip(now, canRefresh),
        };
        ToolTipService.SetShowOnDisabled(refresh, true);
        AutomationProperties.SetName(refresh, "Refresh stages");
        refresh.Click += async (_, _) => await RefreshAsync();
        DockPanel.SetDock(refresh, Dock.Right);
        head.Children.Add(refresh);
        refreshButton = refresh;

        var status = new TextBlock
        {
            VerticalAlignment = VerticalAlignment.Bottom,
            TextTrimming = TextTrimming.CharacterEllipsis,
            Foreground = B("mutedBrush"),
            Text = StageBoard.HeaderStatus(loading, lastAttemptAt, AllFailed, now),
        };
        head.Children.Add(status);
        statusText = status;
        return head;
    }

    FrameworkElement RepoSection(StageRepoSnapshot snap, DateTimeOffset now)
    {
        var section = new StackPanel { Margin = new Thickness(0, 0, 0, 20) };
        section.Children.Add(RepoHeader(snap));

        if (snap.Error is not null)
        {
            var line = StageBoard.RepoErrorLine(snap, now);
            var errText = new TextBlock
            {
                Text = line,
                FontSize = 12,
                Foreground = B("dangerBrush"),
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 0, 0, 8),
            };
            AutomationProperties.SetName(errText, "Error: " + line);
            errorLines.Add((errText, snap));
            section.Children.Add(errText);
        }

        if (snap.Data is not { } data) return section;

        foreach (var stage in data.Active) section.Children.Add(ActiveStageCard(stage, now));

        if (data.Blocked.Count > 0)
        {
            var blockedLabel = OverviewPane.Muted("Blocked", 11);
            blockedLabel.FontWeight = FontWeights.SemiBold;
            blockedLabel.Margin = new Thickness(0, 4, 0, 6);
            section.Children.Add(blockedLabel);
            foreach (var stage in data.Blocked) section.Children.Add(BlockedStageCard(stage));
        }

        if (data.NotStartedCount > 0)
        {
            var more = OverviewPane.Muted($"{data.NotStartedCount} more not started", 12);
            more.Margin = new Thickness(0, 2, 0, 8);
            section.Children.Add(more);
        }

        if (data.Active.Count == 0 && data.Blocked.Count == 0 && data.NotStartedCount == 0)
        {
            var none = OverviewPane.Muted("No open stage issues.", 12);
            none.Margin = new Thickness(0, 0, 0, 8);
            section.Children.Add(none);
        }

        if (data.Bugs.Count > 0)
        {
            var bugsLabel = OverviewPane.Muted("Open bugs", 11);
            bugsLabel.FontWeight = FontWeights.SemiBold;
            bugsLabel.Margin = new Thickness(0, 4, 0, 4);
            section.Children.Add(bugsLabel);
            foreach (var bug in data.Bugs) section.Children.Add(BugRow(bug));
        }

        return section;
    }

    FrameworkElement RepoHeader(StageRepoSnapshot snap)
    {
        var row = new DockPanel { Margin = new Thickness(0, 0, 0, 10) };
        if (snap.Data is { } data && StageBoard.OpenBugsUrl(data.NameWithOwner) is { } bugsUrl)
        {
            var countText = data.OpenBugCount == 1 ? "1 open bug" : $"{data.OpenBugCount} open bugs";
            var bugsButton = new Button
            {
                Style = S("ToolbarButton"),
                Content = new TextBlock { Text = countText, Style = S("Text12") },
                Padding = new Thickness(8, 2, 8, 2),
                Margin = new Thickness(12, 0, 0, 0),
                ToolTip = $"Open {data.NameWithOwner} bugs on GitHub",
            };
            AutomationProperties.SetName(bugsButton, $"{data.NameWithOwner}: {countText}");
            bugsButton.Click += (_, _) => OpenUrl(bugsUrl);
            DockPanel.SetDock(bugsButton, Dock.Right);
            row.Children.Add(bugsButton);
        }
        var heading = new TextBlock
        {
            Text = snap.DisplayName,
            FontSize = 14,
            FontWeight = FontWeights.SemiBold,
            VerticalAlignment = VerticalAlignment.Center,
            TextTrimming = TextTrimming.CharacterEllipsis,
        };
        row.Children.Add(heading);
        return row;
    }

    FrameworkElement ActiveStageCard(StageItem stage, DateTimeOffset now)
    {
        var content = new StackPanel();
        var top = new DockPanel();
        if (stage.Milestone is { } ms)
        {
            var badge = OverviewPane.Muted(ms, 12);
            badge.Margin = new Thickness(12, 0, 0, 0);
            badge.VerticalAlignment = VerticalAlignment.Center;
            DockPanel.SetDock(badge, Dock.Right);
            top.Children.Add(badge);
        }
        top.Children.Add(new TextBlock
        {
            Text = $"#{stage.Number} {stage.Title}",
            FontSize = 13,
            FontWeight = FontWeights.SemiBold,
            Foreground = B("textBrush"),
            TextWrapping = TextWrapping.Wrap,
        });
        content.Children.Add(top);

        if (stage.Next is { } next)
        {
            var nextLine = new TextBlock { FontSize = 12, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 6, 0, 0) };
            nextLine.Inlines.Add(new Run("Next: ") { Foreground = B("mutedBrush"), FontWeight = FontWeights.SemiBold });
            nextLine.Inlines.Add(new Run(next) { Foreground = B("textBrush") });
            content.Children.Add(nextLine);
        }

        var meta = new WrapPanel { Margin = new Thickness(0, 8, 0, 0), VerticalAlignment = VerticalAlignment.Center };
        meta.Children.Add(OwnerElement(stage.OwnerThreadId));

        if (stage.LastUpdated > DateTimeOffset.MinValue)
        {
            var updated = OverviewPane.Muted("Updated " + StageBoard.FormatAge(stage.LastUpdated, now), 12);
            updated.VerticalAlignment = VerticalAlignment.Center;
            updated.Margin = new Thickness(12, 0, 0, 0);
            meta.Children.Add(updated);

            if (StageBoard.IsStale(stage.LastUpdated, now))
            {
                var stale = new TextBlock
                {
                    Text = "⚠ " + StageBoard.FormatStale(stage.LastUpdated, now),
                    FontSize = 12,
                    FontWeight = FontWeights.Bold,
                    Foreground = B("warnBrush"),
                    VerticalAlignment = VerticalAlignment.Center,
                    Margin = new Thickness(12, 0, 0, 0),
                };
                meta.Children.Add(stale);
            }
        }
        content.Children.Add(meta);

        var canOpen = StageBoard.IsGitHubUrl(stage.Url);
        var card = new Button
        {
            Content = content,
            Margin = new Thickness(0, 0, 0, 8),
            Padding = new Thickness(12, 10, 12, 10),
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            Template = OverviewPane.CardTemplate(),
            Cursor = canOpen ? Cursors.Hand : null,
            ToolTip = canOpen ? "Open issue on GitHub" : null,
        };
        var staleNote = stage.LastUpdated > DateTimeOffset.MinValue && StageBoard.IsStale(stage.LastUpdated, now)
            ? ", " + StageBoard.FormatStale(stage.LastUpdated, now) : "";
        AutomationProperties.SetName(card, $"Active stage #{stage.Number} {stage.Title}{staleNote}");
        card.Click += (_, _) =>
        {
            if (canOpen) OpenUrl(stage.Url);
        };
        return card;
    }

    FrameworkElement OwnerElement(string? ownerThreadId)
    {
        if (ownerThreadId is { Length: > 0 } id && ThreadName(id) is { Length: > 0 } name)
        {
            var canShow = CanShow(id);
            var btn = new Button
            {
                Style = S("ToolbarButton"),
                Content = new TextBlock { Text = name, Style = S("Text12") },
                Padding = new Thickness(8, 2, 8, 2),
                IsEnabled = canShow,
                ToolTip = canShow ? "Show thread" : "Thread is not open in this shell",
            };
            ToolTipService.SetShowOnDisabled(btn, true);
            AutomationProperties.SetName(btn, $"Show owner thread {name}");
            btn.Click += (_, e) =>
            {
                // Keep the parent stage card from also opening the GitHub issue.
                e.Handled = true;
                ThreadShown?.Invoke(id);
            };
            return btn;
        }
        var none = OverviewPane.Muted("no thread owns it", 12);
        none.VerticalAlignment = VerticalAlignment.Center;
        return none;
    }

    FrameworkElement BlockedStageCard(StageItem stage)
    {
        var content = new StackPanel();
        content.Children.Add(new TextBlock
        {
            Text = $"■ #{stage.Number} {stage.Title}",
            FontSize = 13,
            FontWeight = FontWeights.SemiBold,
            Foreground = B("textBrush"),
            TextWrapping = TextWrapping.Wrap,
        });
        var waitingText = stage.WaitingFor is { Length: > 0 } w ? "Waiting for " + w : "Blocked";
        var waiting = new TextBlock
        {
            Text = waitingText,
            FontSize = 12,
            Foreground = B("mutedBrush"),
            TextWrapping = TextWrapping.Wrap,
            Margin = new Thickness(0, 4, 0, 0),
        };
        content.Children.Add(waiting);

        var canOpen = StageBoard.IsGitHubUrl(stage.Url);
        var card = new Button
        {
            Content = content,
            Margin = new Thickness(0, 0, 0, 6),
            Padding = new Thickness(12, 8, 12, 8),
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            Template = OverviewPane.CardTemplate(),
            Cursor = canOpen ? Cursors.Hand : null,
            ToolTip = canOpen ? "Open issue on GitHub" : null,
        };
        AutomationProperties.SetName(card, $"Blocked stage #{stage.Number} {stage.Title}, {waitingText}");
        card.Click += (_, _) =>
        {
            if (canOpen) OpenUrl(stage.Url);
        };
        return card;
    }

    FrameworkElement BugRow(StageBug bug)
    {
        var canOpen = StageBoard.IsGitHubUrl(bug.Url);
        var text = new TextBlock
        {
            Text = $"#{bug.Number} {bug.Title}",
            Style = S("Text12"),
            Foreground = B("textBrush"),
            TextTrimming = TextTrimming.CharacterEllipsis,
        };
        var row = new Button
        {
            Content = text,
            Margin = new Thickness(0, 0, 0, 4),
            Padding = new Thickness(10, 5, 10, 5),
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            Template = OverviewPane.CardTemplate(),
            Cursor = canOpen ? Cursors.Hand : null,
            ToolTip = canOpen ? "Open bug on GitHub" : null,
        };
        AutomationProperties.SetName(row, $"Bug #{bug.Number} {bug.Title}");
        row.Click += (_, _) =>
        {
            if (canOpen) OpenUrl(bug.Url);
        };
        return row;
    }

    static void OpenGitHubUrl(string url)
    {
        if (!StageBoard.IsGitHubUrl(url)) return;
        try
        {
            Process.Start(new ProcessStartInfo(url) { UseShellExecute = true })?.Dispose();
        }
        catch (Exception e)
        {
            Trace.WriteLine($"stages: could not open {url}: {e.Message}");
        }
    }
}
