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
        int looks, taken;
        public List<string> Rows = [""];
        public int Slow = 1;
        public string Refuses = "none";
        public string? Stopped, StopsAfter;
        public bool Asks, Stuck;
        /// <summary>A menu below the prompt once so many images are in, while the prompt stays drawn (#928).</summary>
        public int MenuAfter = 100;
        /// <summary>Once so many are in, one goes again.</summary>
        public int LosesAfter = 100;
        public readonly List<string> Written = [];
        /// <summary>Whether the message may still go in with so many images.</summary>
        public Func<int, Task<string?>> Ready = _ => Task.FromResult<string?>(null);
        /// <summary>The menu of a reached limit in the prompt's place once so many images are in; Esc closes it.</summary>
        public int LimitAfter = 100;

        public Task Write(string data)
        {
            Written.Add(data);
            if (data == "\u001b")
            {
                LimitAfter = 100;
                return Task.CompletedTask;
            }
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
                taken++;
            }
            else if (taken >= LosesAfter) Rows = [""];
            if (taken >= LimitAfter) return Task.FromResult<(string, int)?>(("What do you want to do?\r\n\r\n  ❯ 1. Stop and wait for limit to reset\r\n    2. Upgrade your plan\r\n\r\n  Enter to confirm · Esc to cancel\r\n", 40));
            var below = taken >= MenuAfter ? "\r\n  ❯ Update now\r\n    Later\r\n  Enter to confirm · Esc to cancel" : "";
            var prompt = Asks ? "Do you want to proceed?\r\n❯ 1. Yes" : $"{Rule}\r\n❯\u00a0{string.Join("\r\n  ", Rows)}\u001b[0;7m \u001b[0m\r\n{Rule}\r\n  hints{below}";
            return Task.FromResult<(string, int)?>(("before\r\n" + prompt, 40));
        }

        PromptTyper? typer;
        /// <summary>One for the images and the text.</summary>
        public PromptTyper Typer => typer ??= TyperOf();

        public PromptTyper TyperOf(Func<string, Task>? write = null, Func<Task<(string Data, int Rows)?>>? look = null, Action<DateTimeOffset?>? limit = null, SendCheck? check = null) =>
            typer = new(write ?? Write, look ?? (async () => await Look()), async () => await Task.Yield(), gemini: false, limit ?? (_ => { }), check ?? new SendCheck(() => null, () => null, () => null), () => 7)
                { Settles = TimeSpan.FromSeconds(0.05), Patience = TimeSpan.FromSeconds(0.1), Closing = TimeSpan.FromSeconds(0.05) };

        /// <summary>As the chat asks before a message goes on.</summary>
        public Func<int, Task<string?>> AsksTyper => async n => (await Typer.ReadyAsync(new SentText("", n), n))?.Why;

        public Task<ImagePaste.Outcome> Put(params string[] paths) =>
            new ImagePaste(Typer, async () => await Task.Yield(), () => Stopped, Ready) { Patience = TimeSpan.FromSeconds(Stuck || Slow > 1000 || MenuAfter < 100 ? 0.2 : 20), Settled = TimeSpan.Zero }
                .PutInAsync([.. paths.Select(p => (p, p))]);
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
    public async Task A_menu_below_the_prompt_gets_neither_the_next_image_nor_a_key_to_clear()
    {
        var prompt = new Prompt { MenuAfter = 1 };
        var outcome = await prompt.Put("a.png", "b.png");
        Assert.NotNull(outcome.Error);
        Assert.True(outcome.Left);
        Assert.Equal(["\u001b[200~a.png\u001b[201~"], prompt.Written);
    }

    /// <summary>The menu of a limit comes up after an image, the last one too: it is closed, and neither text nor Enter follows (#941).</summary>
    [Theory]
    [InlineData(1)]
    [InlineData(2)]
    public async Task A_limit_reached_after_an_image_takes_the_images_out_again(int after)
    {
        var prompt = new Prompt { LimitAfter = after };
        DateTimeOffset? limit = null;
        prompt.TyperOf(limit: _ => limit = DateTimeOffset.Now.AddHours(1), check: new SendCheck(() => limit, () => null, () => null));
        prompt.Ready = prompt.AsksTyper;
        var outcome = await prompt.Put("a.png", "b.png");
        Assert.Contains("usage limit", outcome.Error);
        Assert.Equal(after, prompt.Written.Count(w => w.Contains(".png")));
        Assert.Equal([""], prompt.Rows);
        Assert.DoesNotContain("\r", prompt.Written);
    }

    /// <summary>What goes before the Enter of a message with images: all of them, and nothing over the prompt.</summary>
    [Theory]
    [InlineData("", 100, 100, Delivery.Taken)]
    [InlineData("Look.", 100, 100, Delivery.Taken)]
    [InlineData("", 1, 100, Delivery.NotSeen)]
    [InlineData("", 100, 1, Delivery.NotSeen)]
    [InlineData("Look.", 100, 1, Delivery.NotSeen)]
    [InlineData("Look.", 100, 2, Delivery.NotSeen)]
    public async Task Enter_goes_to_a_prompt_that_holds_every_image(string text, int menuAfter, int losesAfter, Delivery expected)
    {
        // It takes the text as it is.
        var prompt = new Prompt { MenuAfter = menuAfter, LosesAfter = losesAfter, Refuses = text };
        await prompt.Put("a.png");
        var typer = prompt.Typer;
        var sent = new SentText(text, 1);
        var goes = await typer.ReadyAsync(sent, 1) is null && await typer.PasteAsync(sent) is null && await typer.SeenAsync(sent);
        Assert.Equal(expected, goes ? await typer.EnterAsync(sent, Task.CompletedTask) : Delivery.NotSeen);
        Assert.Equal(expected == Delivery.Taken, prompt.Written.Contains("\r"));
    }

    /// <summary>The sign-in is lost, or the message withdrawn, while the last look before the next image is waited for (#996).</summary>
    [Fact]
    public async Task What_may_not_go_any_more_is_asked_after_the_last_look()
    {
        var prompt = new Prompt();
        var looks = 0;
        // Of the second image: the look that shows the first one's mark still.
        prompt.TyperOf(look: async () =>
        {
            if (prompt.Written.Count == 1 && prompt.Rows[^1].Length > 0 && ++looks == 1) prompt.Stopped = "It was not sent, as ChatGPT is not signed in.";
            return await prompt.Look();
        });
        Assert.Equal(new("It was not sent, as ChatGPT is not signed in."), await prompt.Put("a.png", "b.png"));
        Assert.DoesNotContain(prompt.Written, w => w.Contains("b.png"));
        Assert.Equal([""], prompt.Rows);
    }

    /// <summary>Both images were seen, then you take one out, while it is asked whether the message may still go (#927). What is left is yours.</summary>
    [Fact]
    public async Task One_image_left_of_two_is_not_taken_out()
    {
        var prompt = new Prompt();
        prompt.Ready = n =>
        {
            if (n == 2) prompt.Rows = ["[Image #7]"];
            return prompt.AsksTyper(n);
        };
        var outcome = await prompt.Put("a.png", "b.png");
        Assert.NotNull(outcome.Error);
        Assert.True(outcome.Left);
        Assert.Equal(["[Image #7]"], prompt.Rows);
        Assert.Equal(2, prompt.Written.Count);
    }

    /// <summary>The prompt was seen empty after the images: the same number of images there later is not known to be these.</summary>
    [Theory]
    [InlineData(1)]
    [InlineData(2)]
    public async Task Images_that_come_after_an_empty_prompt_are_not_sent_and_not_taken_out(int at)
    {
        var prompt = new Prompt();
        prompt.Ready = async n =>
        {
            if (n != at) return await prompt.AsksTyper(n);
            var theirs = prompt.Rows;
            prompt.Rows = [""];
            await prompt.Typer.SeeAsync();
            prompt.Rows = theirs;
            return await prompt.AsksTyper(n);
        };
        var outcome = await prompt.Put("a.png", "b.png");
        Assert.NotNull(outcome.Error);
        Assert.True(outcome.Left);
        Assert.Equal(at, prompt.Written.Count);
        Assert.NotEqual([""], prompt.Rows);
    }

    /// <summary>The first images go while the next one is on its way: nothing more is written.</summary>
    [Fact]
    public async Task Images_that_go_while_the_next_one_comes_end_the_message()
    {
        var prompt = new Prompt { Slow = 3 };
        prompt.TyperOf(look: async () =>
        {
            if (prompt.Written.Count == 2 && prompt.Rows[^1].Length > 0) prompt.Rows = ["what I write"];
            return await prompt.Look();
        });
        Assert.True((await prompt.Put("a.png", "b.png")).Left);
        Assert.Equal(2, prompt.Written.Count);
    }

    /// <summary>The images were seen, and the text behind them comes to a prompt without them: no Enter, no key to clear.</summary>
    [Fact]
    public async Task A_text_whose_images_went_is_neither_sent_nor_taken_out()
    {
        var prompt = new Prompt { Refuses = "Look." };
        Assert.Equal(default, await prompt.Put("a.png"));
        var sent = new SentText("Look.", 1);
        Assert.Null(await prompt.Typer.ReadyAsync(sent, 1));
        prompt.Rows = [""];
        Assert.Null(await prompt.Typer.PasteAsync(sent));
        Assert.False(await prompt.Typer.SeenAsync(sent));
        Assert.False(await prompt.Typer.TakeOutAsync());
        Assert.Equal(["Look."], prompt.Rows);
        Assert.Equal(2, prompt.Written.Count);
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
        prompt.TyperOf(async data =>
        {
            await prompt.Write(data);
            prompt.Asks = true;
        });
        Assert.True((await prompt.Put("a.png")).Left);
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
    [InlineData("Format example:\n[image]\nend", 0, "Format example:\n[image]\nend")]
    [InlineData("Format example:\n[image]\n[image]", 1, "Format example:\n[image]")]
    [InlineData("[Image #1]\n[Image #2]", 1, "[Image #2]")]
    public void A_message_shown_with_its_images_has_no_marks(string text, int images, string words) => Assert.Equal(words, ImageMarks.Words(text, images));

    [Fact]
    public void The_text_in_the_prompt_is_read_off_the_screen()
    {
        var rule = new string('─', 30);
        string Screen(string prompt) => $"old\r\n{rule}\r\n{prompt}\r\n{rule}\r\n  hints";
        (int, bool) Marks(string prompt) => ImageMarks.In(ClientScreen.Of(Screen(prompt), 40).Text);
        Assert.Equal((1, false), Marks("❯\u00a0[Image\u001b[1C#1]\u001b[0;7m \u001b[0m"));
        // A mark that the row's end cuts in two.
        Assert.Equal((2, false), Marks("❯\u00a0[Image #1][Image\r\n  #2]"));
        Assert.Equal((1, true), Marks("❯\u00a0[Image #1]C:\\x\\text.png"));
        Assert.Equal(Standing.Other, ClientScreen.Of("Do you want to proceed?\r\n❯ 1. Yes", 40).At);
        Assert.Equal(Standing.Other, ClientScreen.Of(Screen("Do you want to proceed?\r\n❯ 1. Yes"), 40).At);
    }

    [Fact]
    public void The_same_picture_is_saved_once_and_counts_as_used_again()
    {
        var first = Drops.SaveOnce("picture.png", [1, 2, 3], folder)!;
        var old = new DateTime(2026, 11, 1, 0, 0, 0, DateTimeKind.Utc);
        Directory.SetLastWriteTimeUtc(Path.GetDirectoryName(first)!, old);
        Assert.Equal(first, Drops.SaveOnce("picture.png", [1, 2, 3], folder));
        Assert.NotEqual(first, Drops.SaveOnce("picture.png", [1, 2, 4], folder));
        Assert.True(Directory.GetLastWriteTimeUtc(Path.GetDirectoryName(first)!) > old);
    }
}
