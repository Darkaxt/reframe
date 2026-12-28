using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The thread's GitHub stage in its tile's header, the same over the terminal and the chat view: its state,
/// name and how many criteria are met ("3 of 8"); a click opens the detail. It reads only the thread's own record
/// (reframe-host's update_stage writes it), looks for a change every few seconds while it can be seen, and is not there
/// for a thread without a stage.</summary>
public sealed class StageMark : Button
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    /// <summary>Below this header width ⚠ alone tells that no update came for days (its tooltip says it), so that the state's word,
    /// the count and a piece of the name have room. A blocked stage has both words.</summary>
    const double AgeFrom = 480, BlockedAgeFrom = 620;
    /// <summary>The piece of the name that always gets its place.</summary>
    const double ShortName = 40;

    readonly string file;
    readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromSeconds(3) };
    readonly TextBlock icon = Part(), word = Part(), name = Part(), count = Part();
    Popup? detail;
    /// <summary>The chat view is shown: it has the stage under its title, so the header does not repeat it.</summary>
    public Func<bool> InChat { get; set; } = () => false;
    /// <summary>The stage as last read, or null.</summary>
    public ThreadStage? Current => stage;
    DateTime written = DateTime.MinValue;
    ThreadStage? stage;
    string shown = "";
    string state = "", aged = "";
    bool wide = true;

    public StageMark(string file)
    {
        this.file = file;
        Style = S("IconButton");
        Width = double.NaN;
        VerticalAlignment = VerticalAlignment.Center;
        Visibility = Visibility.Collapsed;
        name.TextTrimming = TextTrimming.CharacterEllipsis;
        name.MaxWidth = 200;
        name.Foreground = B("mutedBrush");
        count.FontWeight = FontWeights.SemiBold;
        word.TextTrimming = TextTrimming.CharacterEllipsis;
        // The name comes last, so that it is the one cut where space is short.
        var parts = new DockPanel { Margin = new Thickness(6, 0, 0, 1) };
        foreach (var part in new[] { icon, count, word, name }) parts.Children.Add(part);
        DockPanel.SetDock(count, Dock.Right);
        Content = parts;
        timer.Tick += (_, _) => Look();
        Click += (_, _) => ToggleDetail();
        // Its own visibility says nothing: it is collapsed while the thread has no stage. The header's does.
        Loaded += (_, _) =>
        {
            Look();
            timer.Start();
        };
        Unloaded += (_, _) =>
        {
            timer.Stop();
            CloseDetail();
        };
    }

    static TextBlock Part() => new()
    {
        Style = S("Text12"), Foreground = B("textBrush"), Margin = new Thickness(0, 0, 5, 0), VerticalAlignment = VerticalAlignment.Center,
    };

    /// <summary>The header's width: the name gives way first, the count stays.</summary>
    public void FitTo(double header)
    {
        wide = header >= (stage?.Phase == StagePhase.Blocked ? BlockedAgeFrom : AgeFrom);
        name.MaxWidth = Math.Clamp(header * 0.18, ShortName, 220);
        ShowParts();
    }

    /// <summary>The width that shows its state, its count and a piece of its name.</summary>
    public double Needs()
    {
        Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
        return DesiredSize.Width - Math.Max(0, name.DesiredSize.Width - name.Margin.Right - ShortName);
    }

    /// <summary>Reads the record when it changed. Nothing while the tile or its window cannot be seen.</summary>
    void Look()
    {
        if (Parent is not UIElement { IsVisible: true } || Window.GetWindow(this) is not { } window || window.WindowState == System.Windows.WindowState.Minimized) return;
        var at = File.GetLastWriteTimeUtc(file); // 1601 without a file
        if (at != written)
        {
            written = at;
            Show(StageBoard.ReadThread(file));
        }
        else if (stage is not null) Show(stage); // the age and the 3-day mark move on by themselves
    }

    /// <summary>Shows a stage (null: none).</summary>
    public void Show(ThreadStage? next)
    {
        var now = DateTimeOffset.UtcNow;
        var stale = next?.Stale(now);
        var changed = !ReferenceEquals(stage, next);
        stage = next;
        if (next is null)
        {
            shown = "";
            Visibility = Visibility.Collapsed;
            CloseDetail();
            return;
        }
        var line = string.Join(", ", new[]
        {
            $"Stage #{next.Number} {next.Title}", next.Word.ToLowerInvariant(), next.Count is { } c ? c + " criteria met" : null, stale,
        }.OfType<string>());
        Place();
        if (!changed && line == shown) return;
        shown = line;
        icon.Text = stale is null ? next.Icon : "⚠";
        state = next.Word;
        aged = stale is null ? next.Word : next.Phase == StagePhase.Blocked ? $"{next.Word} · {stale}" : stale;
        name.Text = next.Title;
        count.Text = next.Count ?? "";
        ToolTip = line;
        AutomationProperties.SetName(this, line);
        ShowParts();
        if (detail is { IsOpen: true }) ((ScrollViewer)((Border)detail.Child).Child).Content = Detail(next, now);
    }

    /// <summary>Shown while there is a stage and the chat view does not show it.</summary>
    public void Place() => Visibility = stage is null || (InChat() && ChatView.ShowsProgress(stage)) ? Visibility.Collapsed : Visibility.Visible;

    void ShowParts()
    {
        word.Text = wide ? aged : state;
        count.Visibility = count.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    void ToggleDetail()
    {
        if (detail is { IsOpen: true })
        {
            CloseDetail();
            return;
        }
        if (stage is not null) detail = OpenDetail(this, stage);
    }

    /// <summary>Opens a stage's detail below <paramref name="target"/>; it closes at a click elsewhere or Escape.</summary>
    public static Popup OpenDetail(UIElement target, ThreadStage stage)
    {
        // Its texts can be long: all of it scrolls, in a popup that fits on the screen.
        var scroll = new ScrollViewer
        {
            Content = Detail(stage, DateTimeOffset.UtcNow), VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Focusable = true, Padding = new Thickness(0, 0, 8, 0),
            MaxHeight = Math.Clamp(SystemParameters.WorkArea.Height - 160, 200, 620),
        };
        AutomationProperties.SetName(scroll, "Stage detail");
        var frame = new Border
        {
            Background = B("surfaceBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8),
            Padding = new Thickness(16, 14, 16, 14), Width = 480, Child = scroll,
        };
        TextElement.SetForeground(frame, B("textBrush"));
        var popup = new Popup
        {
            PlacementTarget = target, Placement = PlacementMode.Bottom, VerticalOffset = 4, StaysOpen = false, AllowsTransparency = true, Child = frame,
        };
        frame.KeyDown += (_, e) =>
        {
            if (e.Key != Key.Escape) return;
            e.Handled = true;
            popup.IsOpen = false;
            target.Focus();
        };
        popup.Opened += (_, _) => frame.MoveFocus(new TraversalRequest(FocusNavigationDirection.First));
        popup.IsOpen = true;
        return popup;
    }

    void CloseDetail()
    {
        if (detail is { } open) open.IsOpen = false;
        detail = null;
    }

    /// <summary>The detail of a stage, as its popup shows it.</summary>
    public static FrameworkElement Detail(ThreadStage stage, DateTimeOffset now)
    {
        var body = new StackPanel();
        body.Children.Add(new TextBlock
        {
            Text = $"#{stage.Number} {stage.Title}", FontSize = 14, FontWeight = FontWeights.SemiBold, TextWrapping = TextWrapping.Wrap,
        });
        var state = new WrapPanel { Margin = new Thickness(0, 6, 0, 0) };
        void State(string text, string brush, FontWeight weight) => state.Children.Add(new TextBlock
        {
            Text = text, FontSize = 12, Foreground = B(brush), FontWeight = weight, Margin = new Thickness(0, 0, 14, 0),
        });
        State($"{stage.Icon} {stage.Word}", "textBrush", FontWeights.SemiBold);
        State(stage.Count is { } count ? count + " met" : "No criteria in the issue", "mutedBrush", FontWeights.Normal);
        if (stage.Updated is { } at) State("Updated " + StageBoard.FormatAge(at, now), "mutedBrush", FontWeights.Normal);
        if (stage.Stale(now) is { } stale) State("⚠ " + stale, "warnBrush", FontWeights.Bold);
        body.Children.Add(state);

        void Line(string label, string? text)
        {
            if (string.IsNullOrWhiteSpace(text)) return;
            var line = new TextBlock { FontSize = 12, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 6, 0, 0) };
            line.Inlines.Add(new Run(label + ": ") { Foreground = B("mutedBrush"), FontWeight = FontWeights.SemiBold });
            line.Inlines.Add(new Run(text));
            body.Children.Add(line);
        }
        Line("Next", stage.Next);
        Line("Waiting for", stage.WaitingFor);
        Line("Done", stage.Done);
        Line("CI", stage.Ci);

        if (stage.Criteria.Count > 0)
        {
            var list = new StackPanel { Margin = new Thickness(0, 12, 0, 0) };
            AutomationProperties.SetName(list, "Criteria");
            foreach (var criterion in stage.Criteria)
            {
                var row = new DockPanel { Margin = new Thickness(0, 0, 0, 6) };
                var mark = new TextBlock
                {
                    Text = criterion.Met ? "✓ Met" : "○ Open", Width = 56, FontSize = 12, Foreground = B(criterion.Met ? "mutedBrush" : "textBrush"),
                    FontWeight = criterion.Met ? FontWeights.Normal : FontWeights.SemiBold,
                };
                DockPanel.SetDock(mark, Dock.Left);
                row.Children.Add(mark);
                row.Children.Add(new TextBlock
                {
                    Text = criterion.Text, FontSize = 12, TextWrapping = TextWrapping.Wrap, Foreground = B(criterion.Met ? "mutedBrush" : "textBrush"),
                });
                list.Children.Add(row);
            }
            body.Children.Add(list);
        }

        if (StageBoard.IsGitHubUrl(stage.Url))
        {
            var open = new Button
            {
                Style = S("ToolbarButton"), Content = new TextBlock { Text = "Open the issue on GitHub", Style = S("Text12") },
                Padding = new Thickness(10, 4, 10, 4), Margin = new Thickness(0, 12, 0, 0), HorizontalAlignment = HorizontalAlignment.Left,
            };
            open.Click += (_, _) => StagesPane.OpenGitHubUrl(stage.Url);
            body.Children.Add(open);
        }
        return body;
    }
}
