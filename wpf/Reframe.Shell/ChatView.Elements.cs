using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Automation.Peers;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;

namespace Reframe.Shell;

/// <summary>The small parts the chat view is made of.</summary>
sealed partial class ChatView
{
    static readonly FontFamily Mono = new("Consolas"), Icons = new("Segoe MDL2 Assets");
    const string Chevron = "\uE70D", ChevronShut = "\uE76C";

    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    static SolidColorBrush Tint(byte a, byte r, byte g, byte b)
    {
        var brush = new SolidColorBrush(Color.FromArgb(a, r, g, b));
        brush.Freeze();
        return brush;
    }

    static TextBlock Glyph(string glyph, Brush? brush = null, double size = 13) => new()
    {
        Text = glyph, FontFamily = Icons, FontSize = size, Foreground = brush ?? B("mutedBrush"), VerticalAlignment = VerticalAlignment.Center,
    };

    static TextBlock Text(string text, string brush = "mutedBrush", string style = "Text12", bool wrap = false) => new()
    {
        Text = text, Style = S(style), Foreground = B(brush), VerticalAlignment = VerticalAlignment.Center,
        TextWrapping = wrap ? TextWrapping.Wrap : TextWrapping.NoWrap, TextTrimming = wrap ? TextTrimming.None : TextTrimming.CharacterEllipsis,
    };

    static TextBlock Note(string text)
    {
        var note = Text(text, wrap: true);
        note.Margin = new Thickness(0, 4, 0, 4);
        note.FontStyle = FontStyles.Italic;
        return note;
    }

    /// <summary>A button that looks like its content, reached by Tab and named for a screen reader.</summary>
    static Button Bare(object? content, string name, Action click, string? tip = null)
    {
        var button = new Button { Style = S("BareButton"), Content = content, ToolTip = tip };
        AutomationProperties.SetName(button, name);
        button.Click += (_, _) => click();
        return button;
    }

    /// <summary>A small button with a word on it.</summary>
    static Button Word(string word, Action click, string? tip = null, string brush = "mutedBrush")
    {
        var button = new Button
        {
            Style = S("IconButton"), Width = double.NaN, Height = 24, ToolTip = tip, VerticalAlignment = VerticalAlignment.Center,
            Content = new TextBlock { Text = word, Style = S("Text12"), Foreground = B(brush), Margin = new Thickness(8, 0, 8, 0) },
        };
        AutomationProperties.SetName(button, tip ?? word);
        button.Click += (_, _) => click();
        return button;
    }

    static Button HeaderButton(string glyph, string name, string tip)
    {
        var button = new Button { Style = S("IconButton"), Width = 28, Height = 28, ToolTip = tip, Content = Glyph(glyph) };
        AutomationProperties.SetName(button, name);
        return button;
    }

    /// <summary>"Copy", which says for a moment whether it did.</summary>
    static Button CopyButton(Func<string> text, string what = "Copy")
    {
        Button button = null!;
        button = Word("Copy", () => Say(button, ToClipboard(text()) ? "Copied" : "Not copied"), what);
        return button;
    }

