using System.Globalization;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Shapes;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// The Overview's "Quota use" card (docs/quota-usage-spec.md, U11-U16).
/// Fetches <c>overview.usage</c> on its own so the rest of the Overview never waits for it,
/// and keeps the chosen provider, range and grouping while the page is redrawn.
/// </summary>
public sealed class QuotaUseCard : ContentControl
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);

    const double CellW = 14, CellH = 14, Gap = 3, Step = CellW + Gap, RowH = 22, HeaderH = 32;
    static readonly TimeSpan WhileFilling = TimeSpan.FromSeconds(30);

    readonly DispatcherTimer timer = new() { Interval = WhileFilling };
    IOverviewSource? source;
    string provider = "claude";
    QuotaRange range = QuotaRange.Hours24;
    QuotaGrouping grouping = QuotaGrouping.Thread;
    QuotaUsageData? data;
    string? error;
    bool unsupported;
    bool loading;

    public Func<string, bool> CanOpen { get; set; } = _ => false;
    public event Action<OverviewThread>? ThreadOpened;

    public string Provider => provider;
    public QuotaRange Range => range;
    public QuotaGrouping Grouping => grouping;

    public QuotaUseCard()
    {
        Margin = new Thickness(0, 0, 0, 16);
        AutomationProperties.SetName(this, "Quota use");
        timer.Tick += async (_, _) => await RefreshAsync();
        IsVisibleChanged += (_, _) => UpdateTimer();
        Render();
    }

    public void SetSource(IOverviewSource? overview) => source = overview;

    public async Task SelectAsync(string? providerId = null, QuotaRange? newRange = null, QuotaGrouping? newGrouping = null)
    {
        var needFetch = newRange is { } r && QuotaUse.RequestHours(r) != QuotaUse.RequestHours(range);
        if (providerId is not null) provider = providerId;
        if (newRange is { } nr) range = nr;
        if (newGrouping is { } ng) grouping = ng;
        if (needFetch || data is null) await RefreshAsync();
        else Render();
    }

    public async Task RefreshAsync()
    {
        if (loading) return;
        loading = true;
        try
        {
            if (source is null)
            {
                error = "Quota usage needs the Rust terminal host.";
                unsupported = false;
                return;
            }
            var raw = await source.CallAsync("usage", new JsonObject { ["hours"] = QuotaUse.RequestHours(range) });
            data = QuotaUsageData.Parse(raw);
            error = null;
            unsupported = false;
        }
        catch (HostServiceException e) when (string.Equals(e.Code, "unknown-method", StringComparison.OrdinalIgnoreCase))
        {
            unsupported = true;
            error = null;
        }
        catch (HostServiceException e)
        {
            unsupported = false;
            error = $"Could not load quota usage: {e.Message}";
        }
        finally
        {
            loading = false;
            Render();
            UpdateTimer();
        }
    }

    void UpdateTimer()
    {
        if (IsVisible && data is { Filling: true } && error is null && !unsupported) timer.Start();
        else timer.Stop();
    }

    void Render()
    {
        var stack = new StackPanel();
        stack.Children.Add(BuildHeader());

        if (unsupported)
        {
            stack.Children.Add(OverviewPane.Muted("Update the Reframe host to view quota usage."));
            Content = OverviewPane.Card(stack);
            return;
        }
        if (error is not null)
        {
            stack.Children.Add(new TextBlock { Text = error, FontSize = 12, Foreground = B("dangerBrush"), TextWrapping = TextWrapping.Wrap });
            Content = OverviewPane.Card(stack);
            return;
        }
        if (data is null)
        {
            stack.Children.Add(OverviewPane.Muted("Loading quota usage…"));
            Content = OverviewPane.Card(stack);
            return;
        }

        var table = QuotaUse.BuildTable(data, provider, range, grouping);
        if (table.EmptyMessage is not null)
        {
            stack.Children.Add(OverviewPane.Muted(table.EmptyMessage));
        }
        else
        {
            stack.Children.Add(BuildGrid(table));
        }
        stack.Children.Add(BuildFooter(table));
        Content = OverviewPane.Card(stack);
    }

    FrameworkElement BuildHeader()
    {
        var top = new DockPanel { Margin = new Thickness(0, 0, 0, 12) };
        var groupSwitch = OverviewPane.Segmented("Group by",
            [(QuotaGrouping.Thread, "By thread"), (QuotaGrouping.Model, "By model")],
            grouping, g => { grouping = g; Render(); });
        DockPanel.SetDock(groupSwitch, Dock.Right);
        top.Children.Add(groupSwitch);

        var rangeSwitch = OverviewPane.Segmented("Range",
            [(QuotaRange.Hours24, "24 hours"), (QuotaRange.Days7, "7 days"), (QuotaRange.WeekWindow, "This week")],
            range, async r => await SelectAsync(newRange: r));
        rangeSwitch.Margin = new Thickness(0, 0, 10, 0);
        DockPanel.SetDock(rangeSwitch, Dock.Right);
        top.Children.Add(rangeSwitch);

        var provSwitch = OverviewPane.Segmented("Provider",
            QuotaUse.Providers, provider, p => { provider = p; Render(); });
        provSwitch.Margin = new Thickness(0, 0, 10, 0);
        DockPanel.SetDock(provSwitch, Dock.Right);
        top.Children.Add(provSwitch);

        var titlePanel = new StackPanel { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center };
        var heading = OverviewPane.Heading("Quota use");
        heading.Margin = new Thickness(0);
        titlePanel.Children.Add(heading);
        if (data is { Filling: true })
        {
            var badge = OverviewPane.Muted("Reading…", 11);
            badge.Margin = new Thickness(8, 2, 0, 0);
            badge.VerticalAlignment = VerticalAlignment.Center;
            titlePanel.Children.Add(badge);
        }
        top.Children.Add(titlePanel);
        return top;
    }

    FrameworkElement BuildGrid(QuotaTable table)
    {
        var grid = new Grid();
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(190) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(112) });

        var leftCol = new StackPanel();
        leftCol.Children.Add(new Border { Height = HeaderH });
        foreach (var row in table.Rows) leftCol.Children.Add(BuildRowLabel(row));
        grid.Children.Add(leftCol);

        var centerStack = new StackPanel();
        centerStack.Children.Add(new QuotaHourHeader(table.Columns, Step, HeaderH));
        foreach (var row in table.Rows)
            centerStack.Children.Add(new QuotaHeatRow(table, row, CellW, CellH, Gap, RowH));

        var scroller = new ScrollViewer
        {
            HorizontalScrollBarVisibility = ScrollBarVisibility.Auto,
            VerticalScrollBarVisibility = ScrollBarVisibility.Disabled,
            Content = centerStack,
            Focusable = false,
            Margin = new Thickness(6, 0, 6, 0),
        };
        if (table.Columns.Count > 24)
            scroller.Loaded += (_, _) => scroller.ScrollToRightEnd();
        Grid.SetColumn(scroller, 1);
        grid.Children.Add(scroller);

        var rightCol = new StackPanel();
        rightCol.Children.Add(BuildRightHeader(table.HasReading));
        foreach (var row in table.Rows) rightCol.Children.Add(BuildRowShares(row));
        Grid.SetColumn(rightCol, 2);
        grid.Children.Add(rightCol);

        return grid;
    }

    FrameworkElement BuildRowLabel(QuotaRow row)
    {
        var host = new DockPanel { Height = RowH, LastChildFill = true };
        var canOpen = grouping == QuotaGrouping.Thread && !row.IsAll && !row.IsOther && !row.Gone
            && row.SessionId is { Length: > 0 } sid && CanOpen(sid);

        if (row.Gone)
        {
            var tag = OverviewPane.Muted("deleted", 10);
            tag.Margin = new Thickness(6, 0, 0, 0);
            tag.VerticalAlignment = VerticalAlignment.Center;
            DockPanel.SetDock(tag, Dock.Right);
            host.Children.Add(tag);
        }

        var label = new TextBlock
        {
            Text = row.Name,
            FontSize = 12,
            FontWeight = row.IsAll ? FontWeights.SemiBold : FontWeights.Normal,
            Foreground = row.Gone ? B("mutedBrush") : B("textBrush"),
            TextTrimming = TextTrimming.CharacterEllipsis,
            VerticalAlignment = VerticalAlignment.Center,
            ToolTip = row.Gone ? $"{row.Name} (deleted)" : row.Name,
        };

        if (canOpen)
        {
            var btn = new Button
            {
                Content = label,
                Background = Brushes.Transparent,
                BorderThickness = new Thickness(0),
                Padding = new Thickness(0),
                HorizontalContentAlignment = HorizontalAlignment.Left,
                VerticalContentAlignment = VerticalAlignment.Center,
                Cursor = Cursors.Hand,
                ToolTip = $"{row.Name}\nClick to show its session",
            };
            AutomationProperties.SetName(btn, row.Name);
            btn.Click += (_, _) => ThreadOpened?.Invoke(new OverviewThread(row.SessionId!, provider, row.Name, null, 0, 0, 0, null, false));
            host.Children.Add(btn);
        }
        else
        {
            host.Children.Add(label);
        }
        return host;
    }

    static FrameworkElement BuildRightHeader(bool hasReading)
    {
        var g = new Grid { Height = HeaderH };
        g.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(60) });
        g.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(52) });
        var q = OverviewPane.Muted(hasReading ? "Quota" : "Tokens", 11);
        q.TextAlignment = TextAlignment.Right;
        q.VerticalAlignment = VerticalAlignment.Bottom;
        q.Margin = new Thickness(0, 0, 0, 4);
        g.Children.Add(q);
        var s = OverviewPane.Muted("Share", 11);
        s.TextAlignment = TextAlignment.Right;
        s.VerticalAlignment = VerticalAlignment.Bottom;
        s.Margin = new Thickness(0, 0, 0, 4);
        Grid.SetColumn(s, 1);
        g.Children.Add(s);
        return g;
    }

    static FrameworkElement BuildRowShares(QuotaRow row)
    {
        var g = new Grid { Height = RowH };
        g.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(60) });
        g.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(52) });
        var q = new TextBlock
        {
            Text = row.QuotaLabel,
            FontSize = 11,
            FontWeight = row.IsAll ? FontWeights.SemiBold : FontWeights.Normal,
            Foreground = B("textBrush"),
            TextAlignment = TextAlignment.Right,
            VerticalAlignment = VerticalAlignment.Center,
        };
        g.Children.Add(q);
        var s = new TextBlock
        {
            Text = row.ShareLabel,
            FontSize = 11,
            Foreground = B("mutedBrush"),
            TextAlignment = TextAlignment.Right,
            VerticalAlignment = VerticalAlignment.Center,
        };
        Grid.SetColumn(s, 1);
        g.Children.Add(s);
        return g;
    }

    static FrameworkElement BuildFooter(QuotaTable table)
    {
        var foot = new DockPanel { Margin = new Thickness(0, 10, 0, 0) };
        var legend = new StackPanel { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(12, 0, 0, 0) };
        legend.Children.Add(OverviewPane.Muted("Less", 11));
        foreach (var color in OverviewPane.Levels)
            legend.Children.Add(new Rectangle { Width = 11, Height = 11, RadiusX = 2, RadiusY = 2, Fill = new SolidColorBrush(color), Margin = new Thickness(3, 0, 0, 0) });
        legend.Children.Add(new TextBlock { Text = "More", FontSize = 11, Foreground = B("mutedBrush"), Margin = new Thickness(4, 0, 0, 0) });
        AutomationProperties.SetName(legend, "Less to more");
        DockPanel.SetDock(legend, Dock.Right);
        foot.Children.Add(legend);

        var note = OverviewPane.Muted(table.Note, 11);
        note.TextWrapping = TextWrapping.Wrap;
        note.VerticalAlignment = VerticalAlignment.Center;
        foot.Children.Add(note);
        return foot;
    }
}

