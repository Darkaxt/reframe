using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Documents;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>The chat view itself, from the transcript's file to its elements.</summary>
[Collection("theme")]
public class ChatViewTests
{
    static List<string> Names(ChatView view) => [.. WpfThread.All<FrameworkElement>(view).Where(e => e.IsVisible).Select(AutomationProperties.GetName).Where(n => n.Length > 0)];
    static Button Button(ChatView view, string name) => WpfThread.All<Button>(view).First(b => b.IsVisible && AutomationProperties.GetName(b) == name);
    static void Click(Button button) => button.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));

    static void Look(ChatView view)
    {
        view.Refresh(false);
        view.UpdateLayout();
    }

    [Fact]
    public void A_selected_output_survives_what_happens_to_its_siblings()
    {
        using var file = new SyntheticTranscript().You("u", "Run them all.");
        for (var n = 1; n <= 400; n++) file.Runs("t" + n, "case " + n, "Runs case " + n).Ends("t" + n, "output of case " + n);
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File);
            using (window)
            {
                var group = Names(view).Single(n => n.Contains("400"));
                Click(Button(view, group));
                view.UpdateLayout();
                Click(Button(view, "Ran case 200"));
                view.UpdateLayout();
                var output = WpfThread.All<TextBox>(view).Single(b => b.Text == "output of case 200");
                output.Select(3, 9);
                Assert.Equal("put of ca", output.SelectedText);

                void Kept() => Assert.True(output.IsVisible && output.SelectedText == "put of ca", "the selection went away");
                file.Runs("t401", "case 401", "Runs case 401");
                Look(view);
                Assert.Contains("Running case 401  …", Names(view));
                Kept();
                file.Ends("t401", "Exit code 2\nno such case", error: true);
                Look(view);
                Assert.Contains("Ran case 401, ✕ failed, exit code 2: no such case", Names(view));
                Kept();
                file.You("i", "[Request interrupted by user]");
                Look(view);
                Kept();
                file.You("v", "Try that one again.");
                Look(view);
                // The turn has ended under a selection: its steps stay open.
                Assert.Contains(Names(view), n => n.StartsWith("Worked for ", StringComparison.Ordinal));
                Kept();
            }
        });
    }

    [Fact]
    public void A_finished_turn_folds_its_steps_and_leaves_its_answer()
    {
        using var file = new SyntheticTranscript().You("u", "Go.").Says("a", "I look first.").Runs("1", "ls", "Lists the files").Ends("1", "a.txt").Says("b", "There is one file.");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                Assert.Contains("Ran ls", Names(view));
                var answer = WpfThread.All<RichTextBox>(view).Single(b => ChatView.TextOf(b.Document.ContentStart, b.Document.ContentEnd) == "There is one file.");
                file.You("v", "And now?");
                Look(view);
                Assert.DoesNotContain("Ran ls", Names(view));
                Assert.True(answer.IsVisible, "the answer's element was made anew");
                Click(Button(view, Names(view).Single(n => n.StartsWith("Worked for ", StringComparison.Ordinal))));
                view.UpdateLayout();
                Assert.Contains("Ran ls", Names(view));
            }
        });
    }

    [Fact]
    public void A_selection_across_code_copies_it_whole_in_both_directions()
    {
        using var file = new SyntheticTranscript().You("u", "How?").Says("a", "Before it.\n\n```python\nprint(\"one\")\nprint(\"two\")\n```\n\n- after\n- it");
        WpfThread.Run(() =>
        {
            var (view, window) = WpfThread.Chat(file.File, "idle");
            using (window)
            {
                const string all = "Before it.\nprint(\"one\")\nprint(\"two\")\n- after\n- it";
                var code = WpfThread.All<RichTextBox>(view).Single(b => AutomationProperties.GetName(b) == "Code: python");
                var box = WpfThread.All<RichTextBox>(view).Single(b => b.Document.Blocks.Count > 1);
                void Check()
                {
                    var (from, to) = (box.Document.ContentStart, box.Document.ContentEnd);
                    box.Selection.Select(from, to);
                    Assert.Equal(all, ChatView.TextOf(box.Selection.Start, box.Selection.End));
                    Assert.Equal(all, ChatView.TextOf(to, from));
                    box.Selection.Select(from, from);
                }
                Check();
                // The colours come later, and so may another wrapping.
                WpfThread.Until(() => ((Paragraph)code.Document.Blocks.FirstBlock).Inlines.Count > 1);
                Check();
                Assert.Equal("print(\"one\")\nprint(\"two\")", ChatView.TextOf(code.Document.ContentStart, code.Document.ContentEnd));
                Click(WpfThread.All<Button>(view).Single(b => AutomationProperties.GetName(b).StartsWith("Wrap long lines", StringComparison.Ordinal)));
                view.UpdateLayout();
                Check();
            }
        });
    }

    [Fact]
    public void A_message_sent_while_it_works_is_one_row_confirmed_once_also_after_a_restart()
    {
        var now = new DateTimeOffset(2026, 12, 1, 8, 10, 0, TimeSpan.Zero);
        var folder = Path.Combine(Path.GetTempPath(), $"reframe-drafts-{Guid.NewGuid():N}");
        using var file = new SyntheticTranscript().You("u", "Go.").Runs("1", "build", "Builds");
        try
        {
            WpfThread.Run(() =>
            {
                ChatThread Thread(ChatDrafts drafts) => new() { Id = "thread", Drafts = drafts, Conversation = () => "conversation", Provider = () => "anthropic", Status = () => "busy" };
                int Rows(ChatView view) => WpfThread.All<RichTextBox>(view).Count(b => b.IsVisible && ChatView.TextOf(b.Document.ContentStart, b.Document.ContentEnd) == "Also the docs.");
                var drafts = new ChatDrafts(folder, () => now);
                void Send() => drafts.End("thread", drafts.Begin("thread", "conversation", "Also the docs.").Id, SendOutcome.Written);
                var (view, window) = WpfThread.Chat(file.File, thread: Thread(drafts));
                using (window)
                {
                    Send();
                    now = now.AddSeconds(1);
                    Send();
                    view.UpdateLayout();
                    Assert.Equal(2, Rows(view));
                    file.WhileItWorked("q1", "Also the docs.", "2026-12-01T08:10:05.000Z");
                    Look(view);
                    // One is in the conversation, the other still on its way.
                    Assert.Equal(2, Rows(view));
                    Assert.Single(drafts.Of("thread").Waiting);
                }
                Assert.True(drafts.Flush(TimeSpan.FromSeconds(5)));
                // Reframe starts again and reads the same record again.
                drafts = new ChatDrafts(folder, () => now);
                drafts.Load(_ => true);
                (view, window) = WpfThread.Chat(file.File, thread: Thread(drafts));
                using (window)
                {
                    Assert.Single(drafts.Of("thread").Waiting);
                    Assert.Equal(2, Rows(view));
                    file.WhileItWorked("q2", "Also the docs.", "2026-12-01T08:10:09.000Z");
                    Look(view);
                    Assert.Empty(drafts.Of("thread").Waiting);
                    Assert.Equal(2, Rows(view));
                }
            });
        }
        finally
        {
            if (Directory.Exists(folder)) Directory.Delete(folder, true);
        }
    }

    [Fact]
    public void Two_windows_show_one_draft()
    {
        using var file = new SyntheticTranscript().You("u", "Go.");
        WpfThread.Run(() =>
        {
            var thread = new ChatThread { Id = "thread", Drafts = WpfThread.Drafts(), Conversation = () => "conversation" };
            var (one, first) = WpfThread.Chat(file.File, thread: thread);
            var (two, second) = WpfThread.Chat(file.File, thread: thread);
            TextBox Box(ChatView view) => WpfThread.All<TextBox>(view).Single(b => AutomationProperties.GetName(b) == "Message");
            using (first)
            using (second)
            {
                Box(one).Text = "half a thou";
                Assert.Equal("half a thou", Box(two).Text);
                Box(two).Text = "";
                Assert.Equal("", Box(one).Text);
            }
        });
    }

    [Fact]
    public void A_refused_send_leaves_the_text_and_says_so()
    {
        using var file = new SyntheticTranscript().You("u", "Go.");
        WpfThread.Run(() =>
        {
            var thread = new ChatThread { Id = "thread", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Status = () => "idle", Send = (_, _) => false };
            var (view, window) = WpfThread.Chat(file.File, thread: thread);
            using (window)
            {
                var box = WpfThread.All<TextBox>(view).Single(b => AutomationProperties.GetName(b) == "Message");
                box.Text = "keep me";
                Click(Button(view, "Send (Enter)"));
                view.UpdateLayout();
                Assert.Equal("keep me", box.Text);
                Assert.Contains(WpfThread.All<TextBlock>(view), t => t.Text.StartsWith("Not sent: ", StringComparison.Ordinal));
            }
        });
    }

    [Fact]
    public void A_turn_that_waits_for_you_has_not_ended()
    {
        using var file = new SyntheticTranscript().You("u", "Go.").Runs("1", "rm x", "Deletes");
        WpfThread.Run(() =>
        {
            var status = "waiting";
            var (view, window) = WpfThread.Chat(file.File, thread: new ChatThread { Id = "thread", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Status = () => status });
            using (window)
            {
                bool Says(string text) => WpfThread.All<TextBlock>(view).Any(t => t.IsVisible && t.Text.StartsWith(text, StringComparison.Ordinal));
                Assert.True(Says("The session is waiting for you"));
                Assert.False(Says("Ended without an answer") || Says("Working"));
                status = "idle";
                view.StatusChanged();
                view.UpdateLayout();
                Assert.True(Says("Ended without an answer"));
            }
        });
    }

    [Fact]
    public void A_link_opens_a_document_and_never_runs_a_program()
    {
        var folder = Directory.CreateTempSubdirectory("reframe-links-").FullName;
        using var file = new SyntheticTranscript().You("u", "Go.");
        var launch = ChatView.Launch;
        try
        {
            foreach (var name in new[] { "notes.md", "build.ps1", "tool.exe", "short.lnk" }) File.WriteAllText(Path.Combine(folder, name), "x");
            WpfThread.Run(() =>
            {
                var asked = new List<string>();
                ChatView.Launch = info => asked.Add($"{info.FileName} {info.Arguments}".Trim());
                var (view, window) = WpfThread.Chat(file.File, "idle");
                using (window)
                {
                    List<string> Asks(string path, bool inFolder = false)
                    {
                        asked.Clear();
                        var open = view.OpenAsync(path, inFolder);
                        WpfThread.Until(() => open.IsCompleted);
                        return [.. asked];
                    }
                    string At(string name) => Path.Combine(folder, name);
                    Assert.Equal([At("notes.md")], Asks(At("notes.md")));
                    Assert.Equal([$"explorer.exe /select,\"{At("notes.md")}\""], Asks(At("notes.md"), true));
                    foreach (var name in new[] { "build.ps1", "tool.exe", "short.lnk" }) Assert.Equal([$"explorer.exe /select,\"{At(name)}\""], Asks(At(name)));
                    Assert.Equal([$"explorer.exe \"{folder}\""], Asks(folder));
                    Assert.Empty(Asks(At("gone.txt")));
                    Assert.Contains(WpfThread.All<TextBlock>(view), t => t.Text.EndsWith("is not there (any more).", StringComparison.Ordinal));
                }
            });
        }
        finally
        {
            ChatView.Launch = launch;
            Directory.Delete(folder, true);
        }
    }
}
