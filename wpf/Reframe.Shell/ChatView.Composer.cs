using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ChatView
{
    /// <summary>Whether the box holds a message you wrote and did not send.</summary>
    public Func<bool> HasUnsent { get; private set; } = () => false;

    (Border Composer, TextBox Input, Button Mode, Button ModelChip, Button StopButton) BuildComposer(
        Func<string, Task<bool>> send, Func<string> permission, Action<FrameworkElement> permissionMenu,
        Func<string> model, Action interrupt, Func<string?> provider, Func<string?>? effort)
    {
        var input = new TextBox
        {
            AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, MaxHeight = 140, MinHeight = 44, VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Background = Brushes.Transparent, Foreground = B("textBrush"), BorderThickness = new Thickness(0), CaretBrush = B("textBrush"),
            Padding = new Thickness(4, 6, 4, 4), FontSize = 14,
        };
        var placeholder = new TextBlock { Text = "Message this session  ·  Enter sends, Shift+Enter adds a line", Foreground = B("mutedBrush"), FontSize = 14, IsHitTestVisible = false, Margin = new Thickness(8, 8, 0, 0) };
        input.TextChanged += (_, _) => placeholder.Visibility = input.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
        var status = new TextBlock { Style = S("Text12"), Foreground = B("mutedBrush"), VerticalAlignment = VerticalAlignment.Center, TextTrimming = TextTrimming.CharacterEllipsis };
        // A message only recalled from the history is not a draft; what was being written before it is, whatever became of the recalled one.
        HasUnsent = () => historyAt >= 0 && unsent.Trim().Length > 0
            || (historyAt < 0 || input.Text != recalled) && input.Text.Trim().Length > 0;
        async Task Send()
        {
            var text = input.Text.Trim();
            if (text.Length == 0) return;
            input.IsEnabled = false;
            var sent = await send(text);
            input.IsEnabled = true;
            if (sent)
            {
                if (!attached) JumpToLatest();
                // A message sent from the ones before leaves in the box what you were writing.
                input.Text = historyAt >= 0 ? unsent : "";
                input.CaretIndex = input.Text.Length;
                historyAt = -1;
                status.Text = "";
                // The same text sent again waits for its own row, after those of the ones still waiting.
                var shown = this.model.Items.Count(i => i is UserMessageItem u && u.Text.Trim() == text);
                pending.Add((text, shown + pending.Count(m => m.Text == text && m.Baseline >= shown), DateTime.UtcNow));
                Refresh(true);
                ShowPending(true);
            }
            else status.Text = "Not sent: the session is not running, Reframe is typing into it or stopping, or the connection closed while writing (check the session before sending again).";
            input.Focus();
        }
        input.PreviewKeyDown += (_, e) =>
        {
            if (e.Key == Key.V && Keyboard.Modifiers == ModifierKeys.Control && Clipboard.ContainsImage() && PasteImage() is { } pasted)
            {
                e.Handled = true;
                input.SelectedText = (pasted.Contains(' ') ? "\"" + pasted + "\"" : pasted) + " ";
                input.CaretIndex = input.SelectionStart + input.SelectionLength;
                return;
            }
            // Up and Down walk the messages sent before (from the first line / the last line of the box).
            if (e.Key == Key.Up && Keyboard.Modifiers == ModifierKeys.None && input.GetLineIndexFromCharacterIndex(input.CaretIndex) == 0 && history.Count > 0)
            {
                if (historyAt < 0 || input.Text != recalled) (historyAt, unsent) = (-1, input.Text);
                historyAt = Math.Min(historyAt + 1, history.Count - 1);
                input.Text = recalled = history[history.Count - 1 - historyAt];
                input.CaretIndex = input.Text.Length;
                e.Handled = true;
                return;
            }
            if (e.Key == Key.Down && Keyboard.Modifiers == ModifierKeys.None && historyAt >= 0 && historyAt < history.Count && input.Text == recalled
                && input.GetLineIndexFromCharacterIndex(input.CaretIndex) == input.LineCount - 1)
            {
                historyAt--;
                input.Text = recalled = historyAt < 0 ? unsent : history[history.Count - 1 - historyAt];
                input.CaretIndex = input.Text.Length;
                e.Handled = true;
                return;
            }
            if (e.Key != Key.Enter || Keyboard.Modifiers.HasFlag(ModifierKeys.Shift)) return;
            e.Handled = true;
            _ = Send();
        };
        var plus = IconChip("\uE710", "Add files: their paths are put in the message");
        plus.Click += (_, _) =>
        {
            var dialog = new Microsoft.Win32.OpenFileDialog { Multiselect = true, Title = "Add files to the message" };
            if (dialog.ShowDialog() != true) return;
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
        var stopButton = Round("\uE71A", "Interrupt the model (Esc in the terminal)", false);
        stopButton.Visibility = Visibility.Collapsed;
        stopButton.Click += (_, _) => interrupt();
        var sendButton = Round("\uE74A", "Send (Enter)", true);
        sendButton.Click += (_, _) => _ = Send();
        stopButton.IsVisibleChanged += (_, _) => sendButton.Visibility = stopButton.IsVisible ? Visibility.Collapsed : Visibility.Visible;
        void Armed() => sendButton.Opacity = input.Text.Trim().Length > 0 ? 1 : 0.35;
        input.TextChanged += (_, _) => Armed();
        Armed();
        var bar = new DockPanel { Margin = new Thickness(0, 4, 0, 0) };
        DockPanel.SetDock(plus, Dock.Left);
        DockPanel.SetDock(mode, Dock.Left);
        DockPanel.SetDock(modelChip, Dock.Right);
        DockPanel.SetDock(stopButton, Dock.Right);
        DockPanel.SetDock(sendButton, Dock.Right);
        bar.Children.Add(plus);
        bar.Children.Add(mode);
        bar.Children.Add(modelChip);
        bar.Children.Add(sendButton);
        bar.Children.Add(stopButton);
        bar.Children.Add(status);
        var stack = new StackPanel();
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
        return (composer, input, mode, modelChip, stopButton);
    }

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
}
