using System.Globalization;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Media;
using Reframe.Shell.Core;
using static Reframe.Shell.Core.Strings;

namespace Reframe.Shell;

/// <summary>
/// The subscription quota at the foot of the session list (QuotaPanel.tsx, .sidebar-quota): per source, its heading and
/// one row per window: the window's length, a 6 px bar (green, orange from 70 %, red from 90 %), the percentage and
/// when it resets. Hidden while there is no quota. The rows' tooltips say how much is used, when it resets and as of when.
/// Under each source, LLM Coordinator's reset and news feed for it (resets.pro): usage items in the accent colour, news
/// in the warning colour (as its taskbar widget shows them), each opening its page when clicked. One without effect any
/// more (Quota.Spent) is struck through and muted.
/// </summary>
sealed class QuotaPanel : Border
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);

    readonly StackPanel content = new();

    public QuotaPanel()
    {
        BorderBrush = B("borderBrush");
        BorderThickness = new Thickness(0, 1, 0, 0);
        Padding = new Thickness(6, 2, 6, 8);
        Child = content;
        Visibility = Visibility.Collapsed;
        AutomationProperties.SetName(this, T("quota.label"));
    }

    string? shownSignature;

    public void Show(IReadOnlyList<ProviderQuota> shown, IReadOnlyList<FeedItem> feed, double now)
    {
        // Every status line of a Claude session reports the quota: the rows are built again only when what they show
        // (percentages, "resets in", the observed time of the tooltips, the feed's items and ages) changed.
        var signature = string.Join(";", shown.Select(q => $"{q.Source}@{RelativeTime.Exact(q.At)}:" + string.Join(",", q.Windows.Select(w =>
            $"{w.Id}/{w.Minutes}/{Quota.Percent(w.UsedPercent)}/{(w.ResetsAt is { } at ? Quota.UntilLabel(at, now) + "/" + RelativeTime.Exact(at) : "")}"))))
            + "|" + string.Join(";", feed.Select(f => $"{f.Provider}/{f.News}/{f.Kind}/{f.Title}/{f.Link}/{f.Description}/{RelativeTime.Short(f.PublishedAt, now)}"))
            + "|" + string.Join(";", shown.SelectMany(q => Items(q).Select(f => Spent(f, q))))
            + "|" + string.Join(";", shown.Select(q => Pending(q) is { } at ? Quota.UntilLabel(at, now) : ""))
            + "|" + string.Join(";", shown.Select(q => Quota.ActiveBoost(Items(q), now) is { } b ? $"{b.Title}/{b.Multiplier}/{Quota.UntilLabel(b.BoostUntil!.Value, now)}" : ""));
        if (signature == shownSignature) return;
        shownSignature = signature;
        content.Children.Clear();
        Visibility = shown.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        foreach (var quota in shown)
        {
            // .sidebar-heading in .sidebar-quota: margin 6px 6px 4px.
            content.Children.Add(new SpacedText
            {
                Text = T(quota.Source is "claude" or "gemini" or "antigravity" ? "quota." + quota.Source : "quota.codex").ToUpperInvariant(), FontSize = 11, FontWeight = FontWeights.SemiBold,
                LineHeight = 15.4, Foreground = B("mutedBrush"), Margin = new Thickness(6, 6, 6, 4), HorizontalAlignment = HorizontalAlignment.Left,
            });
            foreach (var window in quota.Windows) content.Children.Add(Row(quota, window, now));
            if (Quota.ActiveBoost(Items(quota), now) is { } boost) content.Children.Add(BoostRow(boost, now));
            if (Pending(quota) is { } expected) content.Children.Add(PendingRow(expected, now));
            foreach (var item in Items(quota)) content.Children.Add(FeedRow(item, Spent(item, quota), now));
        }

        IEnumerable<FeedItem> Items(ProviderQuota quota) => feed.Where(f => Quota.FeedSource(f, shown.Select(q => q.Source)) == quota.Source);
        bool Spent(FeedItem item, ProviderQuota quota) => Quota.Spent(item, Items(quota), quota.Windows, now);
        double? Pending(ProviderQuota quota) => Quota.PendingReset(Items(quota), quota.Windows, now);
    }

    /// <summary>A feed line's mark: a Segoe Fluent glyph a little smaller than the text, then a space.</summary>
    static Run Mark(string glyph) => new(glyph + " ") { FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"), FontSize = 10, FontWeight = FontWeights.Normal, BaselineAlignment = BaselineAlignment.Center };

    /// <summary>A limits boost still running (Lightning mark): its multiplier and how long it lasts, in the ok colour and bold.</summary>
    static TextBlock BoostRow(FeedItem boost, double now)
    {
        var until = boost.BoostUntil!.Value;
        var factor = Quota.Factor(boost.Multiplier!.Value);
        var text = T("quota.boost", ("factor", factor), ("when", Quota.UntilLabel(until, now)));
        var row = new TextBlock
        {
            Style = (Style)Application.Current.FindResource("Text11"),
            Foreground = B("okBrush"), FontWeight = FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis, Margin = new Thickness(6, 2, 6, 1),
            ToolTip = TasksDialog.Tip(T("quota.boostUntil", ("title", boost.Title), ("factor", factor), ("when", RelativeTime.Exact(until)))),
        };
        row.Inlines.Add(Mark("\uE945"));
        row.Inlines.Add(new Run(text));
        AutomationProperties.SetName(row, text);
        return row;
    }

    /// <summary>An announced reset still ahead (Stopwatch mark): when, in the accent colour and bold, so the quota left
    /// gets used first.</summary>
    static TextBlock PendingRow(double expected, double now)
    {
        var text = T("quota.resetExpected", ("when", Quota.UntilLabel(expected, now)));
        var row = new TextBlock
        {
            Style = (Style)Application.Current.FindResource("Text11"),
            Foreground = B("accentBrush"), FontWeight = FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis, Margin = new Thickness(6, 2, 6, 1),
            ToolTip = TasksDialog.Tip(T("quota.resetExpectedAt", ("when", RelativeTime.Exact(expected)))),
        };
        row.Inlines.Add(Mark("\uE916"));
        row.Inlines.Add(new Run(text));
        AutomationProperties.SetName(row, text);
        return row;
    }

    /// <summary>A feed item: its kind's mark (Quota.FeedGlyph), age and title on one line (cut with an ellipsis), the
    /// whole text in its tooltip; struck through and muted once <paramref name="spent"/>.</summary>
    static TextBlock FeedRow(FeedItem item, bool spent, double now)
    {
        var row = new TextBlock
        {
            Style = (Style)Application.Current.FindResource("Text11"),
            Foreground = B(spent ? "mutedBrush" : item.News ? "warnBrush" : "accentBrush"), TextTrimming = TextTrimming.CharacterEllipsis, Margin = new Thickness(6, 1, 6, 1),
            ToolTip = TasksDialog.Tip(string.Join("\n", new[] { item.Title, spent ? T("quota.spent") : "", RelativeTime.Exact(item.PublishedAt), item.Description ?? "" }.Where(s => s.Length > 0))),
        };
        row.Inlines.Add(Mark(Quota.FeedGlyph(item.Kind)));
        row.Inlines.Add(new Run($"{RelativeTime.Short(item.PublishedAt, now)} · {item.Title}") { TextDecorations = spent ? TextDecorations.Strikethrough : null });
        AutomationProperties.SetName(row, spent ? $"{item.Title} ({T("quota.spent")})" : item.Title);
        if (item.Link is { } link)
        {
            row.Cursor = System.Windows.Input.Cursors.Hand;
            row.MouseLeftButtonUp += (_, _) =>
            {
                try
                {
                    System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(new Uri(link).AbsoluteUri) { UseShellExecute = true });
                }
                catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException or UriFormatException)
                {
                    System.Diagnostics.Trace.WriteLine($"quota feed: cannot open {link}: {e.Message}");
                }
            };
        }
        return row;
    }

    /// <summary>--diag-capture: the panel with announcements that still hold and ones that don't (quota.png).</summary>
    internal static async Task CaptureAsync(string dir)
    {
        const double hour = 3_600_000, day = 24 * hour;
        double now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
        static FeedItem Item(string provider, string kind, string title, double at) => new(provider, kind is "changed" or "other", title, null, at, null, kind);
        var panel = new QuotaPanel { Width = 355, HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top };
        var root = new Grid();
        root.Children.Add(panel);
        using var popup = DiagCapture.Host(root);
        panel.Show(
            [
                new("claude", [new("seven_day", 10080, 33, now + 5.5 * day)], now),
                new("codex", [new("codex:10080", 10080, 44, now + 6.3 * day)], now),
                new("gemini", [new("gemini:300", 300, 23, now + hour), new("gemini:10080", 10080, 14, now + 5.1 * day)], now),
            ],
            [
                Item("claude", "changed", "Claude limits changed", now - 6 * day) with { Multiplier = 2, BoostUntil = now + 6 * day },
                Item("codex", "reset", "Codex limits reset: today", now - 17 * hour),
                Item("codex", "announced", "Codex reset announced", now - 40 * hour) with { ExpectedAt = now - 17 * hour },
                Item("codex", "reset", "Codex limits reset: earlier", now - 2 * day),
                Item("antigravity", "other", "Holiday Gemini quota reset in Antigravity", now - 4 * day),
            ], now);
        await DiagCapture.SettleAsync(panel.Dispatcher, 300);
        DiagCapture.Save(popup, panel, dir, "quota");
    }

    /// <summary>.quota-row: columns 2.2em, 1fr, 3em and auto, 6 apart; padding 2px 6px; 11 px.</summary>
    static Grid Row(ProviderQuota quota, QuotaWindow window, double now)
    {
        var used = Quota.Percent(window.UsedPercent);
        var label = Quota.WindowLabel(window.Minutes) is { Length: > 0 } l ? l : window.Id;
        var row = new Grid { Margin = new Thickness(6, 2, 6, 2), Background = Brushes.Transparent };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(11 * 2.2 + 6) });
        row.ColumnDefinitions.Add(new ColumnDefinition());
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(6 + 33) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        TextBlock Cell(string text, int column, Brush brush, TextAlignment align = TextAlignment.Left)
        {
            var cell = new TextBlock { Text = text, Style = (Style)Application.Current.FindResource("Text11"), Foreground = brush, TextAlignment = align, VerticalAlignment = VerticalAlignment.Center };
            Grid.SetColumn(cell, column);
            row.Children.Add(cell);
            return cell;
        }
        Cell(label, 0, B("mutedBrush"));
        var fill = new Border
        {
            Background = B(Quota.Level(window.UsedPercent) switch { "danger" => "dangerBrush", "warn" => "orangeBrush", _ => "okBrush" }),
            HorizontalAlignment = HorizontalAlignment.Left,
        };
        var bar = new Border { Height = 6, CornerRadius = new CornerRadius(3), Background = B("surface-2Brush"), Child = fill, VerticalAlignment = VerticalAlignment.Center };
        bar.SizeChanged += (_, _) =>
        {
            fill.Width = Math.Round(bar.ActualWidth * used / 100.0);
            bar.Clip = new RectangleGeometry(new Rect(0, 0, bar.ActualWidth, bar.ActualHeight), 3, 3);
        };
        AutomationProperties.SetName(bar, $"{label}: {T("quota.used", ("percent", used))}");
        Grid.SetColumn(bar, 1);
        row.Children.Add(bar);
        Cell($"{used}%", 2, B("textBrush"), TextAlignment.Right);
        var reset = Cell(window.ResetsAt is { } at ? T("quota.resets", ("when", Quota.UntilLabel(at, now))) : "", 3, B("mutedBrush"));
        reset.Margin = new Thickness(6, 0, 0, 0);
        row.ToolTip = string.Join("\n", new[]
        {
            T("quota.used", ("percent", used)),
            window.ResetsAt is { } resets ? T("quota.resetsAt", ("when", RelativeTime.Exact(resets))) : "",
            T("quota.observed", ("when", RelativeTime.Exact(quota.At))),
        }.Where(s => s.Length > 0));
        return row;
    }
}
