using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The images of the message in the box: a small picture of each above the text, in the order they are sent.</summary>
sealed partial class ChatView
{
    readonly WrapPanel pictures = new();
    ScrollViewer? pictureStrip;
    ScrollViewer pictureScroll => pictureStrip ??= new ScrollViewer
    {
        Content = pictures, MaxHeight = 236, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Visibility = Visibility.Collapsed, Focusable = false, Margin = new Thickness(0, 0, 0, 4),
    };

    /// <summary>One image in the strip. The picture is decoded once, however often the strip is drawn.</summary>
    sealed record Attachment(Border Tile, FrameworkElement Picture, Button Remove, TextBlock Note);

    readonly Dictionary<(string File, int Occurrence), Attachment> attachments = [];

    void ShowPictures()
    {
        var images = thread.Drafts.Of(thread.Id).Images;
        var seen = new Dictionary<string, int>(StringComparer.Ordinal);
        var active = new HashSet<(string File, int Occurrence)>();
        List<UIElement> tiles = [];
        foreach (var (file, n) in images.Select((f, n) => (f, n)))
        {
            var occ = seen.GetValueOrDefault(file);
            seen[file] = occ + 1;
            var key = (file, occ);
            active.Add(key);
            if (!attachments.TryGetValue(key, out var one)) attachments[key] = one = Attached(file);
            var (name, away) = (System.IO.Path.GetFileName(file), missing.Contains(file));
            var note = away ? "Not there any more" : thread.Gemini ? "Sent as a path" : "";
            SetText(one.Note, note);
            one.Note.Visibility = note.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
            AutomationProperties.SetName(one.Picture, $"Image {n + 1}: {name}" + (note.Length > 0 ? ", " + note : ""));
            AutomationProperties.SetName(one.Remove, $"Remove image {n + 1}: {name}");
            tiles.Add(one.Tile);
        }
        foreach (var gone in attachments.Keys.Where(k => !active.Contains(k)).ToList()) attachments.Remove(gone);
        if (!tiles.SequenceEqual(pictures.Children.Cast<UIElement>()))
        {
            pictures.Children.Clear();
            foreach (var tile in tiles) pictures.Children.Add(tile);
        }
        pictureScroll.Visibility = tiles.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        ShowSendable();
    }

    internal Func<IDataObject?> Copied = Clipboard.GetDataObject;

    /// <summary>What a paste brings besides text, as in the terminal: files copied in a file manager, else an image. Text goes first,
    /// as a table's cells are copied as both.</summary>
    /// <param name="take">Null only asks whether there is something.</param>
    bool Pasted(Action<IReadOnlyList<string>>? take)
    {
        try
        {
            if (Copied() is not { } data || data.GetDataPresent(DataFormats.UnicodeText)) return false;
            if (data.GetDataPresent(DataFormats.FileDrop) && data.GetData(DataFormats.FileDrop) is string[] { Length: > 0 } files) take?.Invoke(files);
            else if (!data.GetDataPresent(DataFormats.Bitmap)) return false;
            else if (take is not null)
            {
                if (PasteImage() is { } image) take([image]);
                else Tell("The image on the clipboard could not be read.");
            }
            return true;
        }
        catch (System.Runtime.InteropServices.COMException)
        {
            // The clipboard is busy.
            return false;
        }
    }

    /// <summary>Whether a paste now is files or an image.</summary>
    internal bool TakesPaste => Pasted(null);

    /// <summary>Ctrl+V, Shift+Insert and the box's own menu.</summary>
    void TakePastes()
    {
        CommandManager.AddPreviewCanExecuteHandler(input, (_, e) =>
        {
            if (e.Command != ApplicationCommands.Paste || !TakesPaste) return;
            e.CanExecute = e.Handled = true;
        });
        CommandManager.AddPreviewExecutedHandler(input, (_, e) => e.Handled |= e.Command == ApplicationCommands.Paste && Pasted(AddFiles));
    }

    Attachment Attached(string file)
    {
        var name = System.IO.Path.GetFileName(file);
        var picture = Picture(FromFile(file), 64, name, "No preview");
        picture.Margin = new Thickness(0, 0, 0, 4);
        Border tile = null!;
        var remove = Bare(Glyph("\uE711", size: 10), "Remove " + name, () => RemoveAt(tile), "Remove this image");
        remove.Padding = new Thickness(6);
        remove.VerticalAlignment = VerticalAlignment.Top;
        var words = Text(name, "textBrush");
        words.ToolTip = file;
        var note = Text("", wrap: true);
        DockPanel.SetDock(remove, Dock.Right);
        tile = new Border
        {
            Width = 156, BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8), Padding = new Thickness(8, 6, 2, 6), Margin = new Thickness(0, 0, 8, 6),
            Child = new DockPanel { Children = { remove, new StackPanel { Children = { picture, words, note } } } },
        };
        return new(tile, picture, remove, note);
    }

    /// <summary>Takes an image out; the keyboard goes on at the next one, or in the text.</summary>
    void RemoveAt(Border tile)
    {
        var at = pictures.Children.IndexOf(tile);
        if (at < 0) return;
        thread.Drafts.DetachAt(thread.Id, at);
        var left = thread.Drafts.Of(thread.Id).Images;
        if (left.Count > 0 && pictures.Children[Math.Clamp(at, 0, left.Count - 1)] is Border next
            && attachments.Values.FirstOrDefault(a => ReferenceEquals(a.Tile, next)) is { } target) target.Remove.Focus();
        else input.Focus();
    }

    void ShowSendable() => sendButton.Opacity = input.Text.Trim().Length > 0 || thread.Drafts.Of(thread.Id).Images.Count > 0 ? 1 : 0.35;

    /// <summary>A message of the conversation, to recall: without its images' marks. The files of its images are made when it is.</summary>
    static SentMessage SentBefore(UserMessageItem user) => new(user.Key, ImageMarks.StripMarks(ClientCommand.Parse(user.UserText)?.Text ?? PastedText.Plain(user.UserText), user.Images.Count))
    {
        Load = user.Images.Count == 0 ? null : () => [.. user.Images.Select(PictureFile).OfType<string>()],
    };

    static string? PictureFile(ChatPicture picture)
    {
        try
        {
            if (picture.File is { } existing)
            {
                Drops.Touch(existing);
                return existing;
            }
            return Drops.SaveOnce("picture" + picture.Ending, Convert.FromBase64String(picture.Data ?? ""));
        }
        catch (Exception e) when (e is System.IO.IOException or UnauthorizedAccessException or FormatException)
        {
            return null;
        }
    }

    /// <summary>A message in the words of a card: how it begins, and how many images it has.</summary>
    static string Quoted(WaitingMessage message)
    {
        var images = message.Images.Count switch { 0 => "", 1 => "1 image", var n => $"{n} images" };
        return message.Text.Length == 0 ? images : $"“{Start(message.Text)}”" + (images.Length > 0 ? " with " + images : "");
    }

    /// <summary>A message on its way, with small pictures of its images above the words.</summary>
    StackPanel WithPictures(IReadOnlyList<string> images, FrameworkElement words)
    {
        var row = new WrapPanel();
        foreach (var file in images)
        {
            var picture = Picture(FromFile(file), 64, System.IO.Path.GetFileName(file));
            picture.Margin = new Thickness(0, 2, 8, 6);
            row.Children.Add(picture);
        }
        return new StackPanel { Children = { row, words } };
    }
}