/// <summary>Draws the hour axis, day-change labels and reset markers ("Reset" + line, U15) in one element.</summary>
sealed class QuotaHourHeader : FrameworkElement
{
    readonly IReadOnlyList<QuotaColumn> columns;
    readonly double step;

    public QuotaHourHeader(IReadOnlyList<QuotaColumn> columns, double step, double height)
    {
        this.columns = columns;
        this.step = step;
        Width = Math.Max(1, columns.Count * step);
        Height = height;
        HorizontalAlignment = HorizontalAlignment.Left;
    }

    protected override void OnRender(DrawingContext dc)
    {
        var dpi = VisualTreeHelper.GetDpi(this).PixelsPerDip;
        var typeface = new Typeface((FontFamily)Application.Current.FindResource("FontFamily.Ui"),
            FontStyles.Normal, FontWeights.Normal, FontStretches.Normal);
        var muted = (Brush)Application.Current.FindResource("mutedBrush");
        var text = (Brush)Application.Current.FindResource("textBrush");
        var resetPen = new Pen(text, 1.5);
        var hourStride = columns.Count > 48 ? 4 : 2;
        double lastDayX = -100;

        for (var i = 0; i < columns.Count; i++)
        {
            var col = columns[i];
            var x = i * step;
            if (col.HasReset)
            {
                dc.DrawLine(resetPen, new Point(x, 0), new Point(x, Height));
                var resetText = new FormattedText("Reset", CultureInfo.InvariantCulture, FlowDirection.LeftToRight,
                    typeface, 10, text, dpi);
                dc.DrawText(resetText, new Point(x + 3, 0));
                lastDayX = x + resetText.Width + 6;
            }
            else if (col.DayLabel is { } day && x - lastDayX >= 44)
            {
                var dayText = new FormattedText(day, CultureInfo.InvariantCulture, FlowDirection.LeftToRight,
                    typeface, 10, muted, dpi);
                dc.DrawText(dayText, new Point(x, 0));
                lastDayX = x + dayText.Width + 6;
            }

            if (i % hourStride == 0 || col.DayLabel is not null)
            {
                var hourText = new FormattedText(col.HourLabel, CultureInfo.InvariantCulture, FlowDirection.LeftToRight,
                    typeface, 10, muted, dpi);
                dc.DrawText(hourText, new Point(x, 16));
            }
        }
    }
}

