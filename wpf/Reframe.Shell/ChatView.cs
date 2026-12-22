using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The chat view of a thread, laid out as Codex lays out a thread: your messages as bubbles on the right, each turn's
/// work folded under "Worked for …" (the newest turn's left open) with the final answer open, steps as muted one-line rows that open to the command and its
/// output, markdown in the answers, a card of the files edited, and a rounded message box with a + button and the permission
/// mode. It reads the transcript file the CLI writes; the message box types into the running session. Rebuilt when the
/// transcript grew, at most once a second while shown.</summary>
sealed class ChatView : Border
{
    const int MaxItems = 400;
    const int MaxResult = 6000;
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    // The conversation, as the session record has it now (a Gemini thread's changes once agy names its own).
    readonly Func<string> conversation;
    readonly Func<string?> providerOf;
    string claudeSessionId => conversation();
    string? pathFor;
    TranscriptModel model = new();
    // Lazy loading: the view holds a window of the transcript, [start, offset). It starts with the last InitialTail bytes;
    // scrolling to the top loads Chunk more before it and scrolling to the bottom of a window that is not the end loads Chunk
    // more after it, off the UI thread, whole turns where the index knows them. A window over MaxWindow lets go of its far
    // end. While "attached" the window ends at the transcript's end and follows it as it grows; the timeline's jumps and
    // the far-end trimming detach it, and "Jump to latest" (or sending a message) brings it back.
    const int InitialTail = 512 * 1024, Chunk = 1024 * 1024, MaxWindow = 4 * 1024 * 1024;
    long start = -1;
    bool loadingEarlier;
    bool attached = true;
    // The turns of the whole transcript (the timeline), built on first need, then kept up to date as the file grows.
    TranscriptIndex index = new();
    bool indexing, indexWanted;
    Button? later;
    readonly Button latest;
    readonly Border timelineCard;
    readonly ListBox timelineList;
    readonly TextBox timelineFilter;
    readonly TextBlock timelineCount;
    bool timelineOpen;
    string timelineSignature = "";
    sealed record TimelineRow(string When, string Text, long Offset);
    readonly StackPanel turnRows = new();
    // Each turn is drawn once and kept while it does not change: a growing transcript redraws only its last turn.
    readonly List<(string Signature, StackPanel Panel)> rendered = [];
    TextBlock? note;
    Button? earlier;
    readonly StackPanel rows = new() { Margin = new Thickness(0, 8, 0, 12), MaxWidth = 860 };
    readonly ScrollViewer scroll = new() { VerticalScrollBarVisibility = ScrollBarVisibility.Auto, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled };
    readonly DispatcherTimer timer;
    readonly Dictionary<string, bool> open = [];
    readonly Func<IReadOnlyList<(string Name, string Detail)>> scheduled;
    readonly Button stopButton;
    readonly Func<string> sessionStatus;
    // Shown while the session waits for you in the terminal (a permission prompt or a question): those are answered there.
    readonly Border waitingBar = new()
    {
        BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(10), Padding = new Thickness(12, 6, 6, 6), Margin = new Thickness(16, 4, 28, 0),
        MaxWidth = 860, Visibility = Visibility.Collapsed,
    };
    readonly Action<string, bool>? fork;
    readonly Func<string, string>? transcriptPath;
    readonly Func<string>? livePreview;
    readonly TextBlock preview = new() { Visibility = Visibility.Collapsed };
    readonly List<string> history = [];
    int historyAt = -1;
    readonly Border side = new() { Width = 300, Visibility = Visibility.Collapsed, BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(14), Margin = new Thickness(0, 6, 18, 14), VerticalAlignment = VerticalAlignment.Top };
    readonly StackPanel sideRows = new() { Margin = new Thickness(16, 8, 16, 14) };
    readonly HashSet<string> sideAll = [];
    static bool sideOpen;
    string sideSignature = "";
    // Messages sent from the box that the transcript has not shown yet: drawn dimmed at the end, "Waiting for the session…", until it does.
    readonly List<(string Text, int Baseline, DateTime At)> pending = [];
    UIElement? pendingView;
    string? path;
    long offset;

