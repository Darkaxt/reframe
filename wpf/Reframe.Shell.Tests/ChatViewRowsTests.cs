using System.Windows;
using System.Windows.Automation;
using System.Windows.Automation.Peers;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media.Imaging;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What the rows of the chat view hold, and what is copied from them.</summary>
[Collection("theme")]
public class ChatViewRowsTests
{
    static bool Has(ChatView view, string name) => Has(view, n => n == name);
    static bool Has(ChatView view, Func<string, bool> name) => WpfThread.All<FrameworkElement>(view).Any(e => e.IsVisible && name(AutomationProperties.GetName(e)));
    static bool Says(ChatView view, string text) => WpfThread.All<TextBlock>(view).Any(t => t.IsVisible && t.Text.StartsWith(text, StringComparison.Ordinal));
    static IEnumerable<string> Boxes(ChatView view) => WpfThread.All<RichTextBox>(view).Where(b => b.IsVisible).Select(b => ChatView.TextOf(b.Document.ContentStart, b.Document.ContentEnd));

    static void Click(ChatView view, Func<string, bool> name)
    {
        WpfThread.All<Button>(view).First(b => b.IsVisible && name(AutomationProperties.GetName(b))).RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
        view.UpdateLayout();
    }

    static void Click(ChatView view, string name) => Click(view, n => n == name);

    static void Look(ChatView view)
    {
        view.Refresh(false);
        view.UpdateLayout();
    }

    /// <summary>What goes to the clipboard while it runs.</summary>
    static List<object> Copied(Action act)
    {
        var (copied, before) = (new List<object>(), ChatView.FillClipboard);
        ChatView.FillClipboard = copied.Add;
        try { act(); }
        finally { ChatView.FillClipboard = before; }
        return copied;
    }

