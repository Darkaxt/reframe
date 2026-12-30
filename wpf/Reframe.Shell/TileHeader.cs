using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;

namespace Reframe.Shell;

/// <summary>A tile's header (.tile-header: 30px, 0 4px padding, 6px gaps). Where space is short its parts get theirs in this
/// order: the buttons, the pause (its text, else its sign), the stage's state, count and a piece of its name, the thread's title, and only then the notice, the
/// meters, the client, the model, the background work and the folder.</summary>
public sealed class TileHeader : DockPanel
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    /// <summary>The least a title is cut to for the stage beside it, and the width from which there is room for the grip then (the
    /// whole header drags the tile).</summary>
    const double ShortTitle = 40, GripFrom = 460;
    /// <summary>The least of the pause's text that still says something; below it only its sign is shown.</summary>
    const double ShortPause = 100, PauseGap = 8, TitleGap = 6;
    /// <summary>The least that holds the title's ellipsis, which is drawn whole in any width.</summary>
    const double Ellipsis = 12;

    readonly VectorIcon grip, client;
    string pauseLine = "";
    /// <summary>Where the next button and the next thing at the right of lesser weight go among the children.</summary>
    int buttons, extras;

    public StatusDot Dot { get; }
    public TextBlock Title { get; }
    /// <summary>What is shown of the thread's pause (<see cref="ShowPause"/>), in what the buttons leave.</summary>
    public TextBlock Pause { get; }
    public StageMark Stage { get; }

    public TileHeader(string provider, string title, string status, StageMark stage)
    {
        LastChildFill = true;
        Stage = stage;
        grip = new VectorIcon { Kind = "grip", Size = 14, Foreground = B("mutedBrush"), Opacity = 0.6, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 6, 0) };
        Dot = new StatusDot { Status = status, VerticalAlignment = VerticalAlignment.Center };
        Title = new TextBlock
        {
            Text = title, Style = S("Text13"), Foreground = B("textBrush"), FontWeight = FontWeights.SemiBold,
            TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center, ToolTip = "Double-click to rename",
        };
        Left(grip, 0);
        Left(Dot, 0);
        client = new VectorIcon
        {
            Kind = provider is "anthropic" or "gemini" ? provider : "chatgpt", Size = 16, VerticalAlignment = VerticalAlignment.Center,
            Foreground = B(provider switch { "anthropic" => "providerAnthropicBrush", "gemini" => "providerGeminiBrush", _ => "providerChatgptBrush" }),
        };
        Left(client, 6);
        Left(Title, TitleGap);
        Pause = new TextBlock { Style = S("Text12"), Foreground = B("textBrush"), TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center, Visibility = Visibility.Collapsed };
        Left(Pause, PauseGap);
        buttons = Children.Count;
        Left(stage, 6);
        extras = Children.Count;
    }

    void Left(FrameworkElement element, double gap)
    {
        if (gap > 0) element.Margin = new Thickness(gap, 0, 0, 0);
        SetDock(element, Dock.Left);
        Children.Add(element);
    }

    /// <summary>The thread's pause: its line, which starts with its sign, and the text for the tooltip. Null: none.</summary>
    public void ShowPause(string? line, string? text)
    {
        pauseLine = line ?? "";
        Pause.Text = pauseLine;
        Pause.ToolTip = text;
        System.Windows.Automation.AutomationProperties.SetName(Pause, text ?? "");
        Pause.Visibility = line is null ? Visibility.Collapsed : Visibility.Visible;
        InvalidateMeasure();
    }

    /// <summary>A button at the right, left of those before it. It always has its place.</summary>
    public void AddButton(FrameworkElement element)
    {
        element.Margin = new Thickness(6, 0, 0, 0);
        InsertRight(buttons++, element);
        extras++;
    }

    /// <summary>Something at the right in what the buttons, the title and the stage leave: whole or not at all, or else cut.</summary>
    public void AddExtra(FrameworkElement element, bool whole)
    {
        element.Margin = new Thickness(6, 0, 0, 0);
        InsertRight(extras++, whole ? new WhenItFits { Child = element } : element);
    }

    void InsertRight(int at, UIElement element)
    {
        SetDock(element, Dock.Right);
        Children.Insert(at, element);
    }

    /// <summary>A pill after the stage (the client, the model); hidden until it is known.</summary>
    public Border AddPill(double most)
    {
        var pill = new Border
        {
            CornerRadius = new CornerRadius(4), Padding = new Thickness(6, 0, 6, 1), VerticalAlignment = VerticalAlignment.Center,
            Background = B("surfaceBrush"), Visibility = Visibility.Collapsed,
            Child = new TextBlock { Style = S("Text12"), TextTrimming = TextTrimming.CharacterEllipsis, MaxWidth = most },
        };
        Left(pill, 8);
        return pill;
    }

    /// <summary>A muted text after the pills; the last one fills what is left.</summary>
    public TextBlock AddText(double gap)
    {
        var text = new TextBlock { Style = S("Text12"), Foreground = B("mutedBrush"), TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center };
        Left(text, gap);
        return text;
    }

    protected override Size MeasureOverride(Size constraint)
    {
        if (double.IsFinite(constraint.Width))
        {
            // .tile-label: max-width 40% of the header; less where the stage needs it.
            var title = constraint.Width * 0.4;
            var staged = Stage.Visibility == Visibility.Visible;
            grip.Visibility = staged && constraint.Width < GripFrom ? Visibility.Collapsed : Visibility.Visible;
            client.Visibility = Dot.Visibility = Visibility.Visible;
            Title.Margin = new Thickness(TitleGap, 0, 0, 0);
            Title.Visibility = Visibility.Visible;
            if (staged) Stage.FitTo(constraint.Width);
            var stage = staged ? Stage.Needs() : 0;
            if (Pause.Visibility == Visibility.Visible) title = FitPause(constraint, title, stage);
            else if (staged) title = Math.Min(title, Math.Max(ShortTitle, constraint.Width - Title.Margin.Left - stage - Fixed(constraint.Height)));
            Title.MaxWidth = title;
        }
        return base.MeasureOverride(constraint);
    }

    /// <summary>The width of what is never cut: the buttons, and the grip, the dot and the client's icon.</summary>
    double Fixed(double height)
    {
        var width = 0.0;
        for (var n = 0; n < buttons; n++)
        {
            if (Children[n] == Title || Children[n] == Pause) continue;
            Children[n].Measure(new Size(double.PositiveInfinity, height));
            width += Children[n].DesiredSize.Width;
        }
        return width;
    }

    /// <summary>Divides what the buttons leave between the title and the pause, and gives the title's width: the pause's text whole
    /// or at least <see cref="ShortPause"/> of it, else only its sign. The sign has its place right after the buttons: the stage, the
    /// title, the grip, the client's icon, the gaps and the dot give way to it, in this order.</summary>
    double FitPause(Size constraint, double most, double stage)
    {
        double Whole(TextBlock text)
        {
            text.MaxWidth = double.PositiveInfinity;
            text.Measure(new Size(double.PositiveInfinity, constraint.Height));
            return text.DesiredSize.Width - text.Margin.Left;
        }
        Pause.Margin = new Thickness(PauseGap, 0, 0, 0);
        Pause.Text = pauseLine[..1];
        var sign = Whole(Pause);
        var free = constraint.Width - TitleGap - PauseGap - Fixed(constraint.Height);
        void Yield(FrameworkElement icon)
        {
            if (free >= sign || icon.Visibility != Visibility.Visible) return;
            free += icon.DesiredSize.Width;
            icon.Visibility = Visibility.Collapsed;
        }
        void Close(TextBlock text)
        {
            var by = Math.Clamp(sign - free, 0, text.Margin.Left);
            free += by;
            text.Margin = new Thickness(text.Margin.Left - by, 0, 0, 0);
        }
        Yield(grip);
        Yield(client);
        Close(Title);
        Close(Pause);
        Yield(Dot);
        // Half a sign says nothing: whole, or not there when the buttons leave no room for it. (The sums are not exact to the last digit.)
        if (free < sign - 0.01)
        {
            Pause.MaxWidth = 0;
            Title.Visibility = Visibility.Collapsed;
            return 0;
        }
        var wanted = Math.Min(most, Whole(Title));
        var rest = free - stage;
        Pause.Text = pauseLine;
        var pause = Whole(Pause);
        var room = Math.Min(rest - Math.Min(wanted, ShortTitle), Math.Max(rest - wanted, constraint.Width * (stage > 0 ? 0.3 : 0.4)));
        if (room < Math.Min(pause, ShortPause))
        {
            Pause.Text = pauseLine[..1];
            pause = sign;
        }
        else if (room < pause) Pause.MaxWidth = pause = room;
        var left = Math.Max(0, Math.Max(rest - pause, Math.Min(ShortTitle, free - pause)));
        if (left >= wanted) return most;
        if (left < Ellipsis) Title.Visibility = Visibility.Collapsed;
        return left;
    }

    /// <summary>Takes no room when its child does not fit whole: half a figure reads as another one.</summary>
    sealed class WhenItFits : Decorator
    {
        bool fits;

        public WhenItFits() => ClipToBounds = true;

        protected override Size MeasureOverride(Size constraint)
        {
            Child.Measure(new Size(double.PositiveInfinity, constraint.Height));
            fits = Child.DesiredSize.Width <= constraint.Width + 0.5;
            return fits ? Child.DesiredSize : default;
        }

        protected override Size ArrangeOverride(Size size)
        {
            Child.Arrange(new Rect(fits ? size : default));
            return size;
        }
    }
}