    static void Say(Button button, string word)
    {
        var label = (TextBlock)button.Content;
        label.Text = word;
        var timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(1.2) };
        timer.Tick += (_, _) =>
        {
            timer.Stop();
            label.Text = "Copy";
        };
        timer.Start();
    }

    /// <summary>What fills the clipboard (the tests put their own here).</summary>
    internal static Action<object> FillClipboard { get; set; } = data => Clipboard.SetDataObject(data, true);

    /// <summary>A text, or a DataObject with more than one form of it.</summary>
    internal static bool ToClipboard(object data)
    {
        try
        {
            FillClipboard(data);
            return true;
        }
        catch (ExternalException)
        {
            // Another program holds the clipboard.
            return false;
        }
    }

    /// <summary>A message: a heading for a screen reader, which goes from one to the next by it.</summary>
    sealed class Message : StackPanel
    {
        public Message(string name)
        {
            AutomationProperties.SetName(this, name);
            AutomationProperties.SetHeadingLevel(this, AutomationHeadingLevel.Level2);
        }

        protected override AutomationPeer OnCreateAutomationPeer() => new Peer(this);

        // A panel has none of its own: nobody would find its name.
        sealed class Peer(Message owner) : FrameworkElementAutomationPeer(owner)
        {
            protected override AutomationControlType GetAutomationControlTypeCore() => AutomationControlType.Group;
            protected override string GetClassNameCore() => nameof(Message);
        }
    }

    /// <summary>The wheel over the element scrolls the conversation; with Shift, wide code or a wide table in it sideways.</summary>
    static void PassWheel(FrameworkElement element) => element.PreviewMouseWheel += (_, e) =>
    {
        if (e.Handled) return;
        e.Handled = true;
        if (Keyboard.Modifiers == ModifierKeys.Shift)
            for (var at = e.OriginalSource as DependencyObject; at is not null && at != element; at = Above(at))
                if (at is ScrollViewer { ScrollableWidth: > 0 } wide)
                {
                    wide.ScrollToHorizontalOffset(wide.HorizontalOffset - e.Delta);
                    return;
                }
        if (Above(element) is IInputElement parent)
            parent.RaiseEvent(new MouseWheelEventArgs(e.MouseDevice, e.Timestamp, e.Delta) { RoutedEvent = MouseWheelEvent, Source = element });
    };

    /// <summary>What holds the element, on the screen or in a document.</summary>
    static DependencyObject? Above(DependencyObject at) =>
        (at is Visual ? VisualTreeHelper.GetParent(at) : null) ?? LogicalTreeHelper.GetParent(at);

    static T? Below<T>(DependencyObject from, Func<T, bool>? which = null) where T : DependencyObject
    {
        for (var n = 0; n < VisualTreeHelper.GetChildrenCount(from); n++)
        {
            var child = VisualTreeHelper.GetChild(from, n);
            if (child is T found && which?.Invoke(found) != false) return found;
            if (Below(child, which) is { } deeper) return deeper;
        }
        return null;
    }

    /// <summary>Whether you select or have the focus in it: it must not go away under you.</summary>
    static bool InHand(FrameworkElement element) =>
        element.IsKeyboardFocusWithin || Below<RichTextBox>(element, b => !b.Selection.IsEmpty) is not null || Below<TextBox>(element, b => b.SelectionLength > 0) is not null;

    // ---------- rows that open ----------

    // What you opened or closed, by the row's key: kept while the view lives, over any redraw.
    readonly Dictionary<string, bool> open = [];

    /// <summary>A row that opens to its body. The body is made when opened and let go when closed.</summary>
    sealed class FoldRow : StackPanel
    {
        readonly ChatView chat;
        readonly string key;
        readonly Button head;
        readonly TextBlock label, chevron, glyph;
        readonly TextBlock below = Text("", "dangerBrush");
        readonly ContentPresenter content = new();
        readonly bool shutFirst;

        /// <summary>What it opens to; null when its owner shows that itself, told by Toggled.</summary>
        public Func<FrameworkElement?> Body { get; set; }
        public event Action? Toggled;

        public FoldRow(ChatView chat, string key, Func<FrameworkElement?> body, string? icon = null, Brush? tint = null, bool openFirst = false)
        {
            (this.chat, this.key, Body, shutFirst) = (chat, key, body, !openFirst);
            Margin = new Thickness(0, 1, 0, 1);
            label = Text("");
            chevron = Glyph(ChevronShut, size: 9);
            chevron.Margin = new Thickness(8, 1, 0, 0);
            glyph = Glyph(icon ?? "", tint);
            glyph.Width = 24;
            var row = new DockPanel { LastChildFill = false };
            if (icon is not null) row.Children.Add(glyph);
            row.Children.Add(chevron);
            row.Children.Add(label);
            // The chevron stands right after the words, however long: docked last, so it keeps its room.
            DockPanel.SetDock(glyph, Dock.Left);
            DockPanel.SetDock(label, Dock.Left);
            DockPanel.SetDock(chevron, Dock.Right);
            var tight = new Grid { HorizontalAlignment = HorizontalAlignment.Left, Children = { row } };
            head = Bare(tight, "", Toggle);
            head.Padding = new Thickness(0, 4, 0, 4);
            below.Margin = new Thickness(24, 0, 0, 3);
            below.Visibility = Visibility.Collapsed;
            Children.Add(head);
            Children.Add(below);
            Children.Add(content);
            Draw();
        }

        public bool IsOpen => chat.open.TryGetValue(key, out var chosen) ? chosen : !shutFirst;

        public void Label(string text, string? failure = null, string? tip = null)
        {
            label.Text = text;
            head.ToolTip = tip ?? (text.Length > 60 ? text : null);
            below.Text = failure ?? "";
            below.ToolTip = failure;
            below.Visibility = failure is null ? Visibility.Collapsed : Visibility.Visible;
            AutomationProperties.SetName(head, failure is null ? text : $"{text}, {failure}");
        }

        /// <summary>What it opens to changed.</summary>
        public void Draw()
        {
            chevron.Text = IsOpen ? Chevron : ChevronShut;
            AutomationProperties.SetHelpText(head, IsOpen ? "Open" : "Closed");
            content.Content = IsOpen ? Body() : null;
        }

        void Toggle()
        {
            chat.open[key] = !IsOpen;
            chat.Opened();
            Draw();
            Toggled?.Invoke();
        }
    }

    FoldRow Fold(string key, string label, Func<FrameworkElement> body, string? icon = null)
    {
        var fold = new FoldRow(this, key, body, icon);
        fold.Label(label);
        return fold;
    }

    /// <summary>A long text to read: its start, how much is left out, and a button that shows it all.</summary>
    static FrameworkElement Long(string text, int most, string brush = "mutedBrush")
    {
        static string Start(string text, int most) => text[..(char.IsHighSurrogate(text[most - 1]) ? most - 1 : most)];
        var box = new TextBox
        {
            Text = text.Length > most ? Start(text, most) : text, IsReadOnly = true, IsReadOnlyCaretVisible = false, TextWrapping = TextWrapping.Wrap, FontFamily = Mono, FontSize = 12,
            Background = Brushes.Transparent, Foreground = B(brush), BorderThickness = new Thickness(0), Padding = new Thickness(0), IsInactiveSelectionHighlightEnabled = true,
        };
        PassWheel(box);
        if (text.Length <= most) return box;
        var panel = new StackPanel { Children = { box } };
        Button more = null!;
        more = Word($"Show {text.Length - most:N0} more characters", () =>
        {
            box.Text = text;
            panel.Children.Remove(more);
        });
        more.HorizontalAlignment = HorizontalAlignment.Left;
        more.Margin = new Thickness(-8, 4, 0, 0);
        panel.Children.Add(more);
        return panel;
    }

    static Border Framed(UIElement child, string background = "codeBrush") => new()
    {
        Background = B(background), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8),
        Padding = new Thickness(10, 8, 10, 8), Margin = new Thickness(0, 2, 0, 6), Child = child,
    };
}

