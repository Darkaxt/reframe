using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What became of a text that was typed in. Taken: that is proven (<see cref="UnsureDelivery"/>). NotSeen: it got no Enter, as it did not stand
/// in the prompt or may not go (<see cref="PromptTyper.Refused"/>). Still: it stands there after its Enters. Unsure: it got its Enter, and nothing
/// told; it is neither delivered nor typed again (#929).</summary>
public enum Delivery { Taken, NotSeen, Still, Unsure }

/// <summary>
/// Types into a thread's prompt and nowhere else. One look (<see cref="ClientScreen"/>, <see cref="SentText"/>) decides before every key: a paste
/// goes only in an empty prompt, Enter only after the whole text that Reframe put there, and only that is taken out again (#926, #927, #928):
/// what was pasted here, or what a record of an earlier send tells (<see cref="UnsureDelivery"/>). A text that only looks like it is the user's.
/// A menu that takes the keys (a limit, a question, a dialog) gets neither. After that look, and right before the key, <see cref="SendCheck"/> is asked.
/// </summary>
/// <param name="write">Writes into the session.</param>
/// <param name="look">The session's screen as it is now; null when it cannot be read.</param>
/// <param name="output">Ends when the session writes something, or after a moment.</param>
/// <param name="limitSeen">Told when the menu of a reached limit is seen, with its reset if the screen tells.</param>
/// <param name="check">Whether the text may still go.</param>
/// <param name="process">The thread's client now.</param>
/// <param name="noted">Told of each change of <see cref="Sent"/> after its paste, before the key that it is about: what it was, and what it is.</param>
public sealed partial class PromptTyper(Func<string, Task> write, Func<Task<(string Data, int Rows)?>> look, Func<Task> output, bool gemini,
    Action<DateTimeOffset?> limitSeen, SendCheck check, Func<int> process, Action<UnsureDelivery, UnsureDelivery>? noted = null)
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

    /// <summary>What was typed in here last, with the time and the process of its first Enter: for whoever has to look for it.</summary>
    public UnsureDelivery? Sent { get; private set; }

    /// <summary>Why the text got no key any more, when that is why it was not sent.</summary>
    public NotNow? Refused { get; private set; }

    /// <summary>What the client showed at the last look, when that was something else than its prompt, or a question beside it.</summary>
    public ClientScreen.Stand? Stood { get; private set; }

    void Note(UnsureDelivery now)
    {
        if (Sent is not { } was || was == now) return;
        Sent = now;
        noted?.Invoke(was, now);
    }

    /// <summary>All of <see cref="Sent"/> was seen in the prompt: until then a part of it can be what the client has drawn so far.</summary>
    bool whole;

    /// <summary>Each look goes through here, whatever it is for, and only here the ownership ends (<see cref="UnsureDelivery.Seen"/>, #927).</summary>
    void Observe(ClientScreen.Look now)
    {
        if (Sent is not { Own: true } sent) return;
        // The next image is in: from here on the set with it is what has to stand there.
        if (adding && new SentText("", sent.Text.Images + 1) is var set && set.StandsIn(now)) (Sent, adding, whole) = (sent with { Text = set }, false, true);
        else if (sent.Text.StandsIn(now)) whole = true;
        else if (whole && !adding || sent.Begun) Note(sent.Seen(now));
        // Not all of it was seen yet, but the images before it were.
        else if (now.At == Standing.Prompt && !sent.Text.ImagesIn(now)) Note(sent with { Own = false });
    }

    /// <summary>What an earlier send left, by its record. One that got its Enter was seen there whole.</summary>
    void Adopt(UnsureDelivery left) => (Sent, whole, adding) = (left, left.Entered || left.Begun, false);

    /// <summary>The menu stands there.</summary>
    bool menu;
    /// <summary>How many images the prompt that was seen ready holds; null: not looked at since the last paste.</summary>
    int? ready;

    async Task<ClientScreen.Look?> LookAsync(string? command = null)
    {
        Stood = null;
        if (await look() is not var (data, rows)) return null;
        var now = ClientScreen.Of(data, rows, gemini, command);
        if (now.Survey || now.At is Standing.Other or Standing.Unknown) Stood = ClientScreen.StandOf(data, rows, gemini);
        if (now.At == Standing.LimitMenu)
        {
            var resets = ClientScreen.ResetOn(data, rows, DateTimeOffset.Now);
            var news = !menu || LimitResets is null && resets is not null;
            LimitSeen = menu = true;
            LimitResets = resets ?? LimitResets;
            if (news) limitSeen(resets);
        }
        else if (now.At == Standing.Prompt) menu = false;
        Observe(now);
        return now;
    }

    Task<ClientScreen.Look?> LookAsync(SentText text) => LookAsync(text.IsCommand ? text.Text : null);

    bool Holds(ClientScreen.Look now, int images) => images == 0 ? now is { At: Standing.Prompt, Text.Length: 0 } : Stands(new SentText("", images), now);

    /// <summary>Whether <paramref name="next"/> may go in now: null, or why not. A look, whose menu of a limit is noted, and then the one question,
    /// as a closed menu does not end the limit (#941).</summary>
    /// <param name="images">How many images were put there already.</param>
    /// <param name="left">What an earlier send left in the prompt, by its record: that is taken out first.</param>
    public async Task<NotNow?> ReadyAsync(SentText next, int images = 0, UnsureDelivery? left = null)
    {
        ready = null;
        if (left is not null) Adopt(left);
        var why = await AtPromptAsync(images, left is not null);
        if (check.Ask(next) is { } no) return no;
        if (why is not null) return new(why, Screen: Stood);
        ready = images;
        return null;
    }

    /// <summary>The one question alone, for what is written beside a text (its images).</summary>
    public NotNow? MayGo(SentText text) => check.Ask(text);

    /// <summary>Closes the menu of a reached limit and types nothing: null, or what stands there still.</summary>
    public Task<string?> CloseMenuAsync() => AtPromptAsync();

    /// <summary>Null when the client stands at its prompt and that is empty, or holds the images put there and nothing else; else what is there
    /// instead. The menu after a limit is closed with Esc, which chooses nothing; every other one is left to the user.</summary>
    /// <param name="left">Whether <see cref="Sent"/> is what an earlier send left there: that is taken out first.</param>
    async Task<string?> AtPromptAsync(int images = 0, bool left = false)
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
            else if (left && now is { Stashed: false } there && Sent?.MayTakeOut(there) == true)
            {
                if (!await TakeOutAsync()) return "its prompt holds a text that was not sent";
                left = false;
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

    /// <summary>Pastes the text behind its images, after <see cref="ReadyAsync"/> let it and when it still may go: null, or why not. A mention at its
    /// end opens a list of files, where Enter would choose one: a blank closes it.</summary>
    /// <param name="writing">Told right before it is written, with its record.</param>
    public async Task<NotNow?> PasteAsync(SentText text, Action<UnsureDelivery>? writing = null)
    {
        if (ready != text.Images) throw new InvalidOperationException("The prompt was not looked at before the text.");
        ready = null;
        Refused = check.Ask(text);
        // The images that were seen there are Reframe's all the same.
        Sent = new(Refused is null ? text : new SentText("", text.Images), DateTimeOffset.Now, process(), Entered: false, Own: Refused is null || text.Images > 0);
        // The images alone were seen already.
        (adding, whole) = (false, Refused is not null || text.Text.Length == 0);
        if (Refused is not null) return Refused;
        writing?.Invoke(Sent);
        if (text.Text.Length > 0) await write(PasteText.Prepare(text.Text.Replace(Escape, "") + (Mentions().IsMatch(text.Text) ? " " : ""), true));
        return null;
    }

    /// <summary>Whether the whole text that was pasted here stands in the prompt now, and nothing else: without the ownership of it no key follows.</summary>
    public async Task<bool> HoldsAsync(SentText text) => await LookAsync(text) is { } now && Stands(text, now);

    // Beside a survey no Enter follows, which could answer it: the paste has to have dismissed it.
    bool Stands(SentText text, ClientScreen.Look now) => !now.Survey && text.StandsIn(now) && Sent is { Own: true } sent && sent.Text == text;

    /// <summary>Waits until the text stands in the prompt; false when it does not, or the menu of a limit came up instead.</summary>
    public async Task<bool> SeenAsync(SentText text)
    {
        for (var last = DateTime.UtcNow + Patience; ;)
        {
            var next = output();
            var now = await LookAsync(text);
            if (now is { } prompt && Stands(text, prompt)) return true;
            if (now is { At: Standing.LimitMenu } || DateTime.UtcNow > last) return false;
            await next;
        }
    }

    /// <summary>Sends the text that stands in the prompt: each Enter right after a look that shows all of it and after the question whether it still
    /// may go, and again only while it stands there.</summary>
    /// <param name="taken">Ends once it is proven that the client took this text: its submit event, or its turn in the conversation.</param>
    /// <param name="entered">Told after the first Enter.</param>
    public async Task<Delivery> EnterAsync(SentText text, Task taken, Action? entered = null)
    {
        Refused = null;
        for (var presses = 0; ;)
        {
            if (await HoldsAsync(text))
            {
                if (presses > 0 && taken.IsCompleted) return Delivery.Taken;
                if (presses == Presses) return Delivery.Still;
                if ((Refused = check.Ask(text)) is not null) return presses == 0 ? Delivery.NotSeen : Delivery.Still;
                // Before the key: what it does can be told before the write returns.
                if (presses == 0) Note(Sent! with { Since = DateTimeOffset.Now, Client = process(), Entered = true });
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
            if (taken.IsCompleted) return Delivery.Taken;
            // Empty is what follows an Enter that was taken, but also one that was lost: the proof comes right after, or it stays not known. The same
            // text that stands there again after that is not known to be this one.
            if (now is { At: Standing.Prompt, Text.Length: 0 } && !text.NeedsProof) return Delivery.Taken;
            var there = now is { } prompt && Stands(text, prompt);
            if (DateTime.UtcNow - pressed >= (there ? Again : Patience)) return there ? Delivery.Still : Delivery.Unsure;
            await Task.WhenAny(next, taken);
        }
    }

    /// <summary>Whether <see cref="TakeOutAsync"/> found the text there and cleared it. A prompt that was empty already does not tell that it was not
    /// sent.</summary>
    public bool TookOut { get; private set; }

    /// <summary>Whether what stands there may be taken out: by the record, or the images alone when the text behind them did not come.</summary>
    bool Ours(ClientScreen.Look there) => Sent is { Own: true } sent && (sent.Holds(there) || sent.Text.Images > 0 && new SentText("", sent.Text.Images).StandsIn(there));

    /// <summary>Takes out what was typed here and not sent, and nothing that is not known to be it. It begins only when all of it stands there, and
    /// notes that before the first key. True when the prompt is seen empty.</summary>
    /// <param name="left">What an earlier send left there, by its record.</param>
    public async Task<bool> TakeOutAsync(UnsureDelivery? left = null)
    {
        if (left is not null) Adopt(left);
        TookOut = false;
        if (LimitSeen && await AtPromptAsync() is null) return true;
        var (before, same, unknown) = (default(string), 0, (DateTime?)null);
        for (var tries = 0; tries < 400;)
        {
            var next = output();
            var now = Sent is { } sent ? await LookAsync(sent.Text) : await LookAsync();
            if (now is { } prompt && Holds(prompt, 0)) return true;
            if (now is not { } there || !Ours(there))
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
            Note(Sent! with { Begun = true });
            // Claude Code's mark for a shell command goes with a backspace of its own.
            await write(there.Text == "!" ? Backspace : ClearLine);
            await next;
        }
        return false;
    }
}
