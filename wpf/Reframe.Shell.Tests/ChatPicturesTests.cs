using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Pictures of the chat view for people to look at: with REFRAME_PICTURES set to a folder (CI does), at the widths of a
/// window with one, two and four tiles.</summary>
[Collection("theme")]
public class ChatPicturesTests
{
    const string Answer = """
        ## What changed

        The parser now reads **nested lists**, *emphasis* and ~~struck~~ text, as [the guide](https://example.com) asks. See `src/Parser.cs:42`.

        1. The file is read in one pass
           - a list inside it keeps its place
           - and its marks
        2. The old reader is gone

        - [x] parser
        - [ ] pictures

        > [!NOTE]
        > A quote with a **title** of its own.

        ```csharp title="Parser.cs"
        /// The number of blocks, a comment long enough that it has to wrap somewhere in a tile that shares its window with three others
        public int Count(string text) => text.Split('\n').Count(line => line.Length > 0);
        ```

        | Case | Before | After |
        | :--- | ---: | :---: |
        | one row | 1,240 ms | 9 ms |
        | `a group` | not measured | 11 ms |

        ```bash
        dotnet test --filter Name~Parser
        ```
        """;

    static SyntheticTranscript Transcript() => new SyntheticTranscript()
        .You("u1", "Can the reader show lists properly?").Thinks("t1", "The reader splits on lines.").Says("a1", "I read the parser first.")
        .Runs("1", "rg -n List src", "Finds the list code").Ends("1", "src/Parser.cs:42: List").Calls("2", "Edit", new { file_path = "C:/work/src/Parser.cs", old_string = "a\nb", new_string = "a\nc\nd" }).Ends("2", "ok")
        .Says("a2", Answer)
        .You("u2", "Thanks. Now run every test, and tell me what fails.\n\nThe ones about the reader matter most.").Says("a3", "All of them, then.")
        .Runs("3", "dotnet test", "Runs all tests").Ends("3", "Exit code 1\n2 failed, 811 passed", error: true).Runs("4", "dotnet test --filter Reader", "Runs the reader's tests");

    [Theory]
    [InlineData("one-tile", 1600, 1000, "comfortable")]
    [InlineData("one-tile-wide", 1600, 1000, "wide")]
    // A column of 736 and of 860, beside the box's margins.
    [InlineData("cards", 907, 1000, "comfortable")]
    [InlineData("opened", 907, 1200, "comfortable")]
    public void It_can_be_drawn(string name, int width, int height, string column)
    {
        using var file = Transcript();
        WpfThread.Run(() =>
        {
            var thread = new ChatThread
            {
                Id = "thread", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Title = () => "Reader",
                Status = () => name == "cards" ? "waiting" : "busy", Model = () => new("Opus 5.6 · medium"), Width = () => ChatWidths.Parse(column),
            };
            if (name == "cards")
            {
                thread.Drafts.End("thread", thread.Drafts.Begin("thread", "conversation", "And the slow ones?").Id, SendOutcome.Uncertain);
                thread.Drafts.End("thread", thread.Drafts.Begin("thread", "conversation", "Stop after the first.").Id, SendOutcome.NotWritten, "The session is not running.");
                thread.Drafts.Edit("thread", "A message not sent yet", 5);
            }
            var (view, window) = WpfThread.Chat(file.File, width: width, height: height, thread: thread);
            using (window)
            {
                view.StatusChanged();
                if (name == "opened")
                    foreach (var row in new[] { "Worked for ", "Thought ", "Ran rg", "Edited C:", "Ran 2 commands", "Ran dotnet test" })
                    {
                        view.UpdateLayout();
                        var button = WpfThread.All<Button>(view).FirstOrDefault(b => AutomationProperties.GetName(b).StartsWith(row, StringComparison.Ordinal));
                        button?.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                    }
                // The colours of the code come a moment later.
                var pause = DateTime.UtcNow.AddMilliseconds(600);
                WpfThread.Until(() => DateTime.UtcNow > pause);
                view.UpdateLayout();
                Assert.Equal(width, view.ActualWidth);
                Save(view, name, width, height);
            }
        });
    }