    public ChatView(Func<string> claudeSessionId, Func<string, Task<bool>> send, Func<string> permission, Action<FrameworkElement> permissionMenu,
        Func<IReadOnlyList<(string Name, string Detail)>> scheduled, Func<string> model, Action interrupt, Action<string, bool>? fork, Func<string> title, Func<string?> provider,
        Func<string> sessionStatus, Action? showTerminal, Func<string?>? effort = null,
        Func<string, string>? transcriptPath = null, Func<string>? livePreview = null,
        Func<string, byte[][], Task<bool>>? sendImages = null)
    {
        conversation = claudeSessionId;
        providerOf = provider;
        this.sessionStatus = sessionStatus;
        this.fork = fork;
        this.transcriptPath = transcriptPath;
        this.livePreview = livePreview;
        this.scheduled = scheduled;
        Background = B("terminalBrush");
        var input = new TextBox
        {
            AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, MaxHeight = 140, MinHeight = 44, VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Background = Brushes.Transparent, Foreground = B("textBrush"), BorderThickness = new Thickness(0), CaretBrush = B("textBrush"),
            Padding = new Thickness(4, 6, 4, 4), FontSize = 14,
        };
        var placeholder = new TextBlock { Text = "Message this session  ·  Enter sends, Shift+Enter adds a line", Foreground = B("mutedBrush"), FontSize = 14, IsHitTestVisible = false, Margin = new Thickness(8, 8, 0, 0) };
        input.TextChanged += (_, _) => placeholder.Visibility = input.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
        var status = new TextBlock { Style = S("Text12"), Foreground = B("mutedBrush"), VerticalAlignment = VerticalAlignment.Center, TextTrimming = TextTrimming.CharacterEllipsis };
        var sendButton = Round("", "Send (Enter)", true);
        var tray = new WrapPanel();
        var pictures = new List<byte[]>();
        void Armed() => sendButton.Opacity = input.Text.Trim().Length > 0 || pictures.Count > 0 ? 1 : 0.35;
        const int maxBytes = 2 * 1024 * 1024;
        void Attach(string name, string? file = null)
        {
            if (!input.IsEnabled) return;
            try
            {
                int left = maxBytes - pictures.Sum(p => p.Length);
                if (pictures.Count >= 20 || left <= 0) throw new InvalidDataException();
                byte[] data;
                if (file is not null)
                {
                    using var stream = File.OpenRead(file);
                    if (stream.Length > left) throw new InvalidDataException();
                    data = new byte[(int)stream.Length];
                    stream.ReadExactly(data);
                }
                else
                {
                    var bitmap = Clipboard.GetImage() ?? throw new InvalidDataException();
                    if ((long)bitmap.PixelWidth * bitmap.PixelHeight > 16000000) throw new InvalidDataException();
                    var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
                    encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(bitmap));
                    using var buffer = new MemoryStream();
                    encoder.Save(buffer);
                    if (buffer.Length > left) throw new InvalidDataException();
                    data = buffer.ToArray();
                }
                if (!IsRaster(data)) throw new InvalidDataException();
                var chip = new Button { Content = name + "  ×", ToolTip = "Remove " + name, MaxWidth = 180, Margin = new Thickness(2) };
                chip.Click += (_, _) => { pictures.Remove(data); tray.Children.Remove(chip); Armed(); input.Focus(); };
                pictures.Add(data);
                Armed();
                tray.Children.Add(chip);
            }
            catch (Exception ex) when (ex is IOException or InvalidDataException or UnauthorizedAccessException or NotSupportedException or ArgumentException or System.Runtime.InteropServices.COMException)
            {
                status.Text = "Not added: use PNG, JPEG, GIF or WebP (20 images, 2 MiB total).";
            }
        }
        async Task Send()
        {
            var text = input.Text.Trim();
            if (pictures.Count > 0 && text.StartsWith('/')) { status.Text = "Send images with a message, not a command."; return; }
            if (pictures.Count > 0 && text.Length == 0) text = "[image]";
            if (text.Length == 0 || !input.IsEnabled || (transcriptPath is not null && sessionStatus() == "busy")) return;
            var baseline = this.model.Items.Count(i => i is UserMessageItem u && u.Text.Trim() == text);
            input.IsEnabled = false;
            bool sent;
            tray.IsEnabled = false;
            try { sent = pictures.Count == 0 ? await send(text) : await sendImages!(text, pictures.ToArray()); }
            finally { input.IsEnabled = tray.IsEnabled = true; }
            if (sent)
            {
                var withImages = pictures.Count != 0;
                pictures.Clear();
                Armed();
                tray.Children.Clear();
                if (!attached) JumpToLatest();
                historyAt = -1;
                input.Clear();
                status.Text = "";
                if (withImages) Refresh(true); else Sent(text, baseline);
            }
            else status.Text = "Not sent: the session is not running, Reframe is typing into it or stopping, or the connection closed while writing (check the session before sending again).";
            input.Focus();
        }
        input.PreviewKeyDown += (_, e) =>
        {
            if (sendImages is not null && e.Key == Key.V && Keyboard.Modifiers == ModifierKeys.Control && Clipboard.ContainsImage())
            {
                e.Handled = true;
                status.Text = "";
                Attach("Clipboard image");
                return;
            }
            if (transcriptPath is null && e.Key == Key.V && Keyboard.Modifiers == ModifierKeys.Control && Clipboard.ContainsImage() && PasteImage() is { } pasted)
            {
                e.Handled = true;
                input.SelectedText = (pasted.Contains(' ') ? "\"" + pasted + "\"" : pasted) + " ";
                input.CaretIndex = input.SelectionStart + input.SelectionLength;
                return;
            }
            // Up and Down walk the messages sent before (from the first line / the last line of the box).
            if (e.Key == Key.Up && Keyboard.Modifiers == ModifierKeys.None && input.GetLineIndexFromCharacterIndex(input.CaretIndex) == 0 && history.Count > 0)
            {
                historyAt = Math.Min(historyAt + 1, history.Count - 1);
                input.Text = history[history.Count - 1 - historyAt];
                input.CaretIndex = input.Text.Length;
                e.Handled = true;
                return;
            }
            if (e.Key == Key.Down && Keyboard.Modifiers == ModifierKeys.None && historyAt >= 0
                && input.GetLineIndexFromCharacterIndex(input.CaretIndex) == input.LineCount - 1)
            {
                historyAt--;
                input.Text = historyAt < 0 ? "" : history[history.Count - 1 - historyAt];
                input.CaretIndex = input.Text.Length;
                e.Handled = true;
                return;
            }
            if (e.Key != Key.Enter || Keyboard.Modifiers.HasFlag(ModifierKeys.Shift)) return;
            e.Handled = true;
            _ = Send();
        };
        var plus = IconChip("\uE710", "Add files: their paths are put in the message");
        if (sendImages is not null)
        {
            plus.ToolTip = "Attach images (20 images, 2 MiB total) or insert file paths";
            System.Windows.Automation.AutomationProperties.SetName(plus, "Attach images or files");
        }
        plus.Click += (_, _) =>
        {
            if (!input.IsEnabled) return;
            var dialog = new Microsoft.Win32.OpenFileDialog { Multiselect = true, Title = "Add files to the message" };
            if (sendImages is not null) dialog.Filter = "Attach images|*.png;*.jpg;*.jpeg;*.gif;*.webp|Insert paths only|*.*";
            if (dialog.ShowDialog() != true) return;
            if (sendImages is not null && dialog.FilterIndex == 1)
            {
                status.Text = "";
                foreach (var file in dialog.FileNames) Attach(Path.GetFileName(file), file);
                input.Focus();
                return;
            }
            input.SelectedText = string.Join(" ", dialog.FileNames.Select(f => f.Contains(' ') ? "\"" + f + "\"" : f)) + " ";
            input.CaretIndex = input.SelectionStart + input.SelectionLength;
            input.Focus();
        };
        var mode = Chip(StateValues.PermissionLabel(permission()) + " " + Chevron, "Permission mode (applies when the session starts next)");
        mode.Click += (_, _) => permissionMenu(mode);
        var modelChip = Chip(ModelNames.Label(model()) + " " + Chevron, "Model of this session: types /model into it");
        modelChip.Click += (_, _) =>
        {
            var menu = ShellMenus.Build(ModelNames.Choices(provider()).Select(m => new MenuSpec("normal", ModelNames.Label(m), Action: "model:" + m)), _ => true, action =>
            {
                var chosen = action["model:".Length..];
                ((TextBlock)modelChip.Content).Text = ModelNames.Label(chosen) + " " + Chevron;
                // agy (a Gemini thread) takes its id with the effort: the family with the thread's effort.
                _ = send("/model " + (provider() == "gemini" ? ModelNames.AgyModel(chosen, effort?.Invoke()) : chosen));
            });
            menu.PlacementTarget = modelChip;
            menu.Placement = System.Windows.Controls.Primitives.PlacementMode.Top;
            menu.IsOpen = true;
        };
        stopButton = Round("\uE71A", transcriptPath is null ? "Interrupt the model (Esc in the terminal)" : "Stop response", false);
        stopButton.Visibility = Visibility.Collapsed;
        stopButton.Click += (_, _) => interrupt();
        sendButton.Click += (_, _) => _ = Send();
        stopButton.IsVisibleChanged += (_, _) => sendButton.Visibility = stopButton.IsVisible ? Visibility.Collapsed : Visibility.Visible;
        input.TextChanged += (_, _) => Armed();
        Armed();
        var bar = new DockPanel { Margin = new Thickness(0, 4, 0, 0) };
        DockPanel.SetDock(plus, Dock.Left);
        DockPanel.SetDock(mode, Dock.Left);
        DockPanel.SetDock(modelChip, Dock.Right);
        DockPanel.SetDock(stopButton, Dock.Right);
        DockPanel.SetDock(sendButton, Dock.Right);
        if (transcriptPath is null || sendImages is not null) bar.Children.Add(plus);
        if (transcriptPath is null)
        {
            bar.Children.Add(mode);
            bar.Children.Add(modelChip);
        }
        bar.Children.Add(sendButton);
        bar.Children.Add(stopButton);
        bar.Children.Add(status);
        var stack = new StackPanel();
        if (sendImages is not null) stack.Children.Add(new ScrollViewer { Content = tray, MaxHeight = 88, VerticalScrollBarVisibility = ScrollBarVisibility.Auto });
        stack.Children.Add(new Grid { Children = { input, placeholder } });
        stack.Children.Add(bar);
        var composer = new Border
        {
            Background = B("surfaceBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(14),
            Padding = new Thickness(14, 8, 10, 8), Margin = new Thickness(16, 4, 28, 14), MaxWidth = 860, Child = stack,
        };
        input.GotKeyboardFocus += (_, _) => composer.BorderBrush = B("border-strongBrush");
        input.LostKeyboardFocus += (_, _) => composer.BorderBrush = B("borderBrush");
        composer.MouseLeftButtonDown += (_, e) =>
        {
            if (e.OriginalSource is not TextBox && !input.IsKeyboardFocused) input.Focus();
        };
        var layout = new DockPanel();
        DockPanel.SetDock(composer, Dock.Bottom);
        layout.Children.Add(composer);
        waitingBar.Background = B("surfaceBrush");
        waitingBar.BorderBrush = B("accentBrush");
        var openTerminal = new Button
        {
            Style = S("IconButton"), Width = double.NaN, VerticalAlignment = VerticalAlignment.Center, ToolTip = "Answer it in the terminal",
            Content = new TextBlock { Text = "Open the terminal", Style = S("Text12"), Foreground = B("textBrush"), Margin = new Thickness(10, 2, 10, 2) },
        };
        openTerminal.Click += (_, _) => showTerminal?.Invoke();
        var waitingRow = new DockPanel();
        DockPanel.SetDock(openTerminal, Dock.Right);
        waitingRow.Children.Add(openTerminal);
        waitingRow.Children.Add(new TextBlock
        {
            Text = "The session is waiting for you in the terminal: a permission prompt or a question.", Style = S("Text13"), Foreground = B("textBrush"),
            TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center,
        });
        waitingBar.Child = waitingRow;
        DockPanel.SetDock(waitingBar, Dock.Bottom);
        layout.Children.Add(waitingBar);
        scroll.Content = rows;
        earlier = new Button
        {
            Style = S("IconButton"), Width = double.NaN, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 0, 0, 8),
            Visibility = Visibility.Collapsed, ToolTip = "Load the earlier part of this conversation",
            Content = new TextBlock { Text = "Show earlier messages", Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(10, 2, 10, 2) },
        };
        earlier.Click += (_, _) => LoadEarlier();
        later = new Button
        {
            Style = S("IconButton"), Width = double.NaN, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 8, 0, 0),
            Visibility = Visibility.Collapsed, ToolTip = "Load the next part of this conversation",
            Content = new TextBlock { Text = "Show later messages", Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(10, 2, 10, 2) },
        };
        later.Click += (_, _) => LoadLater();
        rows.Children.Add(earlier);
        rows.Children.Add(turnRows);
        rows.Children.Add(later);
        if (livePreview is not null)
        {
            preview.Style = S("Text13");
            preview.Foreground = B("textBrush");
            preview.TextWrapping = TextWrapping.Wrap;
            preview.Margin = new Thickness(0, 8, 16, 8);
            rows.Children.Add(preview);
        }
        scroll.ScrollChanged += (_, e) =>
        {
            if (e.VerticalChange < 0 && scroll.VerticalOffset < 40) LoadEarlier();
            else if (e.VerticalChange > 0 && !attached && scroll.VerticalOffset >= scroll.ScrollableHeight - 40) LoadLater();
        };
        latest = new Button
        {
            Style = S("IconButton"), Width = double.NaN, Height = 30, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Bottom,
            Margin = new Thickness(0, 0, 0, 10), Visibility = Visibility.Collapsed, ToolTip = "Back to the end of the conversation",
            Content = new Border
            {
                Background = B("surface-2Brush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(15), Padding = new Thickness(12, 4, 12, 4),
                Child = new TextBlock { Text = "Jump to latest  ↓", Style = S("Text12"), Foreground = B("textBrush") },
            },
        };
        latest.Click += (_, _) => JumpToLatest();
        // The timeline: your messages, newest first; a click loads the conversation from there.
        timelineFilter = new TextBox { Style = S("SearchBox"), Tag = "Filter your messages", Margin = new Thickness(0, 0, 0, 6) };
        System.Windows.Automation.AutomationProperties.SetName(timelineFilter, "Filter your messages");
        timelineFilter.TextChanged += (_, _) => RefreshTimeline();
        timelineCount = new TextBlock { Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(0, 0, 0, 6) };
        timelineList = TimelineList();
        var timelineHead = new TextBlock { Text = "Your messages", Style = S("Text13"), Foreground = B("textBrush"), FontWeight = FontWeights.SemiBold, Margin = new Thickness(0, 0, 0, 8) };
        var timelinePanel = new DockPanel { Margin = new Thickness(12, 12, 12, 10) };
        foreach (var top in new FrameworkElement[] { timelineHead, timelineFilter, timelineCount })
        {
            DockPanel.SetDock(top, Dock.Top);
            timelinePanel.Children.Add(top);
        }
        timelinePanel.Children.Add(timelineList);
        timelineCard = new Border
        {
            Width = 330, Visibility = Visibility.Collapsed, BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(14), Margin = new Thickness(0, 6, 18, 14),
            VerticalAlignment = VerticalAlignment.Top, HorizontalAlignment = HorizontalAlignment.Right, BorderBrush = B("borderBrush"), Background = B("surfaceBrush"),
            Effect = new System.Windows.Media.Effects.DropShadowEffect { BlurRadius = 24, ShadowDepth = 4, Opacity = 0.45, Color = Colors.Black },
            Child = timelinePanel,
        };
        // A selection in a message gets an "Add to chat" button: the selected text goes into the message box as a quote.
        var addButton = new Button { Style = S("IconButton"), Width = double.NaN, Content = new TextBlock { Text = "Add to chat", Style = S("Text12"), Margin = new Thickness(10, 0, 10, 0) } };
        var addPopup = new System.Windows.Controls.Primitives.Popup
        {
            StaysOpen = false, AllowsTransparency = true, PlacementTarget = rows, Placement = System.Windows.Controls.Primitives.PlacementMode.Relative,
            Child = new Border { Background = B("surfaceBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8), Padding = new Thickness(2), Child = addButton },
        };
        var picked = "";
        addButton.Click += (_, _) =>
        {
            addPopup.IsOpen = false;
            var quote = string.Join("\n", picked.Trim().Split('\n').Select(l => "> " + l.TrimEnd('\r'))) + "\n";
            input.Text = (input.Text.Length > 0 && !input.Text.EndsWith('\n') ? input.Text + "\n" : input.Text) + quote;
            input.Focus();
            input.CaretIndex = input.Text.Length;
        };
        rows.AddHandler(UIElement.MouseLeftButtonUpEvent, new MouseButtonEventHandler((_, e) =>
        {
            if (e.OriginalSource is not DependencyObject source) return;
            for (DependencyObject? at = source; at is not null; at = at is Visual or System.Windows.Media.Media3D.Visual3D ? VisualTreeHelper.GetParent(at) : LogicalTreeHelper.GetParent(at))
                if (at is RichTextBox box)
                {
                    picked = box.Selection.Text;
                    if (picked.Trim().Length == 0) return;
                    var where = e.GetPosition(rows);
                    addPopup.HorizontalOffset = Math.Max(0, where.X - 40);
                    addPopup.VerticalOffset = Math.Max(0, where.Y - 38);
                    addPopup.IsOpen = true;
                    return;
                }
        }), true);
        side.BorderBrush = B("borderBrush");
        side.Background = B("surfaceBrush");
        side.Child = new ScrollViewer { VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Content = sideRows };
        side.HorizontalAlignment = HorizontalAlignment.Right;
        side.Effect = new System.Windows.Media.Effects.DropShadowEffect { BlurRadius = 24, ShadowDepth = 4, Opacity = 0.45, Color = Colors.Black };
        var more = new Button
        {
            Style = S("IconButton"), Width = 28, Height = 28, ToolTip = "More",
            Content = new TextBlock { Text = "\uE712", FontFamily = new FontFamily("Segoe MDL2 Assets"), FontSize = 13, Foreground = B("mutedBrush") },
        };
        more.Click += (_, _) =>
        {
            var menu = ShellMenus.Build([new MenuSpec("normal", "Copy conversation", Action: "copy"), new MenuSpec("normal", "Copy session id", Action: "id")], _ => true, action =>
            {
                try
                {
                    Clipboard.SetText(action == "id" ? this.claudeSessionId : string.Join("\n\n", this.model.Items.Select(i => i switch
                    {
                        UserMessageItem u => "You: " + u.Text,
                        AssistantTextItem a => a.Text,
                        _ => "",
                    }).Where(t => t.Length > 0)));
                }
                catch (System.Runtime.InteropServices.COMException) { }
            });
            menu.PlacementTarget = more;
            menu.Placement = System.Windows.Controls.Primitives.PlacementMode.Bottom;
            menu.IsOpen = true;
        };
        var titleText = new TextBlock { Text = title(), Style = S("Text13"), Foreground = B("textBrush"), FontWeight = FontWeights.SemiBold, VerticalAlignment = VerticalAlignment.Center, TextTrimming = TextTrimming.CharacterEllipsis };
        var toggle = new Button
        {
            Style = S("IconButton"), Width = 28, Height = 28, ToolTip = "Scheduled tasks, changes, subagents and sources",
            Content = new TextBlock { Text = "\uE8A0", FontFamily = new FontFamily("Segoe MDL2 Assets"), FontSize = 13, Foreground = B("mutedBrush") },
        };
        System.Windows.Automation.AutomationProperties.SetName(toggle, "Side column");
        toggle.Click += (_, _) =>
        {
            sideOpen = !sideOpen;
            if (sideOpen) ShowTimeline(false);
            side.Visibility = sideOpen ? Visibility.Visible : Visibility.Collapsed;
            sideSignature = "";
            RefreshSide();
        };
        var timelineToggle = new Button
        {
            Style = S("IconButton"), Width = 28, Height = 28, ToolTip = "Timeline of your messages: jump to any point of the conversation",
            Content = new TextBlock { Text = "\uE81C", FontFamily = new FontFamily("Segoe MDL2 Assets"), FontSize = 13, Foreground = B("mutedBrush") },
        };
        System.Windows.Automation.AutomationProperties.SetName(timelineToggle, "Timeline");
        timelineToggle.Click += (_, _) => ShowTimeline(!timelineOpen);
        var header = new DockPanel { Margin = new Thickness(16, 6, 10, 2) };
        DockPanel.SetDock(toggle, Dock.Right);
        DockPanel.SetDock(timelineToggle, Dock.Right);
        DockPanel.SetDock(more, Dock.Right);
        header.Children.Add(toggle);
        header.Children.Add(timelineToggle);
        header.Children.Add(more);
        header.Children.Add(titleText);
        DockPanel.SetDock(header, Dock.Top);
        layout.Children.Add(header);
        // The card floats over the conversation (the conversation keeps its width and its scroll bar).
        var stage = new Grid();
        stage.Children.Add(scroll);
        stage.Children.Add(side);
        stage.Children.Add(timelineCard);
        stage.Children.Add(latest);
        stage.SizeChanged += (_, e) => side.MaxHeight = timelineCard.MaxHeight = Math.Max(120, e.NewSize.Height - 20);
        layout.Children.Add(stage);
        Child = layout;
        timer = new DispatcherTimer(TimeSpan.FromSeconds(1), DispatcherPriority.Background, (_, _) =>
        {
            Refresh(false);
            RefreshSide();
            UpdateWorking();
            RefreshPreview();
        }, Dispatcher);
        IsVisibleChanged += (_, _) =>
        {
            if (IsVisible)
            {
                ((TextBlock)mode.Content).Text = StateValues.PermissionLabel(permission()) + " " + Chevron;
                titleText.Text = title();
                ((TextBlock)modelChip.Content).Text = ModelNames.Label(model()) + " " + Chevron;
                side.Visibility = sideOpen && !timelineOpen ? Visibility.Visible : Visibility.Collapsed;
                Refresh(false);
                RefreshSide();
                UpdateWorking();
                RefreshPreview();
                timer.Start();
            }
            else timer.Stop();
        };
    }

    const string Chevron = "\u2304";

    /// <summary>A button with only an icon (the "+").</summary>
    static Button IconChip(string glyph, string tip) => new()
    {
        Style = S("IconButton"), Width = 30, Height = 30, ToolTip = tip, Margin = new Thickness(0, 0, 4, 0),
        Content = new TextBlock { Text = glyph, FontFamily = new FontFamily("Segoe MDL2 Assets"), FontSize = 14, Foreground = B("mutedBrush") },
    };

    /// <summary>The round send button (accent) and stop button (outlined), as in Codex.</summary>
    static Button Round(string glyph, string tip, bool accent) => new()
    {
        Style = S("IconButton"), Width = 32, Height = 32, ToolTip = tip, Margin = new Thickness(6, 0, 0, 0),
        Content = new Border
        {
            Width = 28, Height = 28, CornerRadius = new CornerRadius(14), Background = accent ? B("accentBrush") : B("surface-2Brush"),
            Child = new TextBlock
            {
                Text = glyph, FontFamily = new FontFamily("Segoe MDL2 Assets"), FontSize = 13, Foreground = accent ? B("accent-textBrush") : B("textBrush"),
                HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center,
            },
        },
    };

    static Button Chip(string text, string tip) => new()
    {
        Style = S("IconButton"), Width = double.NaN, MinWidth = 24, ToolTip = tip, Margin = new Thickness(0, 0, 4, 0),
        Content = new TextBlock { Text = text, Style = S("Text12"), Margin = new Thickness(8, 0, 8, 0) },
    };

    string? Find()
    {
        var id = claudeSessionId;
        if (pathFor != id && path is not null)
        {
            // Another conversation: read it from its start.
            path = null;
            index = new TranscriptIndex();
            indexWanted = false;
            attached = true;
            timelineSignature = "";
            if (start >= 0)
            {
                start = -1;
                ClearTurns();
            }
        }
        if (path is not null && File.Exists(path)) return path;
        pathFor = id;
        if (transcriptPath is not null)
        {
            var candidate = transcriptPath(id);
            return File.Exists(candidate) ? path = candidate : null;
        }
        if (providerOf() == "gemini") return path = Antigravity.TranscriptFile(id);
        try
        {
            var projects = Path.Combine(ClaudeRegistry.Home(), "projects");
            if (!Directory.Exists(projects)) return null;
            foreach (var dir in Directory.EnumerateDirectories(projects))
            {
                var candidate = Path.Combine(dir, claudeSessionId + ".jsonl");
                if (File.Exists(candidate)) return path = candidate;
            }
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        return null;
    }

    void Refresh(bool toEnd)
    {
        if (string.IsNullOrEmpty(claudeSessionId) || loadingEarlier) return;
        using var doing = UiWatchdog.Enter("the chat view's transcript");
        if (Find() is not { } file)
        {
            ShowNote("No transcript yet.");
            return;
        }
        UpdateIndex(file);
        // A window away from the end stays as it is; the timeline and "Jump to latest" still see what is added.
        if (!attached) return;
        TranscriptRead read;
        try
        {
            if (start < 0)
            {
                // First read: only the end of the transcript.
                long end;
                using (var stream = TranscriptHistory.Open(file)) end = LastLineEnd(stream);
                var lines = new List<string>();
                var first = -1L;
                end = TranscriptReader.Scan(file, Math.Max(0, end - (transcriptPath is null ? InitialTail : MaxWindow)), end, (at, line) =>
                {
                    if (first < 0) first = at;
                    lines.Add(System.Text.Encoding.UTF8.GetString(line));
                });
                start = first < 0 ? end : first;
                model = new TranscriptModel();
                read = new TranscriptRead(lines, end, false);
            }
            else read = TranscriptReader.Read(file, offset);
        }
        catch (IOException) { return; }
        if (read.WasReset)
        {
            // Rewritten (compaction): start again from its end.
            start = -1;
            ClearTurns();
            Refresh(toEnd);
            return;
        }
        offset = read.NewOffset;
        if (read.Lines.Count == 0 && (rendered.Count > 0 || note is not null)) return;
        // A long live session: while you are at the end, the window starts again from the last part instead of growing on.
        if (offset - start > MaxWindow && scroll.VerticalOffset >= scroll.ScrollableHeight - 24)
        {
            start = -1;
            ClearTurns();
            Refresh(true);
            return;
        }
        model.Append(read.Lines);
        Render(toEnd);
    }

    /// <summary>Brings the index up to the file's end (off the UI thread), once the timeline or a load has wanted it.</summary>
    async void UpdateIndex(string file)
    {
        if (!indexWanted || indexing) return;
        indexing = true;
        var building = index;
        try
        {
            var changed = await Task.Run(() => building.Extend(file));
            if (changed && ReferenceEquals(building, index)) RefreshTimeline();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        finally
        {
            indexing = false;
        }
        if (ReferenceEquals(building, index)) timelineCount.Text = TimelineCountText();
    }

    /// <summary>The offset after the last complete line (where the next tail read starts).</summary>
    static long LastLineEnd(Stream stream)
    {
        var length = stream.Length;
        var buffer = new byte[64 * 1024];
        for (var end = length; end > 0;)
        {
            var from = Math.Max(0, end - buffer.Length);
            stream.Seek(from, SeekOrigin.Begin);
            var n = stream.Read(buffer, 0, (int)(end - from));
            var at = Array.LastIndexOf(buffer, (byte)'\n', Math.Max(0, n - 1));
            if (n > 0 && at >= 0 && buffer[at] == (byte)'\n') return from + at + 1;
            end = from;
        }
        return 0;
    }

    void ShowNote(string text)
    {
        if (rendered.Count > 0) return;
        if (note is null)
        {
            note = Note(text);
            turnRows.Children.Add(note);
        }
        else note.Text = text;
    }

    void ClearTurns()
    {
        turnRows.Children.Clear();
        rendered.Clear();
        note = null;
    }

    /// <summary>A turn's state as drawn: it is drawn again only when this changes.</summary>
    static string Signature(List<ChatItem> turn, bool last)
    {
        var calls = CallsOf(turn).ToList();
        return $"{turn[0].Uuid ?? turn[0].Timestamp}|{turn.Count}|{turn[^1].Uuid}|{calls.Count}|{calls.Count(c => c.IsPending)}|{last}";
    }

    void Render(bool toEnd)
    {
        var atEnd = attached && (toEnd || scroll.VerticalOffset >= scroll.ScrollableHeight - 24);
        if (earlier is not null) earlier.Visibility = start > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (later is not null) later.Visibility = attached ? Visibility.Collapsed : Visibility.Visible;
        latest.Visibility = attached ? Visibility.Collapsed : Visibility.Visible;
        // The transcript also holds bookkeeping lines (file-history-snapshot, api-request, turn_duration ...): not rows.
        List<ChatItem> items = [.. model.Items.Where(i => i is not UnknownItem && i is not SystemNoticeItem { Bare: true }
            && !(i is UserMessageItem { Text: var t } && t.StartsWith("[Image: source:", StringComparison.Ordinal)))];
        var turns = new List<List<ChatItem>>();
        foreach (var item in items)
        {
            if (item is UserMessageItem || turns.Count == 0) turns.Add([]);
            turns[^1].Add(item);
        }
        if (turns.Count == 0)
        {
            ClearTurns();
            ShowNote("The transcript is empty.");
        }
        else
        {
            if (note is not null)
            {
                turnRows.Children.Remove(note);
                note = null;
            }
            // The last turn of a window away from the end is not the live one.
            var signatures = turns.Select((turn, n) => Signature(turn, attached && n == turns.Count - 1)).ToList();
            var same = 0;
            while (same < rendered.Count && same < turns.Count && rendered[same].Signature == signatures[same]) same++;
            for (var k = rendered.Count - 1; k >= same; k--)
            {
                turnRows.Children.Remove(rendered[k].Panel);
                rendered.RemoveAt(k);
            }
            for (var n = same; n < turns.Count; n++)
            {
                var panel = new StackPanel();
                AddTurn(panel, turns[n], attached && n == turns.Count - 1);
                turnRows.Children.Add(panel);
                rendered.Add((signatures[n], panel));
            }
        }
        ShowPending(false);
        if (atEnd) scroll.ScrollToEnd();
    }

    /// <summary>Loads Chunk more before the window (whole turns where the index knows them), letting go of its far end when
    /// it gets over MaxWindow, and keeps the view where it was.</summary>
    void LoadEarlier()
    {
        if (loadingEarlier || start <= 0) return;
        indexWanted = true;
        var from = index.TurnAtOrBefore(start - Chunk) ?? Math.Max(0, start - Chunk);
        var to = attached ? long.MaxValue : offset;
        if (Math.Min(to, offset) - from > MaxWindow && index.TurnAtOrAfter(from + MaxWindow) is { } cut && cut > start && cut < offset) to = cut;
        _ = LoadWindow(from, to, Placement.Keep);
    }

    /// <summary>Loads Chunk more after a window away from the end (up to the end, which attaches it again), letting go of
    /// its start when it gets over MaxWindow, and keeps the view where it was.</summary>
    void LoadLater()
    {
        if (loadingEarlier || attached || path is not { } file) return;
        indexWanted = true;
        long length;
        try { length = TranscriptHistory.Length(file); }
        catch (IOException) { return; }
        // Up to the next turn a chunk on (or a chunk on while the index has not got there yet), or the end.
        var to = index.Scanned < offset + Chunk && offset + Chunk < length ? offset + Chunk
            : index.TurnAtOrAfter(offset + Chunk) is { } next && next < length ? next : long.MaxValue;
        var from = start;
        var end = Math.Min(to, length);
        if (end - from > MaxWindow && index.TurnAtOrAfter(end - MaxWindow) is { } cut && cut > start && cut < offset) from = cut;
        _ = LoadWindow(from, to, Placement.Keep);
    }

    /// <summary>The timeline's jump: the conversation from that message on (about two chunks), that message at the top.</summary>
    void JumpTo(long mark)
    {
        if (loadingEarlier) return;
        var to = index.TurnAtOrAfter(mark + 2L * Chunk) is { } next && path is { } file && next < TranscriptHistory.Length(file) ? next : long.MaxValue;
        _ = LoadWindow(mark, to, Placement.First);
    }

    /// <summary>Back to the end of the conversation, as the view opens.</summary>
    void JumpToLatest()
    {
        if (loadingEarlier) return;
        attached = true;
        start = -1;
        ClearTurns();
        Refresh(true);
    }

    enum Placement { Keep, First }

    /// <summary>Loads the window [from, to) (to the end of the file for long.MaxValue) off the UI thread and draws it; the
    /// view keeps the turn it showed at the top where it was, or shows the window's first turn at the top.</summary>
    async Task LoadWindow(long from, long to, Placement placement)
    {
        if (loadingEarlier || path is not { } file) return;
        loadingEarlier = true;
        try
        {
            var anchor = placement == Placement.Keep ? Anchor() : null;
            var fromBottom = scroll.ExtentHeight - scroll.VerticalOffset;
            var (fresh, first, end, tail) = await Task.Run(() =>
            {
                var lines = new List<string>();
                var firstAt = -1L;
                var endAt = TranscriptReader.Scan(file, from, to, (lineAt, line) =>
                {
                    if (firstAt < 0) firstAt = lineAt;
                    lines.Add(System.Text.Encoding.UTF8.GetString(line));
                });
                var loaded = new TranscriptModel();
                loaded.Append(lines);
                long tailAt;
                using (var stream = TranscriptHistory.Open(file)) tailAt = LastLineEnd(stream);
                return (loaded, firstAt < 0 ? endAt : firstAt, endAt, tailAt);
            });
            if (!ReferenceEquals(path, file)) return; // another conversation meanwhile
            model = fresh;
            start = first;
            offset = end;
            attached = end >= tail;
            ClearTurns();
            Render(false);
            scroll.UpdateLayout();
            if (anchor is { } keep && rendered.FindIndex(r => TurnKey(r.Signature) == keep.Key) is var found and >= 0)
                scroll.ScrollToVerticalOffset(scroll.VerticalOffset + Top(rendered[found].Panel) - keep.Y);
            else if (placement == Placement.Keep)
                scroll.ScrollToVerticalOffset(Math.Max(0, scroll.ExtentHeight - fromBottom));
            else if (placement == Placement.First && rendered.Count > 0)
                scroll.ScrollToVerticalOffset(Math.Max(0, scroll.VerticalOffset + Top(rendered[0].Panel) - 8));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
        }
        finally
        {
            loadingEarlier = false;
        }
    }

    static string TurnKey(string signature) => signature[..Math.Max(0, signature.IndexOf('|'))];

    /// <summary>Where a drawn turn's top is, from the top of the visible part of the conversation.</summary>
    double Top(FrameworkElement panel) => panel.TransformToAncestor(scroll).Transform(new Point(0, 0)).Y;

    /// <summary>The first turn on screen and where its top is (to keep it there when the window changes). The window's first
    /// turn may be cut (it may start inside a turn), and is drawn again whole, so the next one is taken when it is on screen too.</summary>
    (string Key, double Y)? Anchor()
    {
        for (var n = 0; n < rendered.Count; n++)
        {
            var panel = rendered[n].Panel;
            if (!panel.IsVisible || Top(panel) + panel.ActualHeight <= 0) continue;
            if (n == 0 && rendered.Count > 1 && Top(rendered[1].Panel) < scroll.ViewportHeight) n = 1;
            return (TurnKey(rendered[n].Signature), Top(rendered[n].Panel));
        }
        return null;
    }

    void Sent(string text, int baseline)
    {
        // RepoMap returns a local result, never a user row in the transcript.
        // Other slash inputs can be skills or model prompts; don't hide those.
        if (transcriptPath is null || !(text == "/repomap" || text.StartsWith("/repomap ", StringComparison.Ordinal)))
            pending.Add((text, baseline, DateTime.UtcNow));
        Refresh(true);
        ShowPending(true);
        RefreshPreview();
    }

    void ShowPending(bool toEnd)
    {
        if (pendingView is not null) rows.Children.Remove(pendingView);
        pendingView = null;
        pending.RemoveAll(m => DateTime.UtcNow - m.At > TimeSpan.FromMinutes(2)
            || model.Items.Count(i => i is UserMessageItem u && u.Text.Trim() == m.Text) > m.Baseline);
        if (pending.Count == 0) return;
        var view = new StackPanel();
        foreach (var message in pending)
        {
            var column = new StackPanel { Margin = new Thickness(60, 12, 16, 8), Opacity = 0.6 };
            column.Children.Add(new Border
            {
                Background = B("surfaceBrush"), CornerRadius = new CornerRadius(14), Padding = new Thickness(14, 9, 14, 9), HorizontalAlignment = HorizontalAlignment.Right,
                Child = Plain(message.Text, "textBrush"),
            });
            column.Children.Add(new TextBlock
            {
                Text = "Waiting for the session…", Style = S("Text12"), Foreground = B("mutedBrush"), HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 4, 4, 0),
            });
            view.Children.Add(column);
        }
        pendingView = view;
        if (preview.Parent is null) rows.Children.Add(view);
        else rows.Children.Insert(rows.Children.IndexOf(preview), view);
        if (toEnd) scroll.ScrollToEnd();
    }

    void RefreshPreview()
    {
        if (livePreview is null) return;
        // Deltas are bounded by ShellController and local results by the host. A
        // second tail cut here hid the header and highest-ranked RepoMap files.
        var text = attached ? livePreview() : "";
        if (text == preview.Text) return;
        var atEnd = attached && scroll.VerticalOffset >= scroll.ScrollableHeight - 24;
        preview.Text = text;
        preview.Visibility = text.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
        if (!atEnd) return;
        // Follow streaming output, but start a completed local result at its header.
        if (text.Length != 0 && sessionStatus() == "idle")
        {
            scroll.UpdateLayout();
            scroll.ScrollToVerticalOffset(preview.TranslatePoint(new Point(), rows).Y);
        }
        else scroll.ScrollToEnd();
    }

    // Static --diag-capture fixture. No session, transcript, credentials or provider.
    internal static async Task CaptureRepoMapAsync(string dir)
    {
        const string header = "Repository map: 2 files ranked (2 total) | Tokens: 3100 | Time: 12ms | Cache hit: false";
        var result = header + "\n\nfocus.rs:\n  1│pub fn Orbit() {}\n\nmany.py:\n" +
            string.Join("\n", Enumerable.Range(1, 340).Select(i => $"  {i}│def example_{i}(): pass"));
        var local = "";
        var chat = new ChatView(() => "", _ => Task.FromResult(false), () => "Default", _ => { },
            () => [], () => "codexplan", () => { }, null, () => "Repository map", () => "chatgpt",
            () => "idle", null, transcriptPath: _ => "", livePreview: () => local);
        using var popup = DiagCapture.Host(chat);
        await chat.Dispatcher.InvokeAsync(chat.UpdateLayout, DispatcherPriority.ApplicationIdle);
        chat.Sent("/repomap --tokens 8192 --focus-symbols Orbit", 0);
        local = result;
        chat.RefreshPreview();
        await chat.Dispatcher.InvokeAsync(chat.UpdateLayout, DispatcherPriority.ApplicationIdle);
        var view = chat.scroll;
        if (chat.pendingView is not null || chat.preview.Text != result || !chat.preview.IsVisible ||
            view.ViewportHeight <= 0 || view.ScrollableHeight <= 0 || chat.preview.TranslatePoint(new Point(), view).Y < -1)
            throw new InvalidOperationException("RepoMap lost its header, left a pending message or did not render.");
        DiagCapture.Save(popup, chat, dir, "agent-repomap-first");
        view.ScrollToEnd();
        await chat.Dispatcher.InvokeAsync(chat.UpdateLayout, DispatcherPriority.ApplicationIdle);
        if (view.VerticalOffset < view.ScrollableHeight - 1)
            throw new InvalidOperationException("Cannot reach the last RepoMap entry.");
        DiagCapture.Save(popup, chat, dir, "agent-repomap-last");
        chat.timer.Stop();
    }

    /// <summary>The clipboard's image saved as a file (the way a pasted image reaches the terminal), or null.</summary>
    static string? PasteImage()
    {
        try
        {
            var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
            encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(Clipboard.GetImage()));
            using var buffer = new MemoryStream();
            encoder.Save(buffer);
            return Drops.Save("clipboard.png", buffer.ToArray());
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or NotSupportedException or System.Runtime.InteropServices.COMException or ArgumentNullException)
        {
            return null;
        }
    }

    /// <summary>The model is working while the session says it is busy (without a status: while the last thing in the transcript
    /// is your message, a thought or a call still waiting for its result, and the file changed in the last ten minutes). Then
    /// the Stop button shows. A session waiting for you shows the bar that sends you to the terminal. It also keeps the sent
    /// messages for the Up key.</summary>
    void UpdateWorking()
    {
        // A window away from the end says nothing about now (nor about your last messages, for the Up key).
        IReadOnlyList<ChatItem> items = attached ? model.Items : [];
        if (attached) history.Clear();
        foreach (var item in items)
            if (item is UserMessageItem u && InjectedMessage.Parse(u.Text) is null && !u.Text.StartsWith("[Request interrupted", StringComparison.Ordinal) && u.Text != "[image]") history.Add(u.Text);
        var working = items.Count > 0 && items[^1] switch
        {
            UserMessageItem u => InjectedMessage.Parse(u.Text) is not null || !u.Text.StartsWith("[Request interrupted", StringComparison.Ordinal),
            ThinkingItem => true,
            ToolGroupItem g => g.Calls.Any(c => c.IsPending),
            _ => false,
        };
        var now = sessionStatus();
        if (transcriptPath is not null)
        {
            stopButton.Visibility = now == "busy" ? Visibility.Visible : Visibility.Collapsed;
            return;
        }
        waitingBar.Visibility = now == "waiting" ? Visibility.Visible : Visibility.Collapsed;
        if (now == "busy") working = true;
        else if (now is "idle" or "scheduled" or "waiting" or "background" or "ended" or "error" or "starting" or "detached") working = false;
        else if (working && path is not null)
            try { working = DateTime.UtcNow - File.GetLastWriteTimeUtc(path) < TimeSpan.FromMinutes(10); }
            catch (IOException) { working = false; }
        stopButton.Visibility = working ? Visibility.Visible : Visibility.Collapsed;
    }

    // ---------- the timeline ----------

    void ShowTimeline(bool show)
    {
        timelineOpen = show;
        timelineCard.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
        side.Visibility = sideOpen && !show ? Visibility.Visible : Visibility.Collapsed;
        if (!show) return;
        indexWanted = true;
        timelineSignature = "";
        RefreshTimeline();
        if (path is { } file) UpdateIndex(file);
        timelineFilter.Focus();
    }

    string TimelineCountText()
    {
        var mine = index.Marks.Count(m => m.Mine);
        var reading = indexing || path is { } file && File.Exists(file) && index.Scanned < TranscriptHistory.Length(file) - 1;
        return (mine == 1 ? "1 message" : $"{mine} messages") + (reading ? " so far, reading the conversation…" : "");
    }

    /// <summary>The timeline's rows (your messages that match the filter, newest first), rebuilt when they changed.</summary>
    void RefreshTimeline()
    {
        if (!timelineOpen) return;
        var marks = index.Marks;
        var filter = timelineFilter.Text.Trim();
        var signature = $"{marks.Count}|{(marks.Count > 0 ? marks[^1].Offset : 0)}|{filter}";
        if (signature == timelineSignature) return;
        timelineSignature = signature;
        var culture = CultureInfo.CurrentCulture;
        var today = DateTime.Today;
        List<TimelineRow> list = [.. marks.Where(m => m.Mine && (filter.Length == 0 || m.Text.Contains(filter, StringComparison.CurrentCultureIgnoreCase)))
            .Reverse()
            .Select(m => new TimelineRow(m.At is { } at ? (at.LocalDateTime.Date == today ? "Today " : at.LocalDateTime.Date == today.AddDays(-1) ? "Yesterday " : at.LocalDateTime.ToString("ddd d MMM ", culture)) + at.LocalDateTime.ToString("HH:mm", culture) : "", m.Text, m.Offset))];
        timelineList.ItemsSource = list;
        timelineCount.Text = TimelineCountText();
    }

    /// <summary>The timeline's list: only the rows on screen exist (a virtualizing list), a click or Enter jumps there.</summary>
    ListBox TimelineList()
    {
        var when = new FrameworkElementFactory(typeof(TextBlock));
        when.SetBinding(TextBlock.TextProperty, new System.Windows.Data.Binding(nameof(TimelineRow.When)));
        when.SetValue(StyleProperty, S("Text12"));
        when.SetValue(TextBlock.ForegroundProperty, B("mutedBrush"));
        var text = new FrameworkElementFactory(typeof(TextBlock));
        text.SetBinding(TextBlock.TextProperty, new System.Windows.Data.Binding(nameof(TimelineRow.Text)));
        text.SetValue(StyleProperty, S("Text13"));
        text.SetValue(TextBlock.ForegroundProperty, B("textBrush"));
        text.SetValue(TextBlock.TextWrappingProperty, TextWrapping.Wrap);
        text.SetValue(TextBlock.TextTrimmingProperty, TextTrimming.CharacterEllipsis);
        text.SetValue(MaxHeightProperty, 38.0);
        var row = new FrameworkElementFactory(typeof(StackPanel));
        row.SetValue(MarginProperty, new Thickness(8, 6, 8, 6));
        row.AppendChild(when);
        row.AppendChild(text);

        var frame = new FrameworkElementFactory(typeof(Border), "Frame");
        frame.SetValue(Border.CornerRadiusProperty, new CornerRadius(8));
        frame.SetValue(Border.BackgroundProperty, Brushes.Transparent);
        frame.AppendChild(new FrameworkElementFactory(typeof(ContentPresenter)));
        var template = new ControlTemplate(typeof(ListBoxItem)) { VisualTree = frame };
        foreach (var property in new[] { IsMouseOverProperty, ListBoxItem.IsSelectedProperty })
        {
            var highlight = new Trigger { Property = property, Value = true };
            highlight.Setters.Add(new Setter(Border.BackgroundProperty, B("surface-2Brush"), "Frame"));
            template.Triggers.Add(highlight);
        }
        var container = new Style(typeof(ListBoxItem));
        container.Setters.Add(new Setter(Control.TemplateProperty, template));
        container.Setters.Add(new Setter(CursorProperty, Cursors.Hand));
        container.Setters.Add(new EventSetter(MouseLeftButtonUpEvent, new MouseButtonEventHandler((sender, _) =>
        {
            if (sender is ListBoxItem { DataContext: TimelineRow picked }) JumpTo(picked.Offset);
        })));
        container.Setters.Add(new EventSetter(KeyDownEvent, new KeyEventHandler((sender, e) =>
        {
            if (e.Key == Key.Enter && sender is ListBoxItem { DataContext: TimelineRow picked })
            {
                e.Handled = true;
                JumpTo(picked.Offset);
            }
        })));
        var list = new ListBox
        {
            Background = Brushes.Transparent, BorderThickness = new Thickness(0), Foreground = B("textBrush"),
            ItemTemplate = new DataTemplate { VisualTree = row }, ItemContainerStyle = container,
        };
        ScrollViewer.SetHorizontalScrollBarVisibility(list, ScrollBarVisibility.Disabled);
        VirtualizingPanel.SetIsVirtualizing(list, true);
        VirtualizingPanel.SetVirtualizationMode(list, VirtualizationMode.Recycling);
        System.Windows.Automation.AutomationProperties.SetName(list, "Your messages");
        return list;
    }

    // ---------- the side column ----------

    static readonly string[] EditTools = ["Edit", "MultiEdit", "NotebookEdit"];

    /// <summary>The column at the right (as Codex's): this thread's scheduled tasks, the files it changed and wrote, its
    /// subagents and the links and files it looked at. Built from the transcript's tool calls; rebuilt only when they changed.</summary>
    void RefreshSide()
    {
        if (!sideOpen) return;
        var calls = CallsOf(model.Items).ToList();
        var tasks = scheduled();
        var changed = calls.Where(c => EditTools.Contains(c.Name)).Select(c => c.Summary).Where(s => s.Length > 0).Distinct().ToList();
        var written = calls.Where(c => c.Name == "Write").Select(c => c.Summary).Where(s => s.Length > 0).Distinct().ToList();
        var agents = calls.Where(c => c.Name is "Task" or "Agent").ToList();
        var sources = calls.Where(c => c.Name is "WebFetch" or "WebSearch" or "Read").Select(c => (c.Name == "WebSearch" ? "search: " : "") + c.Summary)
            .Where(s => s.Length > 0).Distinct().ToList();
        var signature = string.Join('\u0001', tasks.Select(t => t.Name + t.Detail)) + '\u0002' + string.Join('\u0001', changed) + '\u0002' + string.Join('\u0001', written)
            + '\u0002' + string.Join('\u0001', agents.Select(a => a.Summary + (a.IsPending ? "…" : a.IsError ? "!" : "✓"))) + '\u0002' + string.Join('\u0001', sources) + '\u0002' + string.Join(',', sideAll);
        if (signature == sideSignature) return;
        sideSignature = signature;
        sideRows.Children.Clear();
        SideSection("scheduled", "Scheduled", tasks.Select(t => (t.Name + " · " + t.Detail, t.Name + Environment.NewLine + t.Detail)).ToList(), "");
        SideSection("changes", "Changes", changed.Select(f => (System.IO.Path.GetFileName(f), f)).ToList(), "");
        if (written.Count == 0)
        {
            sideRows.Children.Add(new TextBlock { Text = "Outputs", Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(0, 14, 0, 6) });
            sideRows.Children.Add(new TextBlock { Text = "Files the session writes show here", Style = S("Text12"), Foreground = B("mutedBrush"), Opacity = 0.7, Margin = new Thickness(0, 2, 0, 2) });
        }
        else SideSection("outputs", "Outputs", written.Select(f => (System.IO.Path.GetFileName(f), f)).ToList(), "");
        var done = agents.Count(a => !a.IsPending);
        SideSection("agents", "Subagents", agents.Select(a => ((a.IsPending ? "… " : a.IsError ? "✕ " : "✓ ") + a.Summary, a.Summary)).ToList(), done > 0 ? $"{done} done" : "");
        SideSection("sources", "Sources", sources.Select(s => (System.IO.Path.GetFileName(s).Length > 0 && !s.StartsWith("search: ") && !s.Contains("://") ? System.IO.Path.GetFileName(s) : s, s)).ToList(), "");
        if (sideRows.Children.Count == 0) sideRows.Children.Add(Note("Nothing yet."));
    }

    static string GlyphOf(string key) => key switch
    {
        "scheduled" => "\uE121",
        "changes" => "\uE70F",
        "outputs" => "\uE8A5",
        "agents" => "\uE77B",
        _ => "\uE774",
    };

    void SideSection(string key, string title, List<(string Name, string Detail)> items, string count)
    {
        if (items.Count == 0) return;
        var head = new DockPanel { Margin = new Thickness(0, 14, 0, 6) };
        if (count.Length > 0)
        {
            var right = new TextBlock { Text = count, Style = S("Text12"), Foreground = B("mutedBrush") };
            DockPanel.SetDock(right, Dock.Right);
            head.Children.Add(right);
        }
        head.Children.Add(new TextBlock { Text = title, Style = S("Text12"), Foreground = B("mutedBrush") });
        sideRows.Children.Add(head);
        var all = sideAll.Contains(key);
        foreach (var (name, detail) in items.Take(all ? 200 : 5))
        {
            var row = new DockPanel { Margin = new Thickness(0, 4, 0, 4), ToolTip = TasksDialog.Tip(detail) };
            var glyph = new TextBlock { Text = GlyphOf(key), FontFamily = new FontFamily("Segoe MDL2 Assets"), FontSize = 13, Foreground = B("mutedBrush"), Width = 22, VerticalAlignment = VerticalAlignment.Center };
            DockPanel.SetDock(glyph, Dock.Left);
            row.Children.Add(glyph);
            row.Children.Add(new TextBlock { Text = name, Style = S("Text13"), Foreground = B("textBrush"), TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center });
            sideRows.Children.Add(row);
        }
        if (items.Count > 5)
        {
            var more = new TextBlock
            {
                Text = all ? "Show less" : "View all", Style = S("Text12"), Foreground = B("mutedBrush"), Cursor = Cursors.Hand,
                Margin = new Thickness(0, 4, 0, 2), Background = Brushes.Transparent,
            };
            more.MouseLeftButtonUp += (_, _) =>
            {
                if (!sideAll.Remove(key)) sideAll.Add(key);
                sideSignature = "";
                RefreshSide();
            };
            sideRows.Children.Add(more);
        }
    }

    void AddTurn(Panel target, List<ChatItem> turn, bool last)
    {
        List<ChatItem> rest = turn;
        if (turn[0] is UserMessageItem user)
        {
            target.Children.Add(Bubble(user));
            rest = turn.GetRange(1, turn.Count - 1);
        }
        var finalText = rest.OfType<AssistantTextItem>().LastOrDefault();
        List<ChatItem> work = [.. rest.Where(i => !ReferenceEquals(i, finalText))];
        var turnKey = turn[0].Uuid ?? turn[0].Timestamp ?? "";
        // The newest turn shows its steps as they are; older turns fold them under "Worked for …".
        if (work.Count > 0 && last)
        {
            foreach (var item in work) target.Children.Add(Row(item));
        }
        else if (work.Count > 0)
        {
            List<ChatItem> timed = [.. work];
            if (finalText is not null) timed.Add(finalText);
            target.Children.Add(Fold("turn:" + turnKey, "Worked" + Duration(timed), () =>
            {
                var inner = new StackPanel();
                foreach (var item in work) inner.Children.Add(Row(item));
                return inner;
            }));
        }
        if (finalText is not null) target.Children.Add(new Border { Margin = new Thickness(0, 8, 16, 8), Child = new StackPanel { Children = { Markdown(finalText.Text), MetaRow(null, finalText.Text, HorizontalAlignment.Left) } }, ContextMenu = ForkMenu(finalText.Uuid, false) });
        var edited = new List<string>();
        var counts = new Dictionary<string, (int Added, int Removed)>();
        foreach (var call in CallsOf(rest))
            if (call.Name is "Edit" or "Write" or "MultiEdit" or "NotebookEdit")
            {
                if (!edited.Contains(call.Summary)) edited.Add(call.Summary);
                var (added, removed) = counts.GetValueOrDefault(call.Summary);
                counts[call.Summary] = (added + call.Diff.Count(l => l.StartsWith('+')), removed + call.Diff.Count(l => l.StartsWith('-')));
            }
        if (edited.Count > 0 && finalText is not null) target.Children.Add(FilesCard(edited, "turnfiles:" + turnKey, counts));
    }

    static IEnumerable<ToolCallItem> CallsOf(IEnumerable<ChatItem> items)
    {
        foreach (var item in items)
        {
            if (item is ToolGroupItem group) foreach (var call in group.Calls) yield return call;
            else if (item is ToolCallItem single) yield return single;
        }
    }

    static string Duration(IEnumerable<ChatItem> items)
    {
        var times = new List<DateTimeOffset>();
        foreach (var item in items)
            if (DateTimeOffset.TryParse(item.Timestamp, CultureInfo.InvariantCulture, DateTimeStyles.None, out var t)) times.Add(t);
        if (times.Count < 2) return "";
        var span = times.Max() - times.Min();
        return " for " + (span.TotalHours >= 1 ? $"{(int)span.TotalHours}h {span.Minutes}m {span.Seconds}s" : span.TotalMinutes >= 1 ? $"{span.Minutes}m {span.Seconds}s" : $"{Math.Max(1, (int)span.TotalSeconds)}s");
    }

    UIElement Row(ChatItem item) => item switch
    {
        UserMessageItem u => Bubble(u),
        AssistantTextItem a => new Border { Margin = new Thickness(0, 6, 16, 6), Child = Markdown(a.Text) },
        ThinkingItem t => new Border { Margin = new Thickness(0, 6, 16, 6), Child = Markdown(t.Text) },
        ToolGroupItem { Calls.Count: 1 } g => Call(g.Calls[0]),
        ToolGroupItem g => Fold("group:" + g.Uuid + g.Label, g.Label, () =>
        {
            var inner = new StackPanel { Margin = new Thickness(14, 0, 0, 0) };
            foreach (var call in g.Calls) inner.Children.Add(Call(call));
            return inner;
        }, step: true, glyph: KindOf(g.Calls[0].Name).Glyph, tint: B("mutedBrush")),
        ToolCallItem c => Call(c),
        CompactionItem => IconLine("\uE895", "Context automatically compacted"),
        SystemNoticeItem s => Note(s.Text),
        _ => new Border(),
    };

    /// <summary>What a scheduled task or another session put into the thread: a bubble on the right like yours, folded to its
    /// title, with "Sent by …" under it (as Codex shows a scheduled run). A background task's notice is one muted line.</summary>
    UIElement Injected(UserMessageItem user, InjectedMessage message)
    {
        if (message.Body.Length == 0)
            return new TextBlock { Text = "↩ " + message.Title, Style = S("Text12"), Foreground = B("mutedBrush"), TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 6, 60, 6) };
        const string TaskPrefix = "Scheduled task: ", From = "Message from ";
        var (head, by) = message.Title.StartsWith(TaskPrefix, StringComparison.Ordinal) ? (message.Title[TaskPrefix.Length..], "Sent by scheduled task")
            : message.Title.StartsWith(From, StringComparison.Ordinal) ? (message.Title, "Sent by " + message.Title[From.Length..])
            : (message.Title, "");
        var bubble = new Border
        {
            Background = B("surfaceBrush"), CornerRadius = new CornerRadius(14), Padding = new Thickness(14, 9, 14, 9), HorizontalAlignment = HorizontalAlignment.Right,
            ContextMenu = ForkMenu(user.Uuid, true),
            Child = Fold("injected:" + user.Uuid, head, () => new Border { Margin = new Thickness(0, 4, 0, 2), Child = Markdown(message.Body) }),
        };
        var column = new StackPanel { Margin = new Thickness(60, 12, 16, 8) };
        column.Children.Add(bubble);
        if (by.Length > 0)
            column.Children.Add(new TextBlock { Text = by, Style = S("Text12"), Foreground = B("mutedBrush"), HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 4, 4, 0) });
        return column;
    }

    /// <summary>Right-click menu to continue the conversation as a new thread from this message (before it) or this answer (after it).</summary>
    ContextMenu? ForkMenu(string? uuid, bool before)
    {
        if (uuid is null || fork is not { } forkMessage) return null;
        var item = new MenuItem { Header = before ? "Fork a new thread from before this message" : "Fork a new thread from here" };
        item.Click += (_, _) => forkMessage(uuid, before);
        var menu = new ContextMenu();
        menu.Items.Add(item);
        return menu;
    }

    UIElement Bubble(UserMessageItem user)
    {
        if (InjectedMessage.Parse(user.Text) is { } injected) return Injected(user, injected);
        var inner = new StackPanel { ContextMenu = ForkMenu(user.Uuid, true) };
        for (int i = 0; i < Math.Min(20, user.Images.Count); i++)
        {
            var image = Picture(user.Images[i], user.MovedImages?.Contains(i) == true);
            inner.Children.Add(image is null ? Plain("[Image preview unavailable]", "mutedBrush") : image);
        }
        if (user.Images.Count > 20) inner.Children.Add(Plain($"[{user.Images.Count - 20} more images]", "mutedBrush"));
        var text = string.Join("\n", user.Text.Split('\n').Where(l => l != "[image]" && !System.Text.RegularExpressions.Regex.IsMatch(l.Trim(), @"^\[Image #\d+\]$"))).Trim();
        if (text.Length > 0)
        {
            var body = Plain(text, "textBrush");
            inner.Children.Add(body);
            // Long messages are shown in part, like Codex's "Show more".
            if (text.Length > 420 || text.Count(c => c == '\n') > 5)
            {
                var key = "more:" + (user.Uuid ?? text.GetHashCode().ToString());
                var link = new TextBlock { Style = S("Text12"), Foreground = B("mutedBrush"), Cursor = Cursors.Hand, Margin = new Thickness(0, 6, 0, 0), Background = Brushes.Transparent };
                void Apply(bool full)
                {
                    ((FrameworkElement)body).MaxHeight = full ? double.PositiveInfinity : 96;
                    ((FrameworkElement)body).ClipToBounds = !full;
                    link.Text = full ? "Show less ⌃" : "Show more ⌄";
                }
                link.MouseLeftButtonUp += (_, _) =>
                {
                    open[key] = !(open.TryGetValue(key, out var was) && was);
                    Apply(open[key]);
                };
                Apply(open.TryGetValue(key, out var shown) && shown);
                inner.Children.Add(link);
            }
        }
        var bubble = new Border
        {
            Background = B("surfaceBrush"), CornerRadius = new CornerRadius(14), Padding = new Thickness(14, 9, 14, 9),
            HorizontalAlignment = HorizontalAlignment.Right, Child = inner,
        };
        var column = new StackPanel { Margin = new Thickness(60, 12, 16, 8) };
        column.Children.Add(bubble);
        column.Children.Add(MetaRow(user.Timestamp, text, HorizontalAlignment.Right));
        return column;
    }

    /// <summary>The small row under a message: its time and a button that copies its text.</summary>
    static UIElement MetaRow(string? timestamp, string copyText, HorizontalAlignment side)
    {
        var row = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = side, Margin = new Thickness(0, 4, 4, 0) };
        if (side == HorizontalAlignment.Right && DateTimeOffset.TryParse(timestamp, CultureInfo.InvariantCulture, DateTimeStyles.None, out var at))
            row.Children.Add(new TextBlock { Text = at.ToLocalTime().ToString("t", CultureInfo.CurrentCulture), Style = S("Text12"), Foreground = B("mutedBrush"), VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 8, 0) });
        var copy = new Button
        {
            Style = S("IconButton"), Width = 24, Height = 22, ToolTip = "Copy",
            Content = new TextBlock { Text = "\uE8C8", FontFamily = new FontFamily("Segoe MDL2 Assets"), FontSize = 12, Foreground = B("mutedBrush") },
        };
        copy.Click += (_, _) =>
        {
            try { Clipboard.SetText(copyText); }
            catch (System.Runtime.InteropServices.COMException) { }
        };
        row.Children.Add(copy);
        return row;
    }

    static bool IsRaster(ReadOnlySpan<byte> bytes) => bytes is [137, 80, 78, 71, 13, 10, 26, 10, ..] or [255, 216, 255, ..]
        || bytes.StartsWith("GIF87a"u8) || bytes.StartsWith("GIF89a"u8)
        || (bytes.Length >= 12 && bytes.StartsWith("RIFF"u8) && bytes[8..].StartsWith("WEBP"u8));

    static Image? Picture(string base64OrFile, bool moved)
    {
        try
        {
            var bytes = moved ? File.ReadAllBytes(base64OrFile) : Convert.FromBase64String(base64OrFile);
            if (!IsRaster(bytes)) return null;
            using var stream = new MemoryStream(bytes);
            var frame = System.Windows.Media.Imaging.BitmapFrame.Create(stream, System.Windows.Media.Imaging.BitmapCreateOptions.DelayCreation, System.Windows.Media.Imaging.BitmapCacheOption.None);
            if ((long)frame.PixelWidth * frame.PixelHeight > 16000000) return null;
            var bitmap = new System.Windows.Media.Imaging.BitmapImage();
            bitmap.BeginInit();
            bitmap.CacheOption = System.Windows.Media.Imaging.BitmapCacheOption.OnLoad;
            if (frame.PixelWidth > 1280 || frame.PixelHeight > 1280)
            {
                if (frame.PixelWidth > frame.PixelHeight) bitmap.DecodePixelWidth = 1280;
                else bitmap.DecodePixelHeight = 1280;
            }
            bitmap.StreamSource = new MemoryStream(bytes);
            bitmap.EndInit();
            bitmap.Freeze();
            var image = new Image
            {
                Source = bitmap, MaxHeight = 260, Stretch = Stretch.Uniform, HorizontalAlignment = HorizontalAlignment.Left, Margin = new Thickness(0, 0, 0, 6),
                Cursor = Cursors.Hand, ToolTip = "Click to enlarge",
            };
            image.MouseLeftButtonUp += (_, _) => ImageViewer.Open(image, bitmap);
            return image;
        }
        catch (Exception error) when (error is FormatException or NotSupportedException or IOException or UnauthorizedAccessException or ArgumentException or InvalidOperationException or System.Runtime.InteropServices.COMException or OverflowException)
        {
            return null;
        }
    }

    // One tint and one icon per kind of event: commands green, reading and searching blue, edits amber, agents purple, errors red.
    static UIElement IconLine(string glyph, string text)
    {
        var row = new DockPanel { Margin = new Thickness(0, 6, 0, 6) };
        var icon = new TextBlock { Text = glyph, FontFamily = new FontFamily("Segoe MDL2 Assets"), FontSize = 13, Foreground = B("mutedBrush"), Width = 24, VerticalAlignment = VerticalAlignment.Center };
        DockPanel.SetDock(icon, Dock.Left);
        row.Children.Add(icon);
        row.Children.Add(new TextBlock { Text = text, Style = S("Text12"), Foreground = B("mutedBrush"), VerticalAlignment = VerticalAlignment.Center });
        return row;
    }

    static readonly Brush CommandTint = new SolidColorBrush(Color.FromRgb(0x7E, 0xC6, 0x99));
    static readonly Brush ReadTint = new SolidColorBrush(Color.FromRgb(0x6C, 0xB6, 0xFF));
    static readonly Brush EditTint = new SolidColorBrush(Color.FromRgb(0xE3, 0xB3, 0x41));
    static readonly Brush AgentTint = new SolidColorBrush(Color.FromRgb(0xB3, 0x92, 0xF0));
    static readonly Brush ErrorTint = new SolidColorBrush(Color.FromRgb(0xF8, 0x51, 0x49));

    static (string Glyph, Brush Tint) KindOf(string name) => name switch
    {
        "Bash" => ("\uE756", CommandTint),
        "Edit" or "MultiEdit" or "NotebookEdit" => ("\uE70F", EditTint),
        "Write" => ("\uE74E", EditTint),
        "Read" => ("\uE8A5", ReadTint),
        "Grep" or "Glob" or "WebSearch" or "WebFetch" => ("\uE721", ReadTint),
        "Task" or "Agent" => ("\uE77B", AgentTint),
        _ => ("\uE713", CommandTint),
    };

    UIElement Call(ToolCallItem call)
    {
        var (glyph, tint) = KindOf(call.Name);
        var verb = call.Name switch
        {
            "Bash" => "Ran",
            "Edit" or "MultiEdit" or "NotebookEdit" => "Edited",
            "Write" => "Wrote",
            "Read" => "Read",
            "Grep" or "Glob" => "Searched",
            "Task" or "Agent" => "Agent:",
            _ => call.Name,
        };
        var head = $"{verb} {call.Summary}".TrimEnd() + (call.IsPending ? "  …" : call.IsError ? "  (error)" : "");
        return Fold("call:" + call.Id, head, () =>
        {
            var inner = new StackPanel { Margin = new Thickness(14, 2, 0, 6) };
            var result = call.Result ?? "(no result yet)";
            var shown = result.Length > MaxResult ? result[..MaxResult] + "\n… " + (result.Length - MaxResult) + " more characters" : result;
            if (call.Diff.Count > 0)
            {
                inner.Children.Add(DiffCard(call));
                if (call.IsError) inner.Children.Add(Text(shown, "textBrush", mono: true));
            }
            else
                inner.Children.Add(new Border
                {
                    Background = B("surfaceBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8),
                    Padding = new Thickness(10, 8, 10, 8), Child = Text(call.Summary + "\n\n" + shown, call.IsError ? "textBrush" : "mutedBrush", mono: true),
                });
            if (call.Children.Count > 0)
            {
                inner.Children.Add(Note($"{call.Children.Count} subagent items"));
                foreach (var child in call.Children.Take(60)) inner.Children.Add(Row(child));
            }
            return inner;
        }, step: true, glyph: glyph, tint: call.IsError ? ErrorTint : tint);
    }

    /// <summary>An edit's lines: removed ones on red, added ones on green, the file's name above.</summary>
    UIElement DiffCard(ToolCallItem call)
    {
        var removed = new SolidColorBrush(Color.FromArgb(0x30, 0xF8, 0x51, 0x49));
        var added = new SolidColorBrush(Color.FromArgb(0x30, 0x3F, 0xB9, 0x50));
        var lines = new StackPanel();
        lines.Children.Add(new TextBlock { Text = call.Summary, Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(0, 0, 0, 4), TextTrimming = TextTrimming.CharacterEllipsis, ToolTip = call.Summary });
        foreach (var line in call.Diff)
            lines.Children.Add(new TextBlock
            {
                Text = line, FontFamily = new FontFamily("Consolas"), FontSize = 12, Foreground = B("textBrush"), TextWrapping = TextWrapping.Wrap,
                Background = line[0] == '-' ? removed : added, Padding = new Thickness(6, 0, 6, 0),
            });
        return new Border
        {
            Background = B("surfaceBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8),
            Padding = new Thickness(10, 8, 10, 8), Child = lines,
        };
    }

    /// <summary>"Edited 3 files" and the files, as Codex's card of a turn's changes (without counts: the transcript does not hold them).</summary>
    UIElement FilesCard(List<string> files, string key, Dictionary<string, (int Added, int Removed)> counts)
    {
        var card = new StackPanel();
        var head = new DockPanel { Margin = new Thickness(0, 0, 0, 4) };
        var totalAdded = counts.Values.Sum(c => c.Added);
        var totalRemoved = counts.Values.Sum(c => c.Removed);
        var total = Counts(totalAdded, totalRemoved, 13);
        DockPanel.SetDock(total, Dock.Right);
        head.Children.Add(total);
        head.Children.Add(new TextBlock
        {
            Text = files.Count == 1 ? "Edited 1 file" : $"Edited {files.Count} files", Style = S("Text13"), Foreground = B("textBrush"), FontWeight = FontWeights.SemiBold,
        });
        card.Children.Add(head);
        foreach (var file in files.Take(3)) card.Children.Add(FileLine(file, counts.GetValueOrDefault(file)));
        if (files.Count > 3)
            card.Children.Add(Fold(key, $"Show {files.Count - 3} more files", () =>
            {
                var more = new StackPanel();
                foreach (var file in files.Skip(3)) more.Children.Add(FileLine(file, counts.GetValueOrDefault(file)));
                return more;
            }));
        return new Border
        {
            Background = B("surfaceBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(10),
            Padding = new Thickness(12, 8, 12, 8), Margin = new Thickness(0, 4, 16, 8), Child = card,
        };
    }

    static UIElement FileLine(string file, (int Added, int Removed) count)
    {
        var row = new DockPanel { Margin = new Thickness(0, 3, 0, 3) };
        var numbers = Counts(count.Added, count.Removed, 12);
        DockPanel.SetDock(numbers, Dock.Right);
        row.Children.Add(numbers);
        row.Children.Add(new TextBlock { Text = file, Style = S("Text12"), Foreground = B("mutedBrush"), TextTrimming = TextTrimming.CharacterEllipsis, ToolTip = file });
        return row;
    }

    /// <summary>"+12 -3" with the added count green and the removed one red; nothing when both are zero.</summary>
    static TextBlock Counts(int added, int removed, double size)
    {
        var block = new TextBlock { FontSize = size, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(10, 0, 0, 0) };
        if (added > 0) block.Inlines.Add(new Run("+" + added) { Foreground = new SolidColorBrush(Color.FromRgb(0x3F, 0xB9, 0x50)) });
        if (added > 0 && removed > 0) block.Inlines.Add(new Run(" "));
        if (removed > 0) block.Inlines.Add(new Run("-" + removed) { Foreground = new SolidColorBrush(Color.FromRgb(0xF8, 0x51, 0x49)) });
        return block;
    }

    /// <summary>A row folded until its header is clicked. The body is made when opened; the choice is kept across rebuilds.</summary>
    UIElement Fold(string key, string header, Func<UIElement> body, bool step = false, bool defaultOpen = false, string? glyph = null, Brush? tint = null)
    {
        var panel = new StackPanel { Margin = new Thickness(0, 2, 0, 2) };
        var label = new TextBlock
        {
            Style = S("Text12"), Foreground = glyph is null ? B("mutedBrush") : tint ?? B("mutedBrush"), TextTrimming = TextTrimming.CharacterEllipsis, ToolTip = header,
            VerticalAlignment = VerticalAlignment.Center,
        };
        var headRow = new DockPanel { Background = Brushes.Transparent, Cursor = Cursors.Hand, Margin = step ? new Thickness(0, 3, 0, 3) : new Thickness(0, 6, 0, 6) };
        if (glyph is not null)
        {
            var icon = new TextBlock { Text = glyph, FontFamily = new FontFamily("Segoe MDL2 Assets"), FontSize = 13, Foreground = tint ?? B("mutedBrush"), Width = 24, VerticalAlignment = VerticalAlignment.Center };
            DockPanel.SetDock(icon, Dock.Left);
            headRow.Children.Add(icon);
        }
        headRow.Children.Add(label);
        var content = new ContentPresenter();
        void Show(bool isOpen)
        {
            label.Text = header + (isOpen ? " ⌄" : " ›");
            content.Content = isOpen ? body() : null;
        }
        headRow.MouseLeftButtonUp += (_, _) =>
        {
            var now = !(open.TryGetValue(key, out var was) ? was : defaultOpen);
            open[key] = now;
            Show(now);
        };
        Show(open.TryGetValue(key, out var current) ? current : defaultOpen);
        panel.Children.Add(headRow);
        panel.Children.Add(content);
        return panel;
    }

    /// <summary>The Markdown the answers use (MarkdownLite): headings, lists, fenced code, bold and inline code. One read-only
    /// document, so a selection can run across paragraphs (and be added to the message box).</summary>
    static UIElement Markdown(string text, string brush = "textBrush")
    {
        var doc = NewDocument(brush, 14);
        foreach (var block in MarkdownLite.Parse(text))
        {
            Paragraph paragraph;
            switch (block.Kind)
            {
                case MdBlockKind.Table when block.Cells is { Count: > 0 } cells:
                    doc.Blocks.Add(TableOf(cells));
                    continue;
                case MdBlockKind.Code:
                    paragraph = new Paragraph(new Run(block.Raw))
                    {
                        FontFamily = new FontFamily("Consolas"), FontSize = 12, Background = B("surfaceBrush"), Padding = new Thickness(10, 8, 10, 8), Margin = new Thickness(0, 4, 0, 4),
                    };
                    break;
                case MdBlockKind.Bullet:
                    paragraph = new Paragraph { Margin = new Thickness(30, 2, 0, 2), TextIndent = -22 };
                    paragraph.Inlines.Add(new Run(block.Marker + " ") { Foreground = B("mutedBrush") });
                    AddSpans(paragraph, block.Spans);
                    break;
                case MdBlockKind.Heading:
                    paragraph = new Paragraph { FontWeight = FontWeights.SemiBold, FontSize = block.Level == 1 ? 17 : block.Level == 2 ? 15 : 14, Margin = new Thickness(0, 8, 0, 4) };
                    AddSpans(paragraph, block.Spans);
                    break;
                default:
                    paragraph = new Paragraph { Margin = new Thickness(0, 5, 0, 5) };
                    AddSpans(paragraph, block.Spans);
                    break;
            }
            doc.Blocks.Add(paragraph);
        }
        return Selectable(doc);
    }

    static void AddSpans(Paragraph paragraph, IReadOnlyList<MdSpan> spans)
    {
        foreach (var span in spans)
        {
            var run = new Run(span.Text);
            if (span.Bold) run.FontWeight = FontWeights.Bold;
            if (span.Code)
            {
                run.FontFamily = new FontFamily("Consolas");
                run.Background = B("surfaceBrush");
            }
            // A web address opens in the browser; another target (a file path) stays text.
            if (span.Link is { } link && Uri.TryCreate(link, UriKind.Absolute, out var uri) && (uri.Scheme == Uri.UriSchemeHttp || uri.Scheme == Uri.UriSchemeHttps))
            {
                var hyperlink = new Hyperlink(run) { NavigateUri = uri, ToolTip = uri.AbsoluteUri, Foreground = B("accentBrush"), Cursor = Cursors.Hand };
                hyperlink.Click += (_, _) =>
                {
                    try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(uri.AbsoluteUri) { UseShellExecute = true }); }
                    catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException) { }
                };
                paragraph.Inlines.Add(hyperlink);
            }
            else paragraph.Inlines.Add(run);
        }
    }

    /// <summary>A Markdown table: the header row shaded and bold, thin borders, each cell's Markdown.</summary>
    static Table TableOf(IReadOnlyList<IReadOnlyList<string>> cells)
    {
        var columns = cells.Max(r => r.Count);
        var table = new Table { CellSpacing = 0, Margin = new Thickness(0, 6, 0, 6), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1, 1, 0, 0) };
        for (var c = 0; c < columns; c++) table.Columns.Add(new TableColumn());
        var group = new TableRowGroup();
        for (var r = 0; r < cells.Count; r++)
        {
            var row = new TableRow();
            if (r == 0)
            {
                row.FontWeight = FontWeights.SemiBold;
                row.Background = B("surfaceBrush");
            }
            for (var c = 0; c < columns; c++)
            {
                var paragraph = new Paragraph { Margin = new Thickness(0) };
                if (c < cells[r].Count) AddSpans(paragraph, MarkdownLite.Spans(cells[r][c]));
                row.Cells.Add(new TableCell(paragraph) { BorderBrush = B("borderBrush"), BorderThickness = new Thickness(0, 0, 1, 1), Padding = new Thickness(8, 4, 8, 4) });
            }
            group.Rows.Add(row);
        }
        table.RowGroups.Add(group);
        return table;
    }

    static FlowDocument NewDocument(string brush, double size) => new()
    {
        PagePadding = new Thickness(0), Foreground = B(brush), FontSize = size, FontFamily = new TextBlock { Style = S("Text13") }.FontFamily, Background = Brushes.Transparent,
    };

    /// <summary>A read-only box around the document: text can be selected and copied. Its mouse wheel goes to the chat's scroll.</summary>
    static RichTextBox Selectable(FlowDocument doc)
    {
        var box = new RichTextBox
        {
            Document = doc, IsReadOnly = true, IsReadOnlyCaretVisible = false, Background = Brushes.Transparent, BorderThickness = new Thickness(0), Padding = new Thickness(0),
            VerticalScrollBarVisibility = ScrollBarVisibility.Disabled, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled, IsInactiveSelectionHighlightEnabled = true,
            FocusVisualStyle = null, Cursor = Cursors.IBeam,
            // Links in the document can be clicked (the text stays read-only).
            IsDocumentEnabled = true,
        };
        box.PreviewMouseWheel += (_, e) =>
        {
            if (e.Handled || box.Parent is not UIElement parent) return;
            e.Handled = true;
            parent.RaiseEvent(new MouseWheelEventArgs(e.MouseDevice, e.Timestamp, e.Delta) { RoutedEvent = UIElement.MouseWheelEvent, Source = box });
        };
        return box;
    }

    /// <summary>A message of plain text (no Markdown), selectable.</summary>
    static UIElement Plain(string text, string brush)
    {
        var doc = NewDocument(brush, 14);
        doc.Blocks.Add(new Paragraph(new Run(text)) { Margin = new Thickness(0) });
        return Selectable(doc);
    }

    static TextBlock Text(string text, string brush, bool mono = false)
    {
        var block = new TextBlock { Text = text, Style = S("Text13"), Foreground = B(brush), TextWrapping = TextWrapping.Wrap };
        if (mono)
        {
            block.FontFamily = new FontFamily("Consolas");
            block.FontSize = 12;
        }
        return block;
    }

    static TextBlock Note(string text) => new() { Text = text, Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(0, 4, 0, 4), FontStyle = FontStyles.Italic };
}