/// <summary>Rows in a panel that are nothing but theirs, compared by key: what did not change keeps its element, and with it a
/// selection, the focus and what was opened in it.</summary>
sealed class RowList(Panel panel)
{
    /// <param name="Look">What the row shows: it changes only when this does.</param>
    /// <param name="Update">Shows the new look in the element there is; without it the element is made anew.</param>
    public sealed record Row(string Key, object? Look, Func<FrameworkElement> Make, Action<FrameworkElement>? Update = null);

    readonly List<(string Key, object? Look, FrameworkElement Element)> rows = [];

    /// <summary>Takes out the rows that are not wanted here any more; they stay in the pool for a list that shows them next.</summary>
    public void Release(HashSet<string> wanted, Dictionary<string, (object? Look, FrameworkElement Element)> pool)
    {
        for (var n = rows.Count - 1; n >= 0; n--)
            if (!wanted.Contains(rows[n].Key)) TakeOut(n, pool);
    }

    void TakeOut(int n, Dictionary<string, (object? Look, FrameworkElement Element)> pool)
    {
        pool[rows[n].Key] = (rows[n].Look, rows[n].Element);
        panel.Children.RemoveAt(n);
        rows.RemoveAt(n);
    }

    public void Show(IReadOnlyList<Row> wanted, Dictionary<string, (object? Look, FrameworkElement Element)>? pool = null)
    {
        pool ??= [];
        for (var n = 0; n < wanted.Count; n++)
        {
            var row = wanted[n];
            if (n >= rows.Count || rows[n].Key != row.Key)
            {
                var later = n < rows.Count ? rows.FindIndex(n, r => r.Key == row.Key) : -1;
                if (later > n)
                    while (later-- > n) TakeOut(n, pool);
                else
                {
                    var known = pool.Remove(row.Key, out var kept);
                    var element = known ? kept.Element : row.Make();
                    panel.Children.Insert(n, element);
                    rows.Insert(n, (row.Key, known ? kept.Look : row.Look, element));
                }
            }
            var now = rows[n];
            if (Equals(now.Look, row.Look)) continue;
            if (row.Update is not null) row.Update(now.Element);
            else
            {
                now.Element = row.Make();
                panel.Children.RemoveAt(n);
                panel.Children.Insert(n, now.Element);
            }
            rows[n] = (row.Key, row.Look, now.Element);
        }
        while (rows.Count > wanted.Count) TakeOut(rows.Count - 1, pool);
    }

    public void Clear() => Show([]);
}