    /// <summary>The stage's line under the title, and the column: each task and file does something at a click.</summary>
    [Fact]
    public void The_column_shows_progress_and_its_rows_work()
    {
        using var file = Transcript();
        WpfThread.Run(() =>
        {
            var done = new List<string>();
            var stage = new ThreadStage(42, "Folder ledger on the Disk page", "https://github.com/Acme/Alpha/issues/42", StagePhase.Active,
                [.. Enumerable.Range(1, 9).Select(n => new StageCriterion($"L{n} A criterion", n <= 3))], "Measure the added folders through the index", null, null, null, DateTimeOffset.UtcNow);
            ThreadStage? now = stage;
            var thread = new ChatThread
            {
                Id = "thread", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Title = () => "Reader", Status = () => "busy",
                Model = () => new("Opus 5.6 · medium"), Folder = () => @"C:\work", Stage = () => now,
                Scheduled = () => [new("t1", "Watch the new release", "Every 30 minutes", "next Mon 28 Dec 05:30", true, true, false), new("t2", "Morning report", "Every day at 09:00", "paused", false, false, false)],
                OpenTask = (id, _) => done.Add("open " + id), RunTask = id => done.Add("run " + id), PauseTask = id => done.Add("pause " + id),
            };
            var (view, window) = WpfThread.Chat(file.File, width: 1100, height: 900, thread: thread);
            using (window)
            {
                Button Named(string name) => WpfThread.All<Button>(view).First(b => b.IsVisible && AutomationProperties.GetName(b).StartsWith(name, StringComparison.Ordinal));
                void Click(string name) => Named(name).RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                void Look()
                {
                    view.StatusChanged();
                    view.UpdateLayout();
                }
                Click("Side column");
                try
                {
                    Look();
                    Assert.Equal(2, WpfThread.All<Button>(view).Count(b => b.IsVisible && AutomationProperties.GetName(b) == "Stage Folder ledger on the Disk page, Active, 3 of 9 criteria met"));
                    Save(view, "column", 1100, 900);
                    Click("Morning report");
                    var menu = Named("Morning report").ContextMenu!.Items.OfType<MenuItem>().ToList();
                    Assert.Equal(["Run now", "Resume"], menu.Select(m => m.Header as string));
                    foreach (var item in menu) item.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
                    Assert.Equal(["open t2", "run t2", "pause t2"], done);
                    Assert.NotNull(Named("Parser.cs").ContextMenu);
                    // Finished: the header's mark says so, and the line under the title goes.
                    now = stage with { Phase = StagePhase.Done };
                    Look();
                    Assert.Single(WpfThread.All<Button>(view), b => b.IsVisible && AutomationProperties.GetName(b).StartsWith("Stage ", StringComparison.Ordinal));
                }
                finally
                {
                    // Shared by all views.
                    Click("Side column");
                }
            }
        });
    }

    static void Save(Visual what, string name, int width, int height)
    {
        if (Environment.GetEnvironmentVariable("REFRAME_PICTURES") is not { Length: > 0 } folder) return;
        Directory.CreateDirectory(folder);
        var picture = new RenderTargetBitmap(width, height, 96, 96, PixelFormats.Pbgra32);
        picture.Render(what);
        var encoder = new PngBitmapEncoder { Frames = { BitmapFrame.Create(picture) } };
        using var stream = File.Create(Path.Combine(folder, $"chat-{name}.png"));
        encoder.Save(stream);
    }

    /// <summary>A window with one, two and four tiles, each tile's column 736 and 860 wide (beside the box's margins).</summary>
    [Theory]
    [InlineData(736, 1)]
    [InlineData(736, 2)]
    [InlineData(736, 4)]
    [InlineData(860, 1)]
    [InlineData(860, 2)]
    [InlineData(860, 4)]
    public void Tiles_share_a_window(int column, int tiles)
    {
        using var file = Transcript();
        WpfThread.Run(() =>
        {
            var (across, down) = (tiles > 1 ? 2 : 1, tiles > 2 ? 2 : 1);
            var (width, height) = (column + 47, tiles > 2 ? 480 : 1000);
            var window = new UniformGrid { Columns = across, Rows = down };
            for (var n = 0; n < tiles; n++)
                window.Children.Add(new ChatView(new ChatThread
                {
                    Id = "thread" + n, Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Title = () => "Reader", Status = () => "busy", Model = () => new("Opus 5.6 · medium"),
                }) { Transcript = file.File });
            using var host = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("tiles", width * across, height * down) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = window };
            var pause = DateTime.UtcNow.AddMilliseconds(600);
            WpfThread.Until(() => DateTime.UtcNow > pause);
            window.UpdateLayout();
            foreach (ChatView view in window.Children)
            {
                Assert.Equal(width, view.ActualWidth);
                // The conversation and the message box are as wide as each other, and as the column.
                var box = WpfThread.All<TextBox>(view).Single(b => AutomationProperties.GetName(b) == "Message");
                Assert.InRange(((FrameworkElement)VisualTreeHelper.GetParent(VisualTreeHelper.GetParent(box))).ActualWidth, column - 40, column);
            }
            Save(window, $"tiles-{column}-{tiles}", width * across, height * down);
        });
    }
}
