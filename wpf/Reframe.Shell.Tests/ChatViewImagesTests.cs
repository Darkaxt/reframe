using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Images in the message box: small pictures above the text, not paths in it.</summary>
[Collection("theme")]
public sealed class ChatViewImagesTests : IDisposable
{
    readonly string folder = Directory.CreateTempSubdirectory("reframe-images-").FullName;
    readonly SyntheticTranscript file = new SyntheticTranscript().You("u", "Can you look at pictures?").Says("a", "Yes, add them to your message.");

    public void Dispose()
    {
        file.Dispose();
        Directory.Delete(folder, true);
    }

    string Drawn(string name, int width, int height)
    {
        var drawing = new DrawingVisual();
        using (var draw = drawing.RenderOpen())
        {
            draw.DrawRectangle(Brushes.White, null, new Rect(0, 0, width, height));
            draw.DrawRectangle(Brushes.SteelBlue, null, new Rect(width * 0.1, height * 0.1, width * 0.8, height * 0.35));
            draw.DrawEllipse(Brushes.Black, null, new Point(width * 0.5, height * 0.7), width * 0.15, height * 0.15);
        }
        var picture = new RenderTargetBitmap(width, height, 96, 96, PixelFormats.Pbgra32);
        picture.Render(drawing);
        var path = Path.Combine(folder, name);
        using var stream = File.Create(path);
        new PngBitmapEncoder { Frames = { BitmapFrame.Create(picture) } }.Save(stream);
        return path;
    }

    static List<Button> Named(ChatView view, string name) => [.. WpfThread.All<Button>(view).Where(b => b.IsVisible && AutomationProperties.GetName(b).StartsWith(name, StringComparison.Ordinal))];
    static TextBox Box(ChatView view) => WpfThread.All<TextBox>(view).Single(b => AutomationProperties.GetName(b) == "Message");

    static void Click(ChatView view, string name)
    {
        view.UpdateLayout();
        Assert.Single(Named(view, name)).RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
        view.UpdateLayout();
    }

    static bool AllDrawn(ChatView view, int count) => WpfThread.All<Image>(view).Count(i => i.IsVisible && i.Source is not null) >= count;

    [Fact]
    public void Added_images_stand_above_the_text_and_go_with_the_message() => WpfThread.Run(() =>
    {
        var (first, second, other) = (Drawn("first.png", 300, 200), Drawn("second.png", 200, 300), Path.Combine(folder, "notes.txt"));
        var sent = new List<(string Text, IReadOnlyList<string> Images)>();
        var thread = new ChatThread
        {
            Id = "images", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Status = () => "idle",
            Send = (text, images) =>
            {
                sent.Add((text, images));
                return true;
            },
        };
        var (view, window) = WpfThread.Chat(file.File, thread: thread);
        using (window)
        {
            view.AddFiles([first, other, second]);
            view.UpdateLayout();
            // Another file is a path in the text, as before.
            Assert.Equal(other + " ", Box(view).Text);
            Assert.Single(Named(view, "Image 1: first.png"));
            Assert.Single(Named(view, "Image 2: second.png"));
            WpfThread.Until(() => AllDrawn(view, 2));
            Click(view, "Remove image 1");
            Assert.Single(Named(view, "Image 1: second.png"));
            // An image alone is a message.
            Box(view).Text = "";
            Assert.Equal(1, Named(view, "Send (Enter)")[0].Opacity);
            Click(view, "Send (Enter)");
            var (text, images) = Assert.Single(sent);
            Assert.Equal(("", second), (text, Assert.Single(images)));
        }
    });

    [Fact]
    public void Files_copied_in_a_file_manager_are_pasted_and_copied_text_stays_text() => WpfThread.Run(() =>
    {
        var (view, window) = WpfThread.Chat(file.File);
        using (window)
        {
            var copied = new DataObject();
            copied.SetData(DataFormats.FileDrop, new[] { Drawn("copied.png", 30, 30) });
            view.Copied = () => copied;
            Assert.True(ApplicationCommands.Paste.CanExecute(null, Box(view)));
            ApplicationCommands.Paste.Execute(null, Box(view));
            view.UpdateLayout();
            Assert.Single(Named(view, "Image 1: copied.png"));
            Assert.Equal("", Box(view).Text);
            // Cells of a table: a picture of them comes along.
            copied.SetData(DataFormats.UnicodeText, "1\t2");
            Assert.False(view.TakesPaste);
        }
    });

    [Theory]
    [InlineData("images", "anthropic", 907, 700)]
    [InlineData("images-as-paths", "gemini", 480, 700)]
    public void They_can_be_drawn(string name, string provider, int width, int height) => WpfThread.Run(() =>
    {
        var gone = Drawn("a picture that was deleted since.png", 40, 40);
        string[] images = [Drawn("clipboard.png", 640, 360), Drawn("a tall one.png", 200, 900), Drawn("a very wide one with a long name.png", 1800, 200), gone];
        File.Delete(gone);
        var thread = new ChatThread { Id = name, Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => provider, Title = () => "Pictures", Status = () => "busy", Model = () => new("Opus 5.6 · medium") };
        thread.Drafts.End(name, thread.Drafts.Begin(name, "conversation", "What is wrong in these two?", images[..2]).Id, SendOutcome.Written);
        if (name == "images") thread.Drafts.End(name, thread.Drafts.Begin(name, "conversation", "", images[1..3]).Id, SendOutcome.NotWritten, "Image 2 (a tall one.png) was not taken as an image by the session.");
        thread.Drafts.Edit(name, "And compare them with these.", 5);
        thread.Drafts.Attach(name, images);
        var (view, window) = WpfThread.Chat(file.File, width: width, height: height, thread: thread);
        using (window)
        {
            WpfThread.Until(() => AllDrawn(view, 5) && WpfThread.All<TextBlock>(view).Any(t => t.Text == "Not there any more"));
            view.UpdateLayout();
            Assert.Equal(provider == "gemini", WpfThread.All<TextBlock>(view).Any(t => t.IsVisible && t.Text == "Sent as a path"));
            ChatPicturesTests.Save(view, name, width, height);
        }
    });
}