/// <summary>Draws all hour cells of one row in a single <see cref="OnRender"/> pass; tooltips and screen reader text
/// are computed from the pointer position.</summary>
sealed class QuotaHeatRow : FrameworkElement
{
    readonly QuotaTable table;
    readonly QuotaRow row;
    readonly double cellW, cellH, gap, step;
    readonly Brush[] fills;
    readonly Pen resetPen;
    readonly Pen emptyBorder;
    int hoverCol = -1;

    public QuotaHeatRow(QuotaTable table, QuotaRow row, double cellW, double cellH, double gap, double rowHeight)
    {
        this.table = table;
        this.row = row;
        this.cellW = cellW;
        this.cellH = cellH;
        this.gap = gap;
        step = cellW + gap;
        fills = OverviewPane.Levels.Select(c => (Brush)new SolidColorBrush(c)).ToArray();
        resetPen = new Pen((Brush)Application.Current.FindResource("textBrush"), 1.5);
        emptyBorder = new Pen((Brush)Application.Current.FindResource("borderBrush"), 0.5);

        Width = Math.Max(1, table.Columns.Count * step);
        Height = rowHeight;
        HorizontalAlignment = HorizontalAlignment.Left;
        AutomationProperties.SetName(this, row.AccessibleName);
    }

    protected override void OnRender(DrawingContext dc)
    {
        var y = Math.Round((Height - cellH) / 2);
        for (var i = 0; i < row.Cells.Count && i < table.Columns.Count; i++)
        {
            var x = i * step;
            var cell = row.Cells[i];
            var rect = new Rect(x, y, cellW, cellH);
            dc.DrawRoundedRectangle(fills[cell.Level], cell.Level == 0 ? emptyBorder : null, rect, 2, 2);
            if (table.Columns[i].HasReset)
                dc.DrawLine(resetPen, new Point(x, 0), new Point(x, Height));
        }
    }

    protected override void OnMouseMove(MouseEventArgs e)
    {
        base.OnMouseMove(e);
        var col = (int)(e.GetPosition(this).X / step);
        if (col < 0 || col >= table.Columns.Count) col = -1;
        if (col == hoverCol) return;
        hoverCol = col;
        var tip = col >= 0 ? QuotaUse.CellTooltip(table, row, col) : null;
        ToolTip = tip;
        AutomationProperties.SetHelpText(this, tip ?? "");
    }

    protected override void OnMouseLeave(MouseEventArgs e)
    {
        base.OnMouseLeave(e);
        hoverCol = -1;
    }
}
