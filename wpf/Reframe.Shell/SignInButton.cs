using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Shell;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A provider icon with a high-contrast corner badge readable without colour vision: a filled dot with "!" when
/// signed out or offline, and a hollow ring with "…" while waiting for the browser. Used in the title bar, tile headers
/// and chat view headers.</summary>
public sealed class SignInButton : Button
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    readonly VectorIcon icon;
    readonly Border badge;
    readonly TextBlock mark;

    public string Provider { get; }

    public SignInButton(string provider, bool inTitleBar = false)
    {
        Provider = provider;
        Style = S(inTitleBar ? "ToolbarIcon" : "IconButton");
        Visibility = Visibility.Collapsed;
        VerticalAlignment = VerticalAlignment.Center;
        if (inTitleBar)
        {
            Margin = new Thickness(0, 0, 8, 0);
            WindowChrome.SetIsHitTestVisibleInChrome(this, true);
        }

        icon = new VectorIcon
        {
            Kind = provider is "anthropic" or "gemini" ? provider : "chatgpt",
            Size = inTitleBar ? 15 : 14,
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = B("textBrush"),
        };

        mark = new TextBlock
        {
            Text = "!",
            FontSize = 8.5,
            FontWeight = FontWeights.Bold,
            Foreground = Brushes.White,
            HorizontalAlignment = HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            LineHeight = 9,
            LineStackingStrategy = LineStackingStrategy.BlockLineHeight,
        };

        badge = new Border
        {
            Width = 12,
            Height = 12,
            CornerRadius = new CornerRadius(6),
            Background = B("dangerBrush"),
            BorderBrush = B("surfaceBrush"),
            BorderThickness = new Thickness(1),
            HorizontalAlignment = HorizontalAlignment.Right,
            VerticalAlignment = VerticalAlignment.Top,
            Margin = new Thickness(0, -1, -1, 0),
            Child = mark,
        };

        var grid = new Grid { Width = 22, Height = 22 };
        grid.Children.Add(icon);
        grid.Children.Add(badge);
        Content = grid;
    }

    public void Update(ProviderSignInState state)
    {
        Visibility = state.ShowsButton ? Visibility.Visible : Visibility.Collapsed;
        IsEnabled = state.CanClick;
        ToolTip = state.ShowsButton ? state.Tooltip : null;
        AutomationProperties.SetName(this, state.ShowsButton ? state.AccessibleName : state.Label);
        mark.Text = state.BadgeMark;
        var waiting = state.Kind == SignInKind.WaitingForBrowser;
        if (waiting)
        {
            // Distinct hollow ring in text colour so waiting differs in shape and contrast without colour vision.
            badge.Background = B("surfaceBrush");
            badge.BorderBrush = B("textBrush");
            badge.BorderThickness = new Thickness(1.5);
            mark.Foreground = B("textBrush");
            mark.FontSize = 8;
            mark.Margin = new Thickness(0, -1.5, 0, 0);
        }
        else
        {
            badge.Background = B("dangerBrush");
            badge.BorderBrush = B("surfaceBrush");
            badge.BorderThickness = new Thickness(1);
            mark.Foreground = Brushes.White;
            mark.FontSize = 8.5;
            mark.Margin = new Thickness(0);
        }
        Pulse.Set(badge, !StatusDot.Still && waiting, 0.35, 0.7);
    }
}
