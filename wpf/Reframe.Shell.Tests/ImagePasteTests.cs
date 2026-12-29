using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Images typed into a prompt that answers as Claude Code's does: a mark for one it took, some looks later; the path for one
/// it did not.</summary>
public sealed class ImagePasteTests : IDisposable
{
    readonly string folder = Directory.CreateTempSubdirectory("reframe-images-").FullName;

    public void Dispose() => Directory.Delete(folder, true);

    sealed class Prompt
    {
        static readonly string Rule = new('─', 60);
        readonly Queue<string> coming = new();
        int looks;
        public List<string> Rows = [""];
        public int Slow = 1;
        public string Refuses = "none";
        public string? Stopped, StopsAfter;
        public bool Asks, Stuck;
        public readonly List<string> Written = [];

        public Task Write(string data)
        {
            Written.Add(data);
            if (data == "\u0015")
            {
                // The cursor's row, or the end of the one before it.
                if (Stuck) return Task.CompletedTask;
                if (Rows[^1].Length > 0) Rows[^1] = "";
                else if (Rows.Count > 1) Rows.RemoveAt(Rows.Count - 1);
                return Task.CompletedTask;
            }
            var path = data.Replace("\u001b[200~", "").Replace("\u001b[201~", "");
            coming.Enqueue(path);
            if (StopsAfter == path) Stopped = "The session is not running.";
            return Task.CompletedTask;
        }

        public Task<(string, int)?> Look()
        {
            if (coming.Count > 0 && ++looks % Slow == 0)
            {
                var path = coming.Dequeue();
                Rows[^1] += path == Refuses ? path : $"[Image #{Written.Count + 6}]";
            }
            var prompt = Asks ? "Do you want to proceed?\r\n❯ 1. Yes" : $"{Rule}\r\n❯\u00a0{string.Join("\r\n  ", Rows)}\u001b[0;7m \u001b[0m\r\n{Rule}\r\n  hints";
            return Task.FromResult<(string, int)?>(("before\r\n" + prompt, 40));
        }

        public ImagePaste Paste => new(Write, Look, async () => await Task.Yield(), () => Stopped) { Patience = TimeSpan.FromSeconds(Stuck || Slow > 1000 ? 0.2 : 20), Settled = TimeSpan.Zero };

        public Task<ImagePaste.Outcome> Put(params string[] paths) => Paste.PutInAsync([.. paths.Select(p => (p, p))]);
    }

    [Fact]
    public async Task Each_image_is_a_paste_of_its_own_after_the_one_before_was_taken()
    {
        var prompt = new Prompt { Slow = 5 };
        Assert.Equal(default, await prompt.Put("a.png", "b.png", "c.png"));
        Assert.Equal(["\u001b[200~a.png\u001b[201~", "\u001b[200~b.png\u001b[201~", "\u001b[200~c.png\u001b[201~"], prompt.Written);
        Assert.Equal("[Image #7][Image #8][Image #9]", string.Concat(prompt.Rows));
    }

    [Fact]
    public async Task One_that_is_not_taken_is_named_and_the_prompt_is_left_empty()
    {
        var prompt = new Prompt { Refuses = "b.png" };
        var outcome = await prompt.Put("a.png", "b.png", "c.png");
        Assert.Contains("b.png", outcome.Error);
        Assert.False(outcome.Left);
        Assert.DoesNotContain(prompt.Written, w => w.Contains("c.png"));
        Assert.Equal([""], prompt.Rows);
    }

    [Fact]
    public async Task One_that_never_shows_ends_the_wait()
    {
        var outcome = await new Prompt { Slow = 100_000_000 }.Put("a.png");
        Assert.Contains("a.png", outcome.Error);
        // The prompt is empty now, but the image can still come.
        Assert.True(outcome.Left);
    }

    [Theory]
    [InlineData("what I write", "")]
    [InlineData("first", "second")]
    [InlineData("[Image #3]", "")]
    public async Task A_text_of_yours_is_never_cleared(string first, string second)
    {
        var prompt = new Prompt { Rows = [first, second] };
        Assert.NotNull((await prompt.Put("a.png")).Error);
        Assert.Empty(prompt.Written);
        Assert.Equal([first, second], prompt.Rows);
    }

    [Fact]
    public async Task A_stop_takes_out_what_was_written_and_says_why()
    {
        var prompt = new Prompt { StopsAfter = "b.png" };
        var outcome = await prompt.Put("a.png", "b.png");
        Assert.Equal("The session is not running.", outcome.Error);
        prompt = new Prompt { Stopped = "Reframe is stopping." };
        Assert.Equal(new("Reframe is stopping."), await prompt.Put("a.png"));
        Assert.Empty(prompt.Written);
    }

    [Fact]
    public async Task What_cannot_be_taken_out_is_told()
    {
        var prompt = new Prompt { Refuses = "a.png", Stuck = true };
        Assert.True((await prompt.Put("a.png")).Left);
        // A question came up over the prompt: no key goes to it.
        prompt = new Prompt { StopsAfter = "a.png" };
        var paste = new ImagePaste(async data =>
        {
            await prompt.Write(data);
            prompt.Asks = true;
        }, prompt.Look, async () => await Task.Yield(), () => prompt.Stopped);
        Assert.True((await paste.PutInAsync([("a.png", "a.png")])).Left);
        Assert.Single(prompt.Written);
    }

