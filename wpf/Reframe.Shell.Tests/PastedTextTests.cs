using System.IO;
using System.Text;
using System.Text.Json;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Reframe.Shell;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public sealed class PastedTextTests
{
    [Fact]
    public void Splits_pasted_blocks_with_words_before_between_and_after()
    {
        var input = "Look at these two:\n<pasted_content id=\"a1b2\">\nline 1\nline 2\n</pasted_content id=\"a1b2\">\nand also:\n<pasted_content id=\"c3d4\">\nonly one\n</pasted_content id=\"c3d4\">\nthanks";
        var pieces = PastedText.Split(input);
        Assert.Equal(5, pieces.Count);
        Assert.Equal(new PastedPiece("Look at these two:\n", false), pieces[0]);
        Assert.Equal(new PastedPiece("line 1\nline 2", true), pieces[1]);
        Assert.Equal(new PastedPiece("\nand also:\n", false), pieces[2]);
        Assert.Equal(new PastedPiece("only one", true), pieces[3]);
        Assert.Equal(new PastedPiece("\nthanks", false), pieces[4]);
        Assert.Equal("Look at these two:\nline 1\nline 2\nand also:\nonly one\nthanks", PastedText.Plain(input));
        Assert.Equal(2, PastedText.LineCount(pieces[1].Text));
        Assert.Equal(1, PastedText.LineCount(pieces[3].Text));
    }

    [Fact]
    public void Invalid_mismatched_and_nested_blocks_follow_P3()
    {
        var mismatched = "<pasted_content id=\"a1\">\nhello\n</pasted_content id=\"b2\">";
        Assert.Equal([new PastedPiece(mismatched, false)], PastedText.Split(mismatched));
        Assert.Equal(mismatched, PastedText.Plain(mismatched));

        var unclosed = "before <pasted_content id=\"a1\">\nhello";
        Assert.Equal([new PastedPiece(unclosed, false)], PastedText.Split(unclosed));

        var nested = "<pasted_content id=\"outer\">\n<pasted_content id=\"inner\">\nhi\n</pasted_content id=\"inner\">\n</pasted_content id=\"outer\">";
        var pieces = PastedText.Split(nested);
        Assert.Single(pieces);
        Assert.True(pieces[0].IsPasted);
        Assert.Equal("<pasted_content id=\"inner\">\nhi\n</pasted_content id=\"inner\">", pieces[0].Text);
    }

    [Fact]
    public void Recognizes_reframe_messages_inside_a_single_pasted_block_and_extracts_sender_P1_P4()
    {
        var wrapped = "<pasted_content id=\"d8d8\">\n[message from the Reframe thread \"Worker\"; answer it with message_thread to \"Worker\"]\nAll done.\n</pasted_content id=\"d8d8\">";
        var parsed = InjectedMessage.Parse(wrapped);
        Assert.NotNull(parsed);
        Assert.Equal("Message from Worker", parsed!.Title);
        Assert.Equal("All done.", parsed.Body);
        Assert.True(PromptHistory.IsReframes(wrapped));

        var noAnswer = "[message from the Reframe thread \"Fix \"quoted\" bug\"; it needs no answer]\nFYI";
        var parsedNoAnswer = InjectedMessage.Parse(noAnswer);
        Assert.Equal("Message from Fix \"quoted\" bug", parsedNoAnswer!.Title);

        var quotedReply = "[message from the Reframe thread \"Fix \"quoted\" bug\"; answer it with message_thread to \"Fix \"quoted\" bug\"]\nCheck this";
        var parsedQuoted = InjectedMessage.Parse(quotedReply);
        Assert.Equal("Message from Fix \"quoted\" bug", parsedQuoted!.Title);

        var opened = "[opened by the Reframe thread \"Reframe\" on Claude (Anthropic); answer it with message_thread to \"Reframe\"; you are the thread \"Child\"]\nTask";
        Assert.Equal("Message from Reframe", InjectedMessage.Parse(opened)!.Title);

        // A Reframe message that itself quotes a pasted_content block stays a Reframe message.
        var quoting = "<pasted_content id=\"outer\">\n[message from the Reframe thread \"Reviewer\"; it needs no answer]\nSaw <pasted_content id=\"inner\">\nfoo\n</pasted_content id=\"inner\">\n</pasted_content id=\"outer\">";
        var parsedQuoting = InjectedMessage.Parse(quoting);
        Assert.NotNull(parsedQuoting);
        Assert.Equal("Message from Reviewer", parsedQuoting!.Title);
        Assert.Contains("<pasted_content id=\"inner\">", parsedQuoting.Body);

        // User words before a pasted block holding a Reframe header is NOT a Reframe message.
        var userQuoting = "Why did it say:\n<pasted_content id=\"d8d8\">\n[Reframe: note]\n</pasted_content id=\"d8d8\">";
        Assert.Null(InjectedMessage.Parse(userQuoting));

        // #935: Sender name containing quotes, `" on `, and `"; ` is not truncated.
        const string trickyName = "Check \"Save\" on exit; \"warn\"; ok";
        var trickyReply = $"[message from the Reframe thread \"{trickyName}\"; answer it with message_thread to \"{trickyName}\"]\nDone";
        Assert.Equal("Message from " + trickyName, InjectedMessage.Parse(trickyReply)!.Title);
        var trickyNoAnswer = $"[message from the Reframe thread \"{trickyName}\"; it needs no answer]\nDone";
        Assert.Equal("Message from " + trickyName, InjectedMessage.Parse(trickyNoAnswer)!.Title);
        var trickyOpened = $"[opened by the Reframe thread \"{trickyName}\" on Claude (Anthropic); answer it with message_thread to \"{trickyName}\"; you are the thread \"Worker\"]\nGo";
        Assert.Equal("Message from " + trickyName, InjectedMessage.Parse(trickyOpened)!.Title);

        // #943: A literal inner pasted block containing a Reframe header inside an outer paste stays the user's text.
        var doubleWrapped = "<pasted_content id=\"outer\">\n<pasted_content id=\"inner\">\n[Reframe: example]\n</pasted_content id=\"inner\">\n</pasted_content id=\"outer\">";
        Assert.Null(InjectedMessage.Parse(doubleWrapped));
        Assert.False(PromptHistory.IsReframes(doubleWrapped));

        // B9: CronCreate scheduled job named after its prompt, with no thread id.
        var cronJob = "<pasted_content id=\"c1c1\">\n[Reframe: a scheduled job of the thread b8bd3ad3-1111-2222-3333-444444444444]\nCheck the nightly build and report failures.\n</pasted_content id=\"c1c1\">";
        var parsedJob = InjectedMessage.Parse(cronJob);
        Assert.NotNull(parsedJob);
        Assert.Equal("Scheduled job: Check the nightly build and report failures.", parsedJob!.Title);
        Assert.DoesNotContain("b8bd3ad3", parsedJob.Title);
        Assert.Equal("Check the nightly build and report failures.", parsedJob.Body);
    }

    [Fact]
    public void Strips_pasted_tags_in_draft_matching_snippet_fork_digest_and_first_prompt_P5()
    {
        var raw = "Fix this:\n<pasted_content id=\"99aa\">\nline one\nline two\n</pasted_content id=\"99aa\">";
        Assert.True(ChatDrafts.Same("Fix this:\nline one\nline two", raw));
        Assert.Equal("Fix this: line one line two", TranscriptIndex.Snippet(raw));

        var line = JsonSerializer.Serialize(new { type = "user", uuid = "u1", message = new { role = "user", content = raw } });
        var (again, _) = TranscriptFork.Again(Encoding.UTF8.GetBytes(line), _ => null);
        Assert.Equal("Fix this:\nline one\nline two", again);
        Assert.DoesNotContain("pasted_content", again);

        var digest = ThreadDigest.Render([new UserMessageItem { Text = raw }], 5);
        Assert.Contains("Fix this:\nline one\nline two", digest);
        Assert.DoesNotContain("pasted_content", digest);

        Assert.Equal("Fix this:\nline one\nline two", OpenedThreadCheck.FirstPrompt([line]));

        // A pasted block containing a <command-name> tag is not a ClientCommand; it stays a pasted card and stays in full.
        var pastedWithCommandTag = "<pasted_content id=\"ab12\">\nlog:\n<command-name>/compact</command-name>\ndone\n</pasted_content id=\"ab12\">";
        Assert.Null(ClientCommand.Parse(pastedWithCommandTag));
        Assert.Single(PastedText.Split(pastedWithCommandTag), p => p.IsPasted);
        Assert.Equal("log:\n<command-name>/compact</command-name>\ndone", PastedText.Plain(pastedWithCommandTag));

        // A typed command whose arguments hold a pasted block strips the tags.
        var typedWithPaste = "<command-name>/review</command-name><command-args>check <pasted_content id=\"cd34\">\nfoo\nbar\n</pasted_content id=\"cd34\"></command-args>";
        var parsedCmd = ClientCommand.Parse(typedWithPaste);
        Assert.NotNull(parsedCmd);
        Assert.Equal(ClientCommand.What.Typed, parsedCmd!.Kind);
        Assert.Equal("/review check foo\nbar", parsedCmd.Text);
    }

    [Fact]
    public void Chat_view_renders_pasted_cards_and_wrapped_reframe_messages_without_tags()
    {
        var dir = Path.Combine(Path.GetTempPath(), "reframe-pasted-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(dir);
        var file = Path.Combine(dir, "pasted.jsonl");
        try
        {
            var pastedBody = string.Join("\n", Enumerable.Range(1, 24).Select(i => $"Log line {i}: worker completed step {i}"));
            var userMsg = $"Please check this log:\n<pasted_content id=\"d8d8\">\n{pastedBody}\n</pasted_content id=\"d8d8\">\nand tell me why it failed.";
            var reframeMsg = "<pasted_content id=\"f001\">\n[message from the Reframe thread \"Auditor\"; answer it with message_thread to \"Auditor\"]\nNo blockers found.\n</pasted_content id=\"f001\">";
            string Line(string type, string uuid, string content) =>
                JsonSerializer.Serialize(new { type, uuid, timestamp = "2026-12-29T04:00:00Z", message = new { role = type, content } });
            File.WriteAllLines(file, [
                Line("user", "u1", userMsg),
                Line("assistant", "a1", "I checked the 24 lines and found the cause."),
                Line("user", "u2", reframeMsg),
                Line("assistant", "a2", "Acknowledged."),
            ]);

            WpfThread.Run(() =>
            {
                var view = new ChatView(new ChatThread
                {
                    Id = "pasted-test", Drafts = WpfThread.Drafts(), Conversation = () => "pasted", Provider = () => "anthropic",
                    Title = () => "Pasted", Status = () => "idle", Model = () => new("Opus 5.6 · medium"),
                }) { Transcript = file };
                using var host = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("pasted", 780, 640) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = view };
                var until = DateTime.UtcNow.AddMilliseconds(600);
                WpfThread.Until(() => DateTime.UtcNow > until);
                view.UpdateLayout();

                var texts = WpfThread.All<TextBlock>(view).Select(t => t.Text).ToList();
                Assert.Contains(texts, t => t.Contains("Pasted text · 24 lines"));
                Assert.Contains(texts, t => t.Contains("Message from Auditor"));
                Assert.Contains(texts, t => t.Contains("Sent by Auditor"));
                Assert.DoesNotContain(texts, t => t.Contains("pasted_content") || t.Contains("d8d8") || t.Contains("f001"));

                if (Environment.GetEnvironmentVariable("REFRAME_PICTURES") is { Length: > 0 } folder)
                {
                    Directory.CreateDirectory(folder);
                    var picture = new RenderTargetBitmap(780, 640, 96, 96, PixelFormats.Pbgra32);
                    picture.Render(view);
                    var encoder = new PngBitmapEncoder { Frames = { BitmapFrame.Create(picture) } };
                    using var stream = File.Create(Path.Combine(folder, "chat-pasted-text.png"));
                    encoder.Save(stream);
                }
            });
        }
        finally
        {
            try { Directory.Delete(dir, true); } catch (IOException) { }
        }
    }
}
