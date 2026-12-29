using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The message box. Its text is the thread's draft (<see cref="ChatDrafts"/>), whatever window shows it.</summary>
sealed partial class ChatView
{
    const string NotNow = "Not sent: the message before it is still being sent, or Reframe is stopping. Try again in a moment.";
    const string OtherConversation = "Not sent: this thread is in another conversation now, so the message you had recalled left the box. Look at it again, then send.";
    readonly Border composer;
    TextBox input = null!;
    TextBlock status = null!;
    Button mode = null!, modelChip = null!, stopButton = null!, sendButton = null!;
    // The box is being filled from the draft: that is no edit.
    bool filling;

    Border BuildComposer()
    {
        input = new TextBox
        {
            AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, MaxHeight = 140, MinHeight = 44, VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Background = Brushes.Transparent, Foreground = B("textBrush"), BorderThickness = new Thickness(0), CaretBrush = B("textBrush"),
            Padding = new Thickness(4, 6, 4, 4), FontSize = 14,
        };
        System.Windows.Automation.AutomationProperties.SetName(input, "Message");
        var placeholder = new TextBlock { Text = "Message this session  ·  Enter sends, Shift+Enter adds a line", Foreground = B("mutedBrush"), FontSize = 14, IsHitTestVisible = false, Margin = new Thickness(8, 8, 0, 0) };
        status = Text("");
        sendButton = Round("\uE74A", "Send (Enter)", true);
        sendButton.Click += (_, _) => Send();
        stopButton = Round("\uE71A", "Interrupt the model (Esc in the terminal)", false);
        stopButton.Visibility = Visibility.Collapsed;
        stopButton.Click += (_, _) => thread.Interrupt();
        void Changed()
        {
            placeholder.Visibility = input.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
            ShowSendable();
        }
        input.TextChanged += (_, _) =>
        {
            Changed();
            Edited();
        };
        input.SelectionChanged += (_, _) => Edited();
        Changed();
        input.PreviewKeyDown += Pressed;
        var plus = IconChip("\uE710", "Add images and files: a file's path is put in the message");
        plus.Click += (_, _) =>
        {
            var dialog = new Microsoft.Win32.OpenFileDialog { Multiselect = true, Title = "Add files to the message" };
            if (dialog.ShowDialog() == true) AddFiles(dialog.FileNames);
        };
        mode = Chip("", "Permission mode (applies when the session starts next)");
        mode.Click += (_, _) => thread.PermissionMenu(mode);
        modelChip = Chip("", "Model and effort of this session: it changes to another once idle");
        modelChip.Click += (_, _) => ModelMenu();
        var bar = new DockPanel { Margin = new Thickness(0, 4, 0, 0) };
        foreach (var (button, dock) in new[] { (plus, Dock.Left), (mode, Dock.Left), (modelChip, Dock.Right), (sendButton, Dock.Right), (stopButton, Dock.Right) })
        {
            DockPanel.SetDock(button, dock);
            bar.Children.Add(button);
        }
        bar.Children.Add(status);
        var box = new Border
        {
            Background = B("boxBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(14),
            Padding = new Thickness(14, 8, 10, 8), Margin = new Thickness(16, 4, 31, 14),
            Child = new StackPanel { Children = { pictureScroll, new Grid { Children = { input, placeholder } }, bar } },
        };
        input.GotKeyboardFocus += (_, _) => box.BorderBrush = B("border-strongBrush");
        input.LostKeyboardFocus += (_, _) => box.BorderBrush = B("borderBrush");
        box.MouseLeftButtonDown += (_, e) =>
        {
            if (e.OriginalSource is not TextBox && !input.IsKeyboardFocused) input.Focus();
        };
        return box;
    }

    // ---------- the draft ----------

    void Edited()
    {
        if (filling) return;
        thread.Drafts.Edit(thread.Id, input.Text, input.CaretIndex, this);
        FindMissingFiles(false);
    }

    /// <summary>Follows the draft while the view lives, without keeping it alive.</summary>
    void FollowDraft()
    {
        var (drafts, id, view) = (thread.Drafts, thread.Id, new WeakReference<ChatView>(this));
        void Changed(string changed, object? source)
        {
            if (!view.TryGetTarget(out var alive)) drafts.Changed -= Changed;
            else if (changed == id && !ReferenceEquals(source, alive)) alive.ShowDraft();
        }
        drafts.Changed += Changed;
    }

    /// <summary>The draft was changed by something else than this box: another window's, a send, Up or Down.</summary>
    void ShowDraft()
    {
        var draft = thread.Drafts.Of(thread.Id);
        filling = true;
        if (input.Text != draft.Text)
        {
            input.Text = draft.Text;
            input.CaretIndex = Math.Clamp(draft.Caret, 0, input.Text.Length);
        }
        filling = false;
        ShowPictures();
        FindMissingFiles(false);
        DrawCards();
        if (following && attached) scroll.ScrollToEnd();
    }

    /// <summary>Your messages in the loaded part, the newest last (at the end of the conversation; else as they were there).</summary>
    IReadOnlyList<SentMessage> Sent() => !attached ? sentBefore : [.. ChatDrafts.Yours(model.Items).Select(u => SentBefore(u))];

    void PutInBox(string text)
    {
        Here();
        thread.Drafts.Put(thread.Id, text, Sent(), conversation: thread.Conversation());
        input.Focus();
    }

    /// <summary>Adds a text to the message as a quote.</summary>
    void Quote(string picked)
    {
        var quote = string.Join("\n", picked.Trim().Split('\n').Select(l => "> " + l.TrimEnd('\r'))) + "\n";
        input.Text = (input.Text.Length > 0 && !input.Text.EndsWith('\n') ? input.Text + "\n" : input.Text) + quote;
        input.Focus();
        input.CaretIndex = input.Text.Length;
    }

    /// <summary>Images go with the message as images, the paths of other files in its text.</summary>
    internal void AddFiles(IReadOnlyList<string> added)
    {
        thread.Drafts.Attach(thread.Id, added.Where(ImageFile.Is));
        input.Focus();
        List<string> files = [.. added.Where(f => !ImageFile.Is(f))];
        if (files.Count == 0) return;
        input.SelectedText = string.Join(" ", files.Select(f => f.Contains(' ') ? "\"" + f + "\"" : f)) + " ";
        input.CaretIndex = input.SelectionStart + input.SelectionLength;
        thread.Drafts.Added(thread.Id, files);
        FindMissingFiles(false);
    }

    /// <summary>Files, or a picture from a browser, dropped anywhere on the view go in the message.</summary>
    void TakeDrops()
    {
        AllowDrop = true;
        PreviewDragOver += (_, e) =>
        {
            if (!TerminalBehaviour.CanDrop(e.Data)) return;
            e.Effects = DragDropEffects.Copy;
            e.Handled = true;
        };
        PreviewDrop += (_, e) =>
        {
            if (TerminalBehaviour.FilesOf(e.Data) is not { Count: > 0 } files) return;
            e.Handled = true;
            AddFiles(files);
        };
    }

    /// <summary>Says something under the box.</summary>
    void Tell(string text)
    {
        status.Text = text;
        status.ToolTip = text.Length > 0 ? text : null;
    }

    void Send()
    {
        // The thread can have gone on in another conversation since the last look: what is sent is what you saw.
        var (seen, images) = (input.Text, thread.Drafts.Of(thread.Id).Images.ToList());
        Here();
        if (input.Text != seen || !thread.Drafts.Of(thread.Id).Images.SequenceEqual(images))
        {
            Tell(OtherConversation);
            return;
        }
        var text = ChatDrafts.Sendable(input.Text);
        if (text.Length == 0 && images.Count == 0) return;
        if (!thread.Send(text, images))
        {
            Tell(NotNow);
            return;
        }
        Tell("");
        JumpToLatest();
        input.Focus();
    }

    void Pressed(object sender, KeyEventArgs e)
    {
        var plain = Keyboard.Modifiers == ModifierKeys.None;
        if (e.Key is Key.Up or Key.Down) Here();
        switch (e.Key)
        {
            case Key.V when Keyboard.Modifiers == ModifierKeys.Control && Clipboard.ContainsImage() && PasteImage() is { } pasted:
                AddFiles([pasted]);
                break;
            // Up and Down walk the messages sent before, from the first line and the last line of the box.
            case Key.Up when plain && input.GetLineIndexFromCharacterIndex(input.CaretIndex) == 0 && thread.Drafts.Up(thread.Id, Sent(), thread.Conversation()):
            case Key.Down when plain && input.GetLineIndexFromCharacterIndex(input.CaretIndex) == input.LineCount - 1 && thread.Drafts.Down(thread.Id, Sent(), thread.Conversation()):
                break;
            case Key.Enter when !Keyboard.Modifiers.HasFlag(ModifierKeys.Shift):
                Send();
                break;
            default:
                return;
        }
        e.Handled = true;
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

    // ---------- mode and model ----------

    void ShowChips()
    {
        SetText((TextBlock)mode.Content, StateValues.PermissionLabel(thread.Permission()) + "  ▾");
        var text = thread.Model().Text;
        SetText((TextBlock)modelChip.Content, text + "  ▾");
        System.Windows.Automation.AutomationProperties.SetName(modelChip, "Model and effort: " + text);
    }

    void ModelMenu()
    {
        var (model, effort) = thread.Launch();
        var provider = thread.Provider();
        var family = provider == "gemini" && model is not null ? ModelNames.GeminiFamily(model) : model ?? "default";
        // agy has a model of its own for each effort: only those it has are offered.
        var levels = NewSession.EffortLevels.Where(l => !thread.Gemini || ModelNames.AgyModel(family, l).EndsWith("-" + l, StringComparison.Ordinal));
        MenuSpec[] items =
        [
            .. ModelNames.Choices(provider).Where(m => m != "default").Select(m => new MenuSpec("radio", ModelNames.Label(m), Checked: m == family, Action: "model:" + m)),
            MenuSpec.Separator,
            .. levels.Select(l => new MenuSpec("radio", $"{char.ToUpperInvariant(l[0])}{l[1..]} effort", Checked: l == effort, Action: "effort:" + l)),
        ];
        var menu = ShellMenus.Build(items, _ => true, action =>
        {
            var value = action[(action.IndexOf(':') + 1)..];
            Tell(thread.ChooseModel(action.StartsWith("model:", StringComparison.Ordinal) ? value : null, action.StartsWith("effort:", StringComparison.Ordinal) ? value : null) ?? "");
            ShowChips();
        });
        menu.PlacementTarget = modelChip;
        menu.Placement = System.Windows.Controls.Primitives.PlacementMode.Top;
        menu.IsOpen = true;
    }

    /// <summary>A button with only an icon (the "+").</summary>
    static Button IconChip(string glyph, string tip) => Named(tip, new()
    {
        Style = S("IconButton"), Width = 30, Height = 30, ToolTip = tip, Margin = new Thickness(0, 0, 4, 0),
        Content = new TextBlock { Text = glyph, FontFamily = Icons, FontSize = 14, Foreground = B("mutedBrush") },
    });

    /// <summary>The round send button (accent) and stop button (outlined), as in Codex.</summary>
    static Button Round(string glyph, string tip, bool accent) => Named(tip, new()
    {
        Style = S("IconButton"), Width = 32, Height = 32, ToolTip = tip, Margin = new Thickness(6, 0, 0, 0),
        Content = new Border
        {
            Width = 28, Height = 28, CornerRadius = new CornerRadius(14), Background = accent ? B("accentBrush") : B("surface-2Brush"),
            Child = new TextBlock
            {
                Text = glyph, FontFamily = Icons, FontSize = 13, Foreground = accent ? B("accent-textBrush") : B("textBrush"),
                HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center,
            },
        },
    });

    static Button Chip(string text, string tip) => Named(tip, new()
    {
        Style = S("IconButton"), Width = double.NaN, MinWidth = 24, ToolTip = tip, Margin = new Thickness(0, 0, 4, 0),
        Content = new TextBlock { Text = text, Style = S("Text12"), Margin = new Thickness(8, 0, 8, 0) },
    });

    static Button Named(string name, Button button)
    {
        System.Windows.Automation.AutomationProperties.SetName(button, name);
        return button;
    }
}