    [Fact]
    public void A_file_that_is_no_image_is_refused_before_anything_is_written()
    {
        string Write(string name, params byte[] data)
        {
            var file = Path.Combine(folder, name);
            File.WriteAllBytes(file, data);
            return file;
        }
        Assert.Null(ImageFile.Refusal(Write("a.png", 0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0, 0)));
        Assert.Null(ImageFile.Refusal(Write("a.jpg", 0xFF, 0xD8, 0xFF, 0xE0)));
        Assert.Null(ImageFile.Refusal(Write("a.webp", "RIFF1234WEBP"u8.ToArray())));
        Assert.Contains("not a picture", ImageFile.Refusal(Write("text.png", "some text in it"u8.ToArray())));
        Assert.Contains("not a picture", ImageFile.Refusal(Write("empty.png")));
        Assert.Contains("not there", ImageFile.Refusal(Path.Combine(folder, "none.png")));
        Assert.Contains("not there", ImageFile.Refusal(Path.Combine(folder, "none", "none.png")));
        Assert.True(ImageFile.Is("C:\\x\\A.PNG"));
        Assert.False(ImageFile.Is("C:\\x\\a.pdf"));
    }

    [Theory]
    [InlineData("[Image #1] what is this", 1, "what is this")]
    [InlineData("[Image #7][Image #8]\n\nBoth.", 2, "Both.")]
    [InlineData("[Image #7]", 1, "")]
    [InlineData("[Image #7] text", 2, null)]
    [InlineData("[Image #7] [Image #8] text", 1, null)]
    [InlineData("text [Image #7]", 1, null)]
    public void The_words_after_a_messages_images(string recorded, int images, string? words) => Assert.Equal(words, ImageMarks.After(recorded, images));

    [Theory]
    [InlineData("[Image #7] What is this?\n[image]", 1, "What is this?")]
    [InlineData("Compare [Image #4] with [Image #5].\n[image]\n[image]", 2, "Compare image 1 with image 2.")]
    [InlineData("[Image #4]\n[image]", 1, "")]
    [InlineData("What does [Image #4] mean?", 0, "What does [Image #4] mean?")]
    public void A_message_shown_with_its_images_has_no_marks(string text, int images, string words) => Assert.Equal(words, ImageMarks.Words(text, images));

    [Fact]
    public void The_text_in_the_prompt_is_read_off_the_screen()
    {
        var rule = new string('─', 30);
        string Screen(string prompt) => $"old\r\n{rule}\r\n{prompt}\r\n{rule}\r\n  hints";
        Assert.Equal((1, false), ImageMarks.In(PromptScreen.TextOf(Screen("❯\u00a0[Image\u001b[1C#1]\u001b[0;7m \u001b[0m"), 40)!));
        // A mark that the row's end cuts in two.
        Assert.Equal((2, false), ImageMarks.In(PromptScreen.TextOf(Screen("❯\u00a0[Image #1][Image\r\n  #2]"), 40)!));
        Assert.Equal((1, true), ImageMarks.In(PromptScreen.TextOf(Screen("❯\u00a0[Image #1]C:\\x\\text.png"), 40)!));
        Assert.Null(PromptScreen.TextOf("Do you want to proceed?\r\n❯ 1. Yes", 40));
        Assert.Null(PromptScreen.TextOf(Screen("Do you want to proceed?\r\n❯ 1. Yes"), 40));
    }

    [Fact]
    public void The_same_picture_is_saved_once_and_kept_while_a_draft_needs_it()
    {
        var first = Drops.SaveOnce("picture.png", [1, 2, 3], folder)!;
        Assert.Equal(first, Drops.SaveOnce("picture.png", [1, 2, 3], folder));
        Assert.NotEqual(first, Drops.SaveOnce("picture.png", [1, 2, 4], folder));
        var (old, now) = (new DateTime(2026, 11, 1, 0, 0, 0, DateTimeKind.Utc), new DateTime(2026, 12, 1, 0, 0, 0, DateTimeKind.Utc));
        var elsewhere = Path.Combine(Directory.CreateDirectory(Path.Combine(folder, "mine")).FullName, "own.png");
        File.WriteAllBytes(elsewhere, [1]);
        File.SetLastWriteTimeUtc(elsewhere, old);
        File.SetLastWriteTimeUtc(first, old);
        Directory.SetLastWriteTimeUtc(Path.GetDirectoryName(first)!, old);
        // A clean-up goes by the folder's age. A file of yours is not touched, a missing one is no error.
        Drops.Keep([first, Path.Combine(folder, "none", "x.png")], now, folder);
        Drops.Keep([elsewhere], now, Path.Combine(folder, "drops"));
        Assert.Equal(now, Directory.GetLastWriteTimeUtc(Path.GetDirectoryName(first)!));
        Assert.Equal(old, File.GetLastWriteTimeUtc(elsewhere));
    }
}
