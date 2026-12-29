using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What became of a text that was typed in. NotSeen: it did not stand in the prompt, so it got no Enter. Still: it stands there after
/// all its Enters. Unsure: it got its Enter, and then the screen did not tell; it is neither delivered nor typed again (#929).</summary>
public enum Delivery { Taken, NotSeen, Still, Unsure }

/// <summary>
/// Types into a thread's prompt and nowhere else. One look (<see cref="ClientScreen"/>, <see cref="SentText"/>) decides before every key: a paste
/// goes only in an empty prompt, Enter only after the whole text that Reframe put there, and only that is taken out again (#926, #927, #928):
/// what was pasted here, or what a record of an earlier send tells (<see cref="UnsureDelivery.Own"/>). A text that only looks like it is the user's.
/// A menu that takes the keys (a limit, a question, a dialog) gets neither.
/// </summary>
/// <param name="write">Writes into the session.</param>
/// <param name="look">The session's screen as it is now; null when it cannot be read.</param>
/// <param name="output">Ends when the session writes something, or after a moment.</param>
/// <param name="limitSeen">Told when the menu of a reached limit is seen, with its reset if the screen tells.</param>
/// <param name="limited">Until when the thread's provider takes nothing; null when it does.</param>
public sealed partial class PromptTyper(Func<string, Task> write, Func<Task<(string Data, int Rows)?>> look, Func<Task> output, bool gemini,
    Action<DateTimeOffset?> limitSeen, Func<DateTimeOffset?> limited)
{
    const string Escape = "\u001b", ClearLine = "\u0015", Backspace = "\u007f";
    const int Presses = 4;

    /// <summary>How long a text may take to stand in the prompt (a long one into a big session is read in slowly), and how long after its Enter the
    /// screen may not tell.</summary>
    public TimeSpan Patience { get; init; } = TimeSpan.FromSeconds(15);

    /// <summary>How long something else than the prompt has to stand there: the screen can be in the middle of being drawn.</summary>
    public TimeSpan Settles { get; init; } = TimeSpan.FromSeconds(1.5);

    /// <summary>How long a menu may take to close before Esc is pressed a second and last time.</summary>
    public TimeSpan Closing { get; init; } = TimeSpan.FromSeconds(3);

    /// <summary>How long a text may stand in the prompt after an Enter before that counts as lost.</summary>
    public TimeSpan Again { get; init; } = TimeSpan.FromSeconds(5);

    /// <summary>The menu of a reached limit was seen: that the prompt is back does not mean that its provider takes anything (#941).</summary>
    public bool LimitSeen { get; private set; }

    /// <summary>When that limit resets, if the screen told.</summary>
    public DateTimeOffset? LimitResets { get; private set; }

    /// <summary>Why nothing may go in now. Until: its provider's limit is reached, and takes requests again then.</summary>
    public sealed record NotNow(string Why, DateTimeOffset? Until = null);

    /// <summary>The menu stands there.</summary>
    bool menu;
    /// <summary>How many images the prompt that was seen ready holds; null: not looked at since the last paste.</summary>
    int? ready;
    /// <summary>What Reframe wrote there, into a prompt seen empty.</summary>
    SentText? own;

    async Task<ClientScreen.Look?> LookAsync(string? command = null)
    {
        if (await look() is not var (data, rows)) return null;
        var now = ClientScreen.Of(data, rows, gemini, command);
        if (now.At == Standing.LimitMenu)
        {
            var resets = ClientScreen.ResetOn(data, rows, DateTimeOffset.Now);
            var news = !menu || LimitResets is null && resets is not null;
            LimitSeen = menu = true;
            LimitResets = resets ?? LimitResets;
            if (news) limitSeen(resets);
        }
        else if (now.At == Standing.Prompt) menu = false;
        return now;
    }

    Task<ClientScreen.Look?> LookAsync(SentText text) => LookAsync(text.Text.StartsWith('/') ? text.Text : null);

    static bool Holds(ClientScreen.Look now, int images) => now.At == Standing.Prompt && (images == 0 ? now.Text.Length == 0 : new SentText("", images).StandsIn(now));

    /// <summary>Whether <paramref name="next"/> may go in now: null, or why not. The one question before every paste: a look, whose menu of a
    /// limit is noted, and then whether the provider takes anything, as a closed menu does not end the limit (#941). Commands go in all the
    /// same.</summary>
    /// <param name="images">How many images were put there already.</param>
    /// <param name="left">What an earlier send left in the prompt, by its record: that is taken out first.</param>
    public async Task<NotNow?> ReadyAsync(SentText next, int images = 0, SentText? left = null)
    {
        ready = null;
        var why = await AtPromptAsync(images, left);
        if (LimitFor(next) is { } until) return new($"its provider's usage limit is reached until {until.LocalDateTime:HH:mm}", until);
        if (why is not null) return new(why);
        ready = images;
        return null;
    }

    DateTimeOffset? LimitFor(SentText next) => next.Text.StartsWith('/') ? null : limited();

    /// <summary>Closes the menu of a reached limit and types nothing: null, or what stands there still.</summary>
    public Task<string?> CloseMenuAsync() => AtPromptAsync();

    /// <summary>Null when the client stands at its prompt and that is empty, or holds the images put there and nothing else; else what is there
    /// instead. The menu after a limit is closed with Esc, which chooses nothing; every other one is left to the user.</summary>
    /// <param name="left">What an earlier send left there, by its record: that is taken out first.</param>
    async Task<string?> AtPromptAsync(int images = 0, SentText? left = null)
    {
        DateTime? other = null, pressed = null;
        for (var presses = 0; ;)
        {
            var next = output();
            var now = await LookAsync();
            if (now is { } prompt && Holds(prompt, images) && !prompt.Stashed) return null;
            if (now is { At: Standing.LimitMenu })
            {
                other = null;
                if (pressed is null || DateTime.UtcNow - pressed > Closing)
                {
                    if (presses++ == 2) return "its client shows the menu of a reached limit, which did not close";
                    pressed = DateTime.UtcNow;
                    await write(Escape);
                }
            }
            else if (left is not null && now is { Stashed: false } there && left.Owns(there))
            {
                if (!await TakeOutAsync(left)) return "its prompt holds a text that was not sent";
                left = null;
                continue;
            }
            else if (DateTime.UtcNow - (other ??= DateTime.UtcNow) >= Settles)
                return now switch
                {
                    null => "its screen could not be read",
                    { Stashed: true } => "a text of yours is put away in its prompt",
                    { At: Standing.Prompt or Standing.Cropped } => images > 0 ? "its prompt does not hold just the images" : "its prompt holds a text that was not sent",
                    _ => "its client shows a menu, a question or something else than its prompt",
                };
            await next;
        }
    }

    [GeneratedRegex(@"(?:^|\s)@\S*$")] private static partial Regex Mentions();

    /// <summary>Pastes the text behind its images, right after <see cref="ReadyAsync"/> let it. A mention at its end opens a list of files, where
    /// Enter would choose one: a blank closes it.</summary>
    public Task PasteAsync(SentText text)
    {
        if (ready != text.Images) throw new InvalidOperationException("The prompt was not looked at before the text.");
        (ready, own) = (null, text);
        return text.Text.Length == 0 ? Task.CompletedTask : write(PasteText.Prepare(text.Text.Replace(Escape, "") + (Mentions().IsMatch(text.Text) ? " " : ""), true));
    }

    /// <summary>Whether the whole text stands in the prompt now, and nothing else.</summary>
    public async Task<bool> HoldsAsync(SentText text) => await LookAsync(text) is { } now && text.StandsIn(now);

    /// <summary>Waits until the text stands in the prompt; false when it does not, or the menu of a limit came up instead.</summary>
    public async Task<bool> SeenAsync(SentText text)
    {
        for (var last = DateTime.UtcNow + Patience; ;)
        {
            var next = output();
            var now = await LookAsync(text);
            if (now is { } prompt && text.StandsIn(prompt)) return true;
            if (now is { At: Standing.LimitMenu } || DateTime.UtcNow > last) return false;
            await next;
        }
    }

    /// <summary>Sends the text that stands in the prompt: each Enter right after a look that shows all of it, and again only while it stands there.
    /// None once its provider's limit is reached.</summary>
    /// <param name="taken">Ends once the client tells that it took this text.</param>
    /// <param name="entered">Told after the first Enter.</param>
    /// <param name="stop">Whether no more Enters may be pressed (the session ended).</param>
    public async Task<Delivery> EnterAsync(SentText text, Task taken, Action? entered = null, Func<bool>? stop = null)
    {
        for (var presses = 0; ;)
        {
            if (await HoldsAsync(text))
            {
                if (LimitFor(text) is not null) return presses == 0 ? Delivery.NotSeen : Delivery.Still;
                if (presses == Presses || presses > 0 && stop?.Invoke() == true) return Delivery.Still;
                await write("\r");
                if (presses++ == 0) entered?.Invoke();
            }
            else if (presses == 0) return Delivery.NotSeen;
            if (await AfterAsync(text, taken) is var became and not Delivery.Still) return became;
        }
    }

    async Task<Delivery> AfterAsync(SentText text, Task taken)
    {
        var pressed = DateTime.UtcNow;
        while (true)
        {
            var next = output();
            if (taken.IsCompleted) return Delivery.Taken;
            var now = await LookAsync(text);
            if (now is { At: Standing.Prompt, Text.Length: 0 }) return Delivery.Taken;
            var there = now is { } prompt && text.StandsIn(prompt);
            if (DateTime.UtcNow - pressed >= (there ? Again : Patience)) return there ? Delivery.Still : Delivery.Unsure;
            await Task.WhenAny(next, taken);
        }
    }

    /// <summary>Whether <see cref="TakeOutAsync"/> found the text there and cleared it. A prompt that was empty already does not tell that it was not
    /// sent.</summary>
    public bool TookOut { get; private set; }

    /// <summary>Takes out what was typed here and not sent, and nothing that is not known to be it. True when the prompt is seen empty.</summary>
    /// <param name="left">What an earlier send left there, by its record.</param>
    public async Task<bool> TakeOutAsync(SentText? left = null)
    {
        own = left ?? own;
        TookOut = false;
        if (LimitSeen && await AtPromptAsync() is null) return true;
        var (before, same, unknown) = (default(string), 0, (DateTime?)null);
        for (var tries = 0; tries < 400;)
        {
            var next = output();
            var now = own is { } text ? await LookAsync(text) : await LookAsync();
            if (now is { } prompt && Holds(prompt, 0)) return true;
            if (now is not { } there || own?.Owns(there) != true)
            {
                // In the middle of being drawn, or something came up over the prompt: no more keys.
                if (DateTime.UtcNow - (unknown ??= DateTime.UtcNow) >= Settles) return false;
                await next;
                continue;
            }
            unknown = null;
            // Another client's key: it does nothing there.
            if ((same = there.Text == before ? same + 1 : 0) == 4) return false;
            before = there.Text;
            tries++;
            TookOut = true;
            // Claude Code's mark for a shell command goes with a backspace of its own.
            await write(there.Text == "!" ? Backspace : ClearLine);
            await next;
        }
        return false;
    }
}