    [Fact]
    public void Selecting_and_copying_with_the_keys_takes_code_whole()
    {
        using var file = new SyntheticTranscript().You("u", "How?").Says("a", "Before it.\n\n```python\nprint(\"one\")\nprint(\"two\")\n```\n\nAfter it.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                const string all = "Before it.\nprint(\"one\")\nprint(\"two\")\nAfter it.";
                var code = WpfThread.All<RichTextBox>(view).Single(b => AutomationProperties.GetName(b) == "Code: python");
                var box = WpfThread.All<RichTextBox>(view).Single(b => b.Document.Blocks.Count > 1);
                void Check()
                {
                    box.CaretPosition = box.Document.ContentStart;
                    EditingCommands.SelectToDocumentEnd.Execute(null, box);
                    Assert.Equal([all], Copied(() => ApplicationCommands.Copy.Execute(null, box)));
                    box.CaretPosition = box.Document.ContentEnd;
                    EditingCommands.SelectToDocumentStart.Execute(null, box);
                    Assert.Equal([all], Copied(() => ApplicationCommands.Copy.Execute(null, box)));
                }
                Check();
                WpfThread.Until(() => ((Paragraph)code.Document.Blocks.FirstBlock).Inlines.Count > 1);
                Check();
                Click(view, n => n.StartsWith("Wrap long lines", StringComparison.Ordinal));
                Check();
            }
        });
    }

    [Fact]
    public void An_edit_that_was_made_shows_all_it_asked_for_and_what_came_back()
    {
        using var file = new SyntheticTranscript().You("u", "Go.").Calls("1", "Edit", new { file_path = "C:\\x\\a.cs", old_string = "a", new_string = "b", replace_all = true }).Ends("1", "Replaced 7 places.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File);
            using (window)
            {
                Click(view, n => n.StartsWith("Edited", StringComparison.Ordinal));
                bool Shows(string text) => WpfThread.All<TextBox>(view).Any(b => b.IsVisible && b.Text.Contains(text, StringComparison.Ordinal));
                Assert.True(Shows("Replaced 7 places."));
                Assert.False(Shows("replace_all"));
                Click(view, "The whole input");
                Assert.True(Shows("replace_all"));
            }
        });
    }

    [Fact]
    public void Each_message_is_a_heading_with_a_name()
    {
        using var file = new SyntheticTranscript().You("u", "Go.").Says("a", "Done.").Shows("p", "", 100).Says("b", "Seen.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                var headings = WpfThread.All<FrameworkElement>(view).Where(e => AutomationProperties.GetHeadingLevel(e) == AutomationHeadingLevel.Level2).ToList();
                Assert.Equal(["You", "Claude", "You", "Claude"], headings.Select(h => AutomationProperties.GetName(h).Split(',')[0]));
                foreach (var heading in headings)
                {
                    var peer = UIElementAutomationPeer.CreatePeerForElement(heading);
                    Assert.Equal((AutomationControlType.Group, AutomationProperties.GetName(heading)), (peer.GetAutomationControlType(), peer.GetName()));
                }
            }
        });
    }

    [Fact]
    public void Every_failed_step_stays_in_sight()
    {
        using var file = new SyntheticTranscript().You("u", "Go.");
        for (var n = 1; n <= 7; n++) file.Runs("t" + n, "try " + n, "Tries").Ends("t" + n, "Exit code 1\nno " + n, error: true);
        file.You("v", "And now?");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File);
            using (window)
                for (var n = 1; n <= 7; n++) Assert.True(Has(view, $"Ran try {n}, ✕ failed, exit code 1: no {n}"), $"try {n} is hidden");
        });
    }

    [Fact]
    public void A_message_nothing_followed_has_ended_unless_it_was_just_asked()
    {
        using var file = new SyntheticTranscript().You("u", "Go.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                Assert.True(Says(view, "Ended without an answer"));
                file.You("v", "Again.", DateTime.UtcNow.ToString("o"));
                Look(view);
                // The first one still says it, the newest does not.
                Assert.Single(WpfThread.All<TextBlock>(view), t => t.IsVisible && t.Text == "Ended without an answer");
            }
        });
    }

    [Fact]
    public void Words_and_thoughts_of_one_record_are_rows_of_their_own()
    {
        const string both = """{"type":"assistant","uuid":"c","timestamp":"2026-12-01T08:01:00Z","message":{"id":"m","role":"assistant","content":[{"type":"text","text":"Then there."},{"type":"thinking","thinking":"Where is it?"}]}}""";
        using var file = new SyntheticTranscript().You("u", "Go.").Says("a", "I look first.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File);
            using (window)
            {
                // The record written again, with a thought in the words' place.
                file.Thinks("a", "Not yet.").Add(both).Runs("1", "ls", "Lists");
                Look(view);
                Assert.DoesNotContain("I look first.", Boxes(view));
                Assert.True(Has(view, "Thought · Not yet."));
                Assert.Contains("Then there.", Boxes(view));
                Assert.True(Has(view, "Thought · Where is it?"));
                Assert.True(Has(view, "Running ls  …"));
            }
        });
    }

    [Fact]
    public void Another_conversation_leaves_nothing_of_the_one_before()
    {
        using var first = new SyntheticTranscript().You("u", "The first one.").Says("a", "Its answer.");
        using var second = new SyntheticTranscript().You("w", "The second one.");
        WpfThread.Run(() =>
        {
            var now = "one";
            var thread = new ChatThread { Id = "moves", Drafts = WpfThread.Drafts(), Conversation = () => now, Status = () => "idle" };
            var view = new ChatView(thread) { Locate = id => id switch { "one" => first.File, "three" => second.File, _ => null } };
            using var window = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("moves", 900, 900) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = view };
            Look(view);
            Assert.Contains("Its answer.", Boxes(view));
            // Its transcript is not there yet.
            now = "two";
            Look(view);
            Assert.DoesNotContain("Its answer.", Boxes(view));
            Assert.True(Says(view, "No transcript yet."));
            now = "three";
            Look(view);
            Assert.Contains("The second one.", Boxes(view));
            Assert.DoesNotContain("The first one.", Boxes(view));
        });
    }

    static ChatThread Idle(string id, Func<string> conversation) => new() { Id = id, Drafts = WpfThread.Drafts(), Conversation = conversation, Provider = () => "anthropic", Status = () => "idle" };

    [Fact]
    public void An_open_timeline_goes_on_with_the_conversation_there_is_now()
    {
        using var first = new SyntheticTranscript().You("u", "The first one.").Says("a", "Its answer.");
        using var second = new SyntheticTranscript().You("w", "The second one.");
        WpfThread.Run(() =>
        {
            var now = "one";
            var view = new ChatView(Idle("timeline", () => now)) { Locate = id => id switch { "one" => first.File, "three" => second.File, _ => null } };
            using var window = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("timeline", 900, 900) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = view };
            Look(view);
            Click(view, "Timeline");
            bool Lists(string text) => WpfThread.All<ListBoxItem>(view).Any(i => i.IsVisible && WpfThread.All<TextBlock>(i).Any(t => t.Text == text));
            void Until(Func<bool> holds) => WpfThread.Until(() =>
            {
                Look(view);
                return holds();
            });
            Until(() => Lists("The first one."));
            now = "two";
            Look(view);
            Assert.False(Lists("The first one."));
            now = "three";
            Until(() => Lists("The second one."));
            Assert.False(Lists("The first one."));
        });
    }

    [Fact]
    public void A_transcript_written_anew_is_read_anew_wherever_it_differs()
    {
        using var file = new SyntheticTranscript().You("u", "The older words.").Says("a", "Yes.")
            .Shows("p", "Caption one.", 5_000_000).Says("b", "Seen.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                void Until(Func<bool> holds) => WpfThread.Until(() =>
                {
                    Look(view);
                    return holds();
                });
                Until(() => Boxes(view).Contains("Caption one."));
                // The same length, and what is different is more than 4 MB from the end.
                File.WriteAllText(file.File, File.ReadAllText(file.File).Replace("Caption one.", "Caption two."));
                File.SetLastWriteTimeUtc(file.File, DateTime.UtcNow.AddSeconds(5));
                Until(() => Boxes(view).Contains("Caption two."));
                Click(view, "Timeline");
                bool Lists(string text) => WpfThread.All<ListBoxItem>(view).Any(i => i.IsVisible && WpfThread.All<TextBlock>(i).Any(t => t.Text == text));
                Until(() => Lists("The older words."));
                // Another file in its place, longer, and different only before the part that is shown.
                var other = file.File + ".new";
                File.WriteAllText(other, File.ReadAllText(file.File).Replace("The older words.", "The other words."));
                File.Move(other, file.File, overwrite: true);
                file.Says("c", "One more thing.");
                Until(() => Lists("The other words."));
                Assert.False(Lists("The older words."));
                Until(() => Boxes(view).Contains("One more thing."));
            }
        });
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void A_very_large_message_shows_in_a_chat_that_is_open(bool inPieces)
    {
        using var file = new SyntheticTranscript().You("u", "Before it.").Says("a", "Yes.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                using var large = new SyntheticTranscript().Shows("p", "Look at this.", 9_000_000);
                var text = File.ReadAllText(large.File);
                if (inPieces)
                {
                    File.AppendAllText(file.File, text[..2_000_000]);
                    // What it loads meanwhile comes to nothing: its line is not whole.
                    for (var last = DateTime.UtcNow.AddSeconds(1); DateTime.UtcNow < last;)
                    {
                        Look(view);
                        Assert.Contains("Before it.", Boxes(view));
                        WpfThread.Yield();
                    }
                    text = text[2_000_000..];
                }
                File.AppendAllText(file.File, text);
                WpfThread.Until(() =>
                {
                    Look(view);
                    return Boxes(view).Contains("Look at this.");
                });
                file.Says("b", "Seen.");
                WpfThread.Until(() =>
                {
                    Look(view);
                    return Boxes(view).Contains("Seen.");
                });
                Assert.Single(Boxes(view), "Look at this.");
            }
        });
    }

    [Fact]
    public void A_very_large_result_stays_with_its_call()
    {
        using var file = new SyntheticTranscript().You("u", "Run it.").Runs("t", "npm test", "Runs the tests");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                file.Ends("t", "It broke.\n" + new string('x', 1_200_000), error: true);
                WpfThread.Until(() =>
                {
                    Look(view);
                    return Has(view, n => n.Contains("failed", StringComparison.Ordinal));
                });
                Assert.Contains("Run it.", Boxes(view));
            }
        });
    }

    /// <summary>One call's result takes the whole window, and the next one's comes at once or in a small step.</summary>
    [Theory]
    [InlineData(1_200_000)]
    [InlineData(700_000)]
    public void Large_results_one_after_another_leave_their_turn_whole(int second)
    {
        using var file = new SyntheticTranscript().You("o", "An older one.").Says("p", "Done.").You("u", "Run both.").Runs("a", "npm test", "Runs the tests").Runs("b", "npm audit", "Audits");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "busy");
            using (window)
            {
                void Until(Func<bool> holds) => WpfThread.Until(() =>
                {
                    Look(view);
                    Assert.Contains("Run both.", Boxes(view));
                    return holds();
                });
                file.Ends("a", new string('x', 5_000_000));
                for (var last = DateTime.UtcNow.AddSeconds(1.5); DateTime.UtcNow < last; WpfThread.Yield()) Look(view);
                file.Ends("b", "It broke.\n" + new string('x', second), error: true);
                Until(() => Has(view, n => n.Contains("failed", StringComparison.Ordinal)));
                file.Says("c", "One failed.");
                Until(() => Boxes(view).Contains("One failed."));
                for (var last = DateTime.UtcNow.AddSeconds(1); DateTime.UtcNow < last; WpfThread.Yield()) Look(view);
                Assert.Contains("Run both.", Boxes(view));
                Assert.Contains("One failed.", Boxes(view));
                Assert.True(Has(view, n => n.Contains("failed", StringComparison.Ordinal)));
            }
        });
    }

    [Fact]
    public void A_result_that_goes_over_the_most_a_turn_is_kept_for_shows_with_nothing_after_it()
    {
        using var file = new SyntheticTranscript().You("u", "Run both.").Runs("a", "npm test", "Runs the tests").Runs("b", "npm audit", "Audits");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "busy");
            using (window)
            {
                void Until(Func<bool> holds) => WpfThread.Until(() =>
                {
                    Look(view);
                    Assert.Contains("Run both.", Boxes(view));
                    return holds();
                });
                file.Ends("a", new string('x', 15_800_000));
                Until(() => view.Drawn == new FileInfo(file.File).Length);
                file.Ends("b", "It broke.\n" + new string('x', 1_200_000), error: true);
                Until(() => Has(view, n => n.Contains("failed", StringComparison.Ordinal)));
                Assert.Equal(new FileInfo(file.File).Length, view.Drawn);
            }
        });
    }

    [Fact]
    public void A_chat_opens_with_the_calls_of_the_results_at_its_end()
    {
        using var file = new SyntheticTranscript().You("u", "Run both.").Runs("a", "npm test", "Runs the tests").Runs("b", "npm audit", "Audits")
            .Ends("a", new string('x', 5_000_000)).Ends("b", "It broke.\n" + new string('x', 600_000), error: true).Says("c", "One failed.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                WpfThread.Until(() =>
                {
                    Look(view);
                    return Boxes(view).Contains("One failed.");
                });
                Assert.Contains("Run both.", Boxes(view));
                Assert.True(Has(view, n => n.Contains("failed", StringComparison.Ordinal)));
            }
        });
    }

    [Fact]
    public void A_conversation_whose_file_is_gone_leaves_nothing_to_recall_in_the_next()
    {
        using var first = new SyntheticTranscript().You("u", "Of the first.").Says("a", "Yes.");
        using var second = new SyntheticTranscript();
        WpfThread.Run(() =>
        {
            var now = "one";
            var thread = Idle("gone", () => now);
            thread.Drafts.Edit("gone", "What I was writing", 0);
            var view = new ChatView(thread) { Locate = id => (id == "one" ? first.File : second.File) is var file && File.Exists(file) ? file : null };
            using var window = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("gone", 900, 900) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = view };
            var box = WpfThread.All<TextBox>(view).Single(b => AutomationProperties.GetName(b) == "Message");
            void Press(Key key) => box.RaiseEvent(new KeyEventArgs(Keyboard.PrimaryDevice, window, 0, key) { RoutedEvent = Keyboard.PreviewKeyDownEvent });
            Look(view);
            File.Delete(first.File);
            Look(view);
            now = "two";
            Press(Key.Up);
            Assert.Equal("What I was writing", box.Text);
            second.You("w", "Of the second.");
            Look(view);
            Assert.Equal("What I was writing", box.Text);
            Press(Key.Up);
            Assert.Equal("Of the second.", box.Text);
            Press(Key.Up);
            Assert.Equal("Of the second.", box.Text);
            Press(Key.Down);
            Assert.Equal("What I was writing", box.Text);
        });
    }

    [Theory]
    [InlineData("\n")]
    [InlineData("\n\n{\"type\":\"mode\"}\n")]
    public void A_transcript_that_begins_blank_opens_and_goes_on(string begins)
    {
        using var file = new SyntheticTranscript();
        File.WriteAllText(file.File, begins);
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                Assert.True(Says(view, "The transcript is empty."));
                file.You("u", "The first message.");
                Look(view);
                Assert.Contains("The first message.", Boxes(view));
            }
        });
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void What_is_still_read_of_the_conversation_before_is_not_recalled_in_the_next(bool looked)
    {
        using var first = new SyntheticTranscript().You("u", "Of the first.").Says("a", "Yes.");
        using var second = new SyntheticTranscript().You("w", "Of the second.").Says("x", "Yes.");
        WpfThread.Run(() =>
        {
            var now = "one";
            var thread = Idle("reads", () => now);
            thread.Drafts.Edit("reads", "What I was writing", 0);
            var view = new ChatView(thread) { Locate = id => id == "one" ? first.File : second.File };
            using var window = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("reads", 900, 900) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = view };
            var box = WpfThread.All<TextBox>(view).Single(b => AutomationProperties.GetName(b) == "Message");
            void Press(Key key) => box.RaiseEvent(new KeyEventArgs(Keyboard.PrimaryDevice, window, 0, key) { RoutedEvent = Keyboard.PreviewKeyDownEvent });
            Look(view);
            Assert.Contains("Of the first.", Boxes(view));
            first.Shows("p", "A picture for the first.", 3_000_000);
            view.Refresh(false); // it is read beside the window's work
            now = "two";
            if (looked) Look(view);
            Press(Key.Up);
            Assert.Equal("Of the second.", box.Text);
            for (var last = DateTime.UtcNow.AddSeconds(1); DateTime.UtcNow < last; WpfThread.Yield()) Look(view);
            Assert.Equal("Of the second.", box.Text);
            Assert.Contains("Of the second.", Boxes(view));
            Assert.DoesNotContain("A picture for the first.", Boxes(view));
            Assert.DoesNotContain("Of the first.", Boxes(view));
            Press(Key.Down);
            Assert.Equal("What I was writing", box.Text);
        });
    }

    [Theory]
    [InlineData(700_000)]
    [InlineData(1_500_000)]
    public void A_chat_that_ends_with_a_large_result_opens_with_its_turn(int size)
    {
        using var file = new SyntheticTranscript().You("u", "Run it.").Runs("t", "npm test", "Runs the tests").Ends("t", "It broke.\n" + new string('x', size), error: true);
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                WpfThread.Until(() =>
                {
                    Look(view);
                    return Boxes(view).Contains("Run it.");
                });
                Assert.True(Has(view, n => n.Contains("failed", StringComparison.Ordinal)));
            }
        });
    }

    [Fact]
    public void An_earlier_part_that_is_shown_is_read_anew_too()
    {
        using var file = new SyntheticTranscript().You("u", "The first words.").Says("a", "Yes.");
        for (var n = 0; n < 4; n++) file.Shows("p" + n, $"Picture {n}.", 1_000_000).Says("b" + n, "Seen.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                void Until(Func<bool> holds) => WpfThread.Until(() =>
                {
                    Look(view);
                    return holds();
                });
                Click(view, "Timeline");
                ListBoxItem? Listed() => WpfThread.All<ListBoxItem>(view).FirstOrDefault(i => i.IsVisible && WpfThread.All<TextBlock>(i).Any(t => t.Text == "The first words."));
                Until(() => Listed() is not null);
                Listed()!.RaiseEvent(new MouseButtonEventArgs(InputManager.Current.PrimaryMouseDevice, 0, MouseButton.Left) { RoutedEvent = UIElement.MouseLeftButtonUpEvent });
                Until(() => Boxes(view).Contains("The first words."));
                Assert.DoesNotContain("Picture 3.", Boxes(view));
                File.WriteAllText(file.File, File.ReadAllText(file.File).Replace("The first words.", "The other words."));
                File.SetLastWriteTimeUtc(file.File, DateTime.UtcNow.AddSeconds(5));
                Until(() => Boxes(view).Contains("The other words."));
                Assert.DoesNotContain("The first words.", Boxes(view));
                Assert.DoesNotContain("Picture 3.", Boxes(view));
                // So short now that the part shown is not in it.
                using var small = new SyntheticTranscript().You("s", "All there is.");
                File.Copy(small.File, file.File, overwrite: true);
                Until(() => Boxes(view).Contains("All there is."));
            }
        });
    }

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void A_message_recalled_leaves_the_box_with_its_conversation(bool changed)
    {
        using var file = new SyntheticTranscript().You("u", "Hello.");
        WpfThread.Run(() =>
        {
            var now = "one";
            var thread = Idle("recalls", () => now);
            thread.Drafts.Edit("recalls", "What I was writing", 0);
            thread.Drafts.Up("recalls", [new SentMessage("k", "Recalled")], "one");
            if (changed) thread.Drafts.Edit("recalls", "Recalled, and changed", 0);
            var view = new ChatView(thread) { Locate = _ => file.File };
            using var window = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("recalls", 900, 900) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = view };
            string Box() => WpfThread.All<TextBox>(view).Single(b => AutomationProperties.GetName(b) == "Message").Text;
            Look(view);
            Assert.Equal(changed ? "Recalled, and changed" : "Recalled", Box());
            now = "two";
            Look(view);
            Assert.Equal(changed ? "Recalled, and changed" : "What I was writing", Box());
        });
    }

    [Fact]
    public void A_send_right_after_the_conversation_changed_sends_only_what_you_saw()
    {
        using var file = new SyntheticTranscript().You("u", "Hello.");
        WpfThread.Run(() =>
        {
            var (now, sent) = ("one", new List<string>());
            var drafts = WpfThread.Drafts();
            drafts.Edit("sends", "What I was writing", 0);
            drafts.Up("sends", [new SentMessage("k", "Recalled")], "one");
            var view = new ChatView(new ChatThread
            {
                Id = "sends", Drafts = drafts, Conversation = () => now, Status = () => "idle",
                Send = (text, _) =>
                {
                    sent.Add(text);
                    return true;
                },
            }) { Locate = _ => file.File };
            using var window = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("sends", 900, 900) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = view };
            Look(view);
            now = "two";
            Click(view, "Send (Enter)");
            Assert.Empty(sent);
            Click(view, "Send (Enter)");
            Assert.Equal(["What I was writing"], sent);
        });
    }

    [Theory]
    [InlineData(700_000, false)]
    [InlineData(700_000, true)]
    [InlineData(3_000_000, true)]
    public void A_message_with_a_large_picture_opens(int size, bool answered)
    {
        using var file = new SyntheticTranscript().You("u", "Before it.").Says("a", "Yes.").Shows("p", "Look at this.", size);
        if (answered) file.Says("b", "A picture.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                WpfThread.Until(() => Boxes(view).Contains("Look at this."));
                Assert.Equal(answered, Boxes(view).Contains("A picture."));
                // It goes on from there.
                file.Says("c", "One more thing.");
                Look(view);
                Assert.Contains("One more thing.", Boxes(view));
                Assert.Single(Boxes(view), "Look at this.");
            }
        });
    }

    [Theory]
    [InlineData(@"\\server\share\a.png")]
    [InlineData(@"\\?\UNC\server\share\a.png")]
    [InlineData(@"\\.\PhysicalDrive0\a.png")]
    [InlineData("//server/share/a.png")]
    public void A_picture_elsewhere_is_named_and_never_opened(string path)
    {
        using var file = new SyntheticTranscript().Shows("u", "Look.", new { type = "text", text = $"[image moved out of the transcript by Reframe: {path}]" });
        WpfThread.Run(() =>
        {
            var (opened, before) = (new List<string>(), ChatView.OpenPicture);
            ChatView.OpenPicture = asked =>
            {
                lock (opened) opened.Add(asked);
                throw new IOException("not in a test");
            };
            try
            {
                var (view, window) = WpfThread.Chat(file.File, "idle");
                using (window)
                {
                    var until = DateTime.UtcNow.AddMilliseconds(200);
                    WpfThread.Until(() => DateTime.UtcNow > until);
                    Assert.True(Says(view, "Picture in your message: " + path));
                    lock (opened) Assert.Empty(opened);
                }
            }
            finally
            {
                ChatView.OpenPicture = before;
            }
        });
    }

    [Fact]
    public void A_picture_is_read_no_larger_than_it_is_shown()
    {
        var encoder = new PngBitmapEncoder { Frames = { BitmapFrame.Create(BitmapSource.Create(4000, 3000, 96, 96, System.Windows.Media.PixelFormats.BlackWhite, null, new byte[500 * 3000], 500)) } };
        using var png = new MemoryStream();
        encoder.Save(png);
        var bytes = png.ToArray();
        MemoryStream Source() => new(bytes);
        Assert.Equal((400, 300), Size(ChatView.Decode(Source, 300, 4e6)));
        Assert.Equal((2000, 1500), Size(ChatView.Decode(Source, 100_000, 3e6)));
        Assert.Equal((4000, 3000), Size(ChatView.Decode(Source, 100_000, 32e6)));
        Assert.Null(ChatView.Decode(() => new MemoryStream(bytes[..40]), 300, 4e6));
        // 30,000 by 30,000 by what it says of itself: refused before its picture is read.
        var huge = (byte[])bytes.Clone();
        foreach (var at in new[] { 16, 20 }) System.Buffers.Binary.BinaryPrimitives.WriteInt32BigEndian(huge.AsSpan(at), 30_000);
        Assert.Null(ChatView.Decode(() => new MemoryStream(huge), 300, 4e6));

        static (int, int) Size(BitmapSource? picture) => (picture!.PixelWidth, picture.PixelHeight);
    }

    [Fact]
    public void What_is_not_saved_says_so_until_it_is()
    {
        using var file = new SyntheticTranscript().You("u", "Go.");
        var folder = Path.Combine(Path.GetTempPath(), $"reframe-drafts-{Guid.NewGuid():N}");
        WpfThread.Run(() =>
        {
            var (now, full, ui) = (DateTimeOffset.UtcNow, true, System.Windows.Threading.Dispatcher.CurrentDispatcher);
            var drafts = new ChatDrafts(folder, () => now, (_, _) =>
            {
                if (full) throw new IOException("the disk is full");
            }, post: tell => ui.BeginInvoke(tell));
            var (view, window) = WpfThread.Chat(file.File, thread: new ChatThread { Id = "unsaved", Drafts = drafts, Conversation = () => "conversation", Status = () => "idle" });
            using (window)
            {
                drafts.Edit("unsaved", "keep me", 7);
                Assert.False(drafts.Flush(TimeSpan.FromSeconds(10)));
                view.StatusChanged();
                view.UpdateLayout();
                Assert.True(Says(view, "What you write here is not saved yet"));
                full = false;
                now = now.AddSeconds(10);
                Assert.True(drafts.Flush(TimeSpan.FromSeconds(10)));
                view.StatusChanged();
                view.UpdateLayout();
                Assert.False(Says(view, "What you write here is not saved yet"));
            }
        });
    }

    [Fact]
    public void A_dismissed_card_comes_back_from_its_message()
    {
        using var file = new SyntheticTranscript().You("u", "Go.");
        WpfThread.Run(() =>
        {
            var thread = new ChatThread { Id = "dismisses", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Status = () => "idle" };
            var error = "The session is not running. " + new string('x', 300) + " END";
            thread.Drafts.End("dismisses", thread.Drafts.Begin("dismisses", "conversation", "Stop there.").Id, SendOutcome.NotWritten, error);
            var (view, window) = WpfThread.Chat(file.File, thread: thread);
            using (window)
            {
                Assert.True(Has(view, "Put back in the box"));
                Click(view, "The whole error");
                Assert.Contains(WpfThread.All<TextBox>(view), b => b.IsVisible && b.Text.EndsWith(" END", StringComparison.Ordinal));
                Click(view, n => n.StartsWith("Dismiss", StringComparison.Ordinal));
                Assert.False(Has(view, "Put back in the box"));
                Assert.Single(thread.Drafts.Of("dismisses").Waiting);
                Click(view, n => n.StartsWith("Not sent · what to do", StringComparison.Ordinal));
                Assert.True(Has(view, "Put back in the box"));
            }
        });
    }

    [Fact]
    public void A_list_from_nothing_keeps_its_numbers()
    {
        using var file = new SyntheticTranscript().You("u", "Go.").Says("a", "0. first\n1. second");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window) Assert.Contains("0. first\n1. second", Boxes(view));
        });
    }
}
