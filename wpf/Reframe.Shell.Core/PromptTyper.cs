using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What became of a text that was typed in. NotSeen: it did not stand in the prompt, so it got no Enter. Still: it stands there after
/// all its Enters. Unsure: it got its Enter, and then the screen did not tell; it is neither delivered nor typed again (#929).</summary>
public enum Delivery { Taken, NotSeen, Still, Unsure }

/// <summary>
/// Types into a thread's prompt and nowhere else. One look (<see cref="ClientScreen"/>, <see cref="SentText"/>) decides before every key: a paste
/// goes only in an empty prompt, Enter only after the whole text that Reframe put there, and only that is taken out again (#926, #927, #928).
/// A menu that takes the keys (a limit, a question, a dialog) gets neither.
/// </summary>
/// <param name="write">Writes into the session.</param>
/// <param name="look">The session's screen as it is now; null when it cannot be read.</param>
/// <param name="output">Ends when the session writes something, or after a moment.</param>
public sealed partial class PromptTyper(Func<string, Task> write, Func<Task<(string Data, int Rows)?>> look, Func<Task> output, bool gemini)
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

    async Task<ClientScreen.Look?> LookAsync(string? command = null)
    {
        if (await look() is not var (data, rows)) return null;
        var now = ClientScreen.Of(data, rows, gemini, command);
        if (now.At == Standing.LimitMenu)
        {
            LimitSeen = true;
            LimitResets ??= ClientScreen.ResetOn(data, rows, DateTimeOffset.Now);
        }
        return now;
    }

    Task<ClientScreen.Look?> LookAsync(SentText text) => LookAsync(text.Text.StartsWith('/') ? text.Text : null);

    static bool Holds(ClientScreen.Look now, int images) => now.At == Standing.Prompt && (images == 0 ? now.Text.Length == 0 : new SentText("", images).StandsIn(now));

    /// <summary>Null when the client stands at its prompt and that is empty, or holds the images put there and nothing else; else what is there
    /// instead. The menu after a limit is closed with Esc, which chooses nothing; every other one is left to the user.</summary>
    /// <param name="again">What is typed now: where an earlier try of the same left it in the prompt, that is taken out first.</param>
    public async Task<string?> ReadyAsync(int images = 0, SentText? again = null)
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
            else if (again is not null && now is { Stashed: false } left && again.StandsIn(left))
            {
                if (!await TakeOutAsync(again)) return "its prompt holds a text that was not sent";
                again = null;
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

    /// <summary>Pastes the text. A mention at its end opens a list of files, where Enter would choose one: a blank closes it.</summary>
    public Task PasteAsync(SentText text) => write(PasteText.Prepare(text.Text.Replace(Escape, "") + (Mentions().IsMatch(text.Text) ? " " : ""), true));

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

    /// <summary>Sends the text that stands in the prompt: each Enter right after a look that shows all of it, and again only while it stands there.</summary>
    /// <param name="taken">Ends once the client tells that it took this text.</param>
    /// <param name="entered">Told after the first Enter.</param>
    /// <param name="stop">Whether no more Enters may be pressed (the session ended).</param>
    public async Task<Delivery> EnterAsync(SentText text, Task taken, Action? entered = null, Func<bool>? stop = null)
    {
        for (var presses = 0; ;)
        {
            if (await HoldsAsync(text))
            {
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

    /// <summary>Takes out what was typed and not sent, and nothing that is not known to be it. True when the prompt is seen as it was before:
    /// empty, or with the images that stood there.</summary>
    public async Task<bool> TakeOutAsync(SentText text, int images = 0)
    {
        if (LimitSeen && await ReadyAsync(images) is null) return true;
        var (before, same, unknown) = (default(string), 0, (DateTime?)null);
        for (var tries = 0; tries < 400;)
        {
            var next = output();
            var now = await LookAsync(text);
            if (now is { } prompt && Holds(prompt, images)) return true;
            if (now is not { } there || !text.Owns(there))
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
            // Claude Code's mark for a shell command goes with a backspace of its own.
            await write(there.Text == "!" ? Backspace : ClearLine);
            await next;
        }
        return false;
    }
}
