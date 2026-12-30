using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;

namespace Reframe.Shell;

/// <summary>A tile's header (.tile-header: 30px, 0 4px padding, 6px gaps). Where space is short its parts get theirs in this
/// order: the buttons and the pause, the stage's state, count and a piece of its name, the thread's title, and only then the notice, the
/// meters, the client, the model, the background work and the folder.</summary>
public sealed class TileHeader : DockPanel
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    /// <summary>The least a title is cut to for the stage beside it, and the width from which there is room for the grip then (the
    /// whole header drags the tile).</summary>
    const double ShortTitle = 40, GripFrom = 460;

    readonly VectorIcon grip;
    /// <summary>Where the next button and the next thing at the right of lesser weight go among the children.</summary>
    int buttons, extras;

    public StatusDot Dot { get; }
    public TextBlock Title { get; }
    /// <summary>What is shown of the thread's pause, before the buttons: it has its place as they have.</summary>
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
        Left(new VectorIcon
        {
            Kind = provider is "anthropic" or "gemini" ? provider : "chatgpt", Size = 16, VerticalAlignment = VerticalAlignment.Center,
            Foreground = B(provider switch { "anthropic" => "providerAnthropicBrush", "gemini" => "providerGeminiBrush", _ => "providerChatgptBrush" }),
        }, 6);
        Left(Title, 6);
        Pause = new TextBlock { Style = S("Text12"), Foreground = B("textBrush"), TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center, Visibility = Visibility.Collapsed };
        Left(Pause, 8);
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
            Pause.MaxWidth = Math.Max(72, constraint.Width * (staged ? 0.3 : 0.4));
            if (staged) Stage.FitTo(constraint.Width);
            if (staged || Pause.Visibility == Visibility.Visible)
            {
                var rest = constraint.Width - Title.Margin.Left - (staged ? Stage.Needs() : 0);
                for (var n = 0; n < buttons; n++)
                {
                    if (Children[n] == Title) continue;
                    Children[n].Measure(new Size(double.PositiveInfinity, constraint.Height));
                    rest -= Children[n].DesiredSize.Width;
                }
                title = Math.Min(title, Math.Max(ShortTitle, rest));
            }
            Title.MaxWidth = title;
        }
        return base.MeasureOverride(constraint);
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
