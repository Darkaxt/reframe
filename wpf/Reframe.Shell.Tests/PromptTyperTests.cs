using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What Reframe types goes in a prompt or nowhere (#924). The menu is Gemini's client's own after a refusal, as recorded: it
/// stands below a prompt that stays drawn and empty, and Enter opens the upgrade page.</summary>
public partial class PromptTyperTests
{
    static readonly string Wide = new('─', 120), Old = new('─', 60);

    const string LimitMenu = "\u001b[0;38;2;66;133;244mAntigravity CLI\u001b[0m  \u001b[0;1;37mquota limit reached\u001b[0m\r\n\r\n"
        + "\u001b[0;1mQuota limit reached\u001b[0m  \u001b[0;2m(Google AI Ultra)\u001b[0m\r\n\r\n"
        + "\u001b[0;94m> Upgrade your plan\u001b[0m\r\n  \u001b[0;2mYou can upgrade to a higher Google AI Ultra plan to receive the highest rate limits.\u001b[0m\r\n"
        + "  Add AI credits\r\n  \u001b[0;2mPurchase top-up credits in your browser\u001b[0m\r\n  Switch model\r\n  \u001b[0;2mContinue with another available model (/model)\u001b[0m\r\n"
        + "  Not now\r\n  \u001b[0;2mWait until quota resets 5:49 AM\u001b[0m\r\n\r\n"
        + "\u001b[0;1mKeyboard: \u001b[0;94m↑/↓\u001b[0m \u001b[0;90mNavigate\u001b[0m  \u001b[0;94menter\u001b[0m \u001b[0;90mSelect\u001b[0m  \u001b[0;94mesc\u001b[0m \u001b[0;90mClose\u001b[0m\r\n";

    const string GeminiStatus = "Gemini Neon (Low) · ctx 6% · Gemini 5h 0% left · wk 68% left\r\n\u001b[0m\u001b[49;1H\u001b>\u001b[?1l\u001b[?2004h";

    static string Gemini(string prompt, string below = "") => $"\u001b[0;90m{Old}\u001b[0m\r\n\u001b[0;1;34m> [Reframe: this thread is starting.]\u001b[0m\r\nready\r\n\r\n"
        + $"\u001b[0;90m{Wide}\u001b[0m\r\n\u001b[0;94m>\u001b[0m{(prompt == "" ? "" : " " + prompt)}\r\n\u001b[0;90m{Wide}\u001b[0m\r\n{below}{GeminiStatus}";

    /// <summary>How the host ends each snapshot: the cursor's place and the terminal's modes, on the last line.</summary>
    const string End = "\u001b[0m\u001b[7;3H\u001b>\u001b[?1l\u001b[?2004h\u001b[?25l";

    static string Claude(string prompt, string below = "") => $"⏺ Done.\r\n\r\n{Wide}\r\n❯\u00a0{prompt}\r\n{Wide}\r\n\u001b[2C\u001b[0;38;2;168;168;168mOpus\u001b[1C5.6 · ctx 12%\u001b[0m\r\n\u001b[2C⏵⏵ bypass\u001b[1Cpermissions on (shift+tab to cycle) · esc to interrupt\r\n{below}{End}";

    static (Standing, string) At(string screen, bool gemini = false, string? command = null)
    {
        var look = ClientScreen.Of(screen, 50, gemini, command);
        return (look.At, look.Text);
    }

    [Fact]
    public void Each_clients_prompt_is_told_from_what_takes_its_keys()
    {
        Assert.Equal((Standing.Prompt, ""), At(Gemini(""), gemini: true));
        Assert.Equal((Standing.Prompt, "Look at it."), At(Gemini("Look at it."), gemini: true));
        Assert.Equal((Standing.Prompt, ""), At(Gemini("", $"  ● [12:00] build\r\n{Wide}\r\n"), gemini: true));
        Assert.Equal((Standing.LimitMenu, ""), At(Gemini("", LimitMenu), gemini: true));
        Assert.Equal((Standing.Prompt, ""), At(Claude("\u001b[0;7m \u001b[0m")));
        Assert.Equal((Standing.Prompt, ""), At(Claude("\u001b[0;7mP\u001b[0;2mress up to edit queued messages\u001b[0m")));
        Assert.Equal((Standing.Prompt, "Go on\r\n".Trim()), At(Claude("Go on\u001b[0;7m \u001b[0m")));
    }

    /// <summary>What the codes at a snapshot's end leave is no line below the prompt: every message to the thread would wait.</summary>
    [Theory]
    [InlineData("\u001b>")]
    [InlineData("\u001b=")]
    [InlineData("\u001b(B\u001b>")]
    [InlineData("\u001b")]
    public void The_codes_that_end_a_snapshot_are_no_text(string codes)
    {
        var screen = Claude("");
        Assert.Equal(Standing.Prompt, At(screen[..^End.Length] + "\u001b[0m\u001b[7;3H" + codes).Item1);
        Assert.Equal(Standing.Prompt, At(screen[..^End.Length] + "\r\n\r\n" + codes).Item1);
        // Text there still is.
        Assert.Equal(Standing.Other, At(screen[..^End.Length] + codes + "\u001b[0mAllow this?").Item1);
    }

    [Fact]
    public void Another_menu_a_question_and_an_unknown_screen_are_no_prompt()
    {
        // Permission and trust, sign-in, update, a model list: in the prompt's place, or below it.
        Assert.Equal(Standing.Other, At("Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No\r\n\r\n Esc to cancel").Item1);
        Assert.Equal(Standing.Other, At($"{Wide}\r\n Do you trust the files in this folder?\r\n\r\n ❯ 1. Yes, proceed\r\n   2. No, exit\r\n\r\n Enter to confirm · Esc to exit").Item1);
        Assert.Equal(Standing.Other, At("Select login method:\r\n\r\n ❯ 1. Claude account with subscription\r\n   2. Console account").Item1);
        Assert.Equal(Standing.Other, At(Gemini("", "Antigravity CLI  update available\r\n> Update now\r\n  Later\r\nKeyboard: ↑/↓ Navigate  enter Select  esc Close\r\n"), gemini: true).Item1);
        Assert.Equal(Standing.Other, At("Antigravity CLI  sign in\r\n> Sign in with Google\r\n", gemini: true).Item1);
        // An earlier message between its rules is not the prompt that a dialog took the place of.
        Assert.Equal(Standing.Other, At($"{Old}\r\n> earlier\r\nanswer\r\n{Old}\r\n{new string('x', 90)}\r\nAllow this command?\r\n", gemini: true).Item1);
        Assert.Equal(Standing.Unknown, At("").Item1);
    }

    const string Listed = "  Navigate · enter Select · tab Complete\r\n";

    /// <summary>The list that completes a command stands below the prompt: Enter takes what is chosen there, so only just that command may be.</summary>
    [Fact]
    public void Below_a_command_only_the_list_with_that_command_chosen_is_let_pass()
    {
        var listed = Gemini("/compact", "> /compact  Make the context smaller\r\n  /config  Settings\r\n↑/↓" + Listed);
        Assert.Equal(Standing.Other, At(listed, gemini: true).Item1);
        Assert.Equal((Standing.Prompt, "/compact"), At(listed, gemini: true, command: "/compact"));
        Assert.Equal(Standing.Other, At(listed, gemini: true, command: "/con").Item1);
        // Another model is chosen than the one written.
        var models = Gemini("/model neon", "> Gemini Hydrogen\r\n  neon\r\n↑/↓" + Listed);
        Assert.Equal(Standing.Other, At(models, gemini: true, command: "/model neon").Item1);
        // Another menu, with a command in the prompt.
        Assert.Equal(Standing.LimitMenu, At(Gemini("/compact", LimitMenu), gemini: true, command: "/compact").Item1);
        Assert.Equal(Standing.Other, At(Claude("/compact", "  ❯ Update now\r\n    Later\r\n  Enter to confirm · Esc to cancel\r\n"), command: "/compact").Item1);
    }

    [Fact]
    public void What_the_clients_write_in_an_empty_prompt_is_no_text()
    {
        // A new Gemini thread's hint; in another colour it is text.
        Assert.Equal((Standing.Prompt, ""), At(Gemini("\u001b[0;90mAuto mode: edits & safe commands auto-approved (shift+tab to cycle)\u001b[0m"), gemini: true));
        Assert.Equal((Standing.Prompt, "Auto"), At(Gemini("\u001b[0;94mAuto\u001b[0m"), gemini: true));
        // Claude Code's mark for a shell command belongs to what was typed.
        Assert.Equal((Standing.Prompt, "!ls"), At($"{Wide}\r\n!\u00a0ls\r\n{Wide}\r\n  ! for shell mode\r\n{End}"));
    }

    static ClientScreen.Look Prompt(string text) => new(Standing.Prompt, text);

    [Fact]
    public void The_whole_text_or_the_clients_own_mark_for_it_stands_for_a_text()
    {
        var text = new SentText("One.\nTwo\tthree.\nFour.");
        Assert.True(text.StandsIn(Prompt("One.  Two    three.  Four.")));
        // Its first word, another draft, more than it (#927).
        Assert.False(text.StandsIn(Prompt("One.")));
        Assert.False(text.StandsIn(Prompt("Another draft")));
        Assert.False(text.StandsIn(Prompt("mine One. Two three. Four.")));
        Assert.False(text.StandsIn(Prompt("")));
        // Claude Code counts the line breaks, Gemini's client the lines or the characters.
        Assert.True(text.StandsIn(Prompt("[Pasted text #3 +2 lines]")));
        Assert.True(text.StandsIn(Prompt("[Pasted text #3 +3 lines]")));
        Assert.False(text.StandsIn(Prompt("[Pasted text #3 +9 lines]")));
        Assert.False(text.StandsIn(Prompt("[Pasted text #3]")));
        Assert.False(text.StandsIn(Prompt("mine [Pasted text #3 +2 lines]")));
        var line = new SentText(new string('x', 3000));
        Assert.True(line.StandsIn(Prompt("[Pasted text #1]")));
        Assert.True(line.StandsIn(Prompt("[Pasted text #1 3000 chars]")));
        Assert.False(line.StandsIn(Prompt("[Pasted text #1 1200 chars]")));
        // Images before it: all of them.
        var two = new SentText("Both.", 2);
        Assert.True(two.StandsIn(Prompt("[Image #4] [Image #5] Both.")));
        Assert.False(two.StandsIn(Prompt("[Image #4] Both.")));
        Assert.False(two.StandsIn(Prompt("Both.")));
    }

    [Fact]
    public void Of_a_prompt_taller_than_the_screen_its_client_says_so_and_the_end_is_compared()
    {
        var rows = Enumerable.Range(0, 60).Select(n => $"row {n} of a long message").ToList();
        var text = new SentText(string.Join("\n", rows));
        var claude = $"⏺ Done.\r\n{new string('─', 100)} ↑ 20 more ───\r\n  {string.Join("\r\n  ", rows.Skip(20))}\r\n{Wide}\r\n  Opus 5.6\r\n";
        var gemini = $"{Wide}\r\n\u001b[0;94m>\u001b[0m ↑ 20 more lines\r\n  {string.Join("\r\n  ", rows.Skip(20))}\r\n{Wide}\r\n{GeminiStatus}";
        Assert.True(text.StandsIn(ClientScreen.Of(claude, 50)));
        Assert.True(text.StandsIn(ClientScreen.Of(gemini, 60, gemini: true)));
        Assert.False(new SentText("Another\n" + rows[^1] + " that ends otherwise").StandsIn(ClientScreen.Of(claude, 50)));
        // The rows that are not shown cannot hold so much more.
        Assert.False(new SentText(new string('x', 5000) + text.Text).StandsIn(ClientScreen.Of(claude, 50)));
        // The same rows without the client's word, or with a menu below, are no prompt.
        Assert.Equal(Standing.Unknown, ClientScreen.Of(string.Join("\r\n", rows) + $"\r\n{Wide}\r\n  Opus 5.6\r\n", 50).At);
        Assert.Equal(Standing.Other, ClientScreen.Of(claude + "  ❯ Update now\r\n    Later\r\n  Enter to confirm · Esc to cancel", 50).At);
    }

    [Theory]
    [InlineData("Wait until quota resets 5:49 AM", "2026-12-29T04:14:00Z", "2026-12-29T05:49:00Z")]
    [InlineData("Wait until quota resets 5:49 AM", "2026-12-29T18:14:00Z", "2026-12-30T05:49:00Z")]
    [InlineData("You've hit your limit · resets 3pm (UTC)", "2026-12-29T14:14:00Z", "2026-12-29T15:00:00Z")]
    [InlineData("You've hit your limit · resets 3pm (UTC)", "2026-12-29T15:20:00Z", "2026-12-29T15:00:00Z")]
    [InlineData("You've hit your weekly limit · resets Jan 2, 3pm (UTC)", "2026-12-29T14:14:00Z", "2027-01-02T15:00:00Z")]
    [InlineData("Nothing about a time", "2026-12-29T14:14:00Z", null)]
    public void The_menu_of_a_limit_tells_when_it_resets(string line, string now, string? reset)
    {
        DateTimeOffset Here(string at)
        {
            var utc = DateTimeOffset.Parse(at, System.Globalization.CultureInfo.InvariantCulture);
            // Without a zone it is this computer's.
            return line.Contains("(UTC)") ? utc : new DateTimeOffset(utc.DateTime, TimeZoneInfo.Local.GetUtcOffset(utc.DateTime));
        }
        Assert.Equal(reset is null ? (DateTimeOffset?)null : Here(reset), ClientScreen.ResetOn($"  {line}\r\n  other\r\n", 40, Here(now)));
    }

    /// <summary>A client with a prompt, and over it or below it what comes up at a set moment.</summary>
    sealed class Client(bool gemini = true)
    {
        public string Prompt = "";
        /// <summary>The menu of a reached limit, another menu below the prompt, a dialog in its place, a screen that cannot be read.</summary>
        public bool Menu, Update, Dialog, Blind;
        public bool Deaf, Stuck;
        /// <summary>The survey of Gemini's client, which a paste dismisses, unless it stays; what else is pressed there rates.</summary>
        public bool Survey, SurveyStays;
        /// <summary>Looks until a paste is drawn.</summary>
        public int Late;
        /// <summary>What happens with the paste, and with each Enter instead of its being taken.</summary>
        public Action<Client>? OnPaste, OnEnter, OnLook;
        /// <summary>How long a text stands there before its Enter is repeated.</summary>
        public TimeSpan Again = TimeSpan.FromSeconds(0.05);
        /// <summary>Its waits are not to end by themselves: the test ends them, however slow the computer is.</summary>
        public bool Waits;
        /// <summary>What the paste becomes.</summary>
        public Func<string, string> Draws = text => text;
        public int Elsewhere;
        public readonly List<string> Sent = [], Keys = [];
        /// <summary>Until when the provider takes nothing, set by the menu too; the menus noted.</summary>
        public DateTimeOffset? Limit;
        public DateTimeOffset MenuLimits = DateTimeOffset.Now.AddHours(1);
        public int Noted;
        /// <summary>That the sign-in is lost, and that the text is not to be sent any more (<see cref="SendCheck"/>).</summary>
        public string? SignedOut;
        public Func<bool> Wanted = () => true;
        public int Process = 7;
        /// <summary>The client tells nothing when it takes a prompt.</summary>
        public bool Silent;
        TaskCompletionSource told = new();
        /// <summary>What Ctrl+U leaves.</summary>
        public Func<string, string> Clears = _ => "";
        public readonly List<UnsureDelivery> Records = [];
        string? coming;

        public Task Write(string data)
        {
            Keys.Add(data);
            if (Menu || Update || Dialog)
            {
                if (data != "\u001b") Elsewhere++;
                else if (Menu && !Stuck) Menu = false;
            }
            else if (data == "\r")
            {
                if (Survey) Elsewhere++;
                if (OnEnter is not null) OnEnter(this);
                else Take();
            }
            else if (data == "\u0015") Prompt = Clears(Prompt);
            else if (data != "\u001b" && !Deaf)
            {
                coming = Draws(data.Replace("\u001b[200~", "").Replace("\u001b[201~", "").Replace("\r", "\r\n  "));
                if (OnPaste is not null) (Prompt, coming) = (coming, null);
                OnPaste?.Invoke(this);
                Survey &= SurveyStays;
            }
            return Task.CompletedTask;
        }

        public void Take()
        {
            if (Prompt.Length > 0) Sent.Add(Prompt);
            Prompt = "";
            if (!Silent) told.TrySetResult();
        }

        public Task<(string, int)?> Look()
        {
            if (coming is not null && Late-- <= 0) (Prompt, coming) = (coming, null);
            OnLook?.Invoke(this);
            if (Blind) return Task.FromResult<(string, int)?>(null);
            var other = "  ❯ Update now\r\n    Later\r\n  Enter to confirm · Esc to cancel\r\n";
            var screen = Dialog ? "Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No" : gemini ? Gemini(Prompt, Menu ? LimitMenu : Update ? other : Survey ? SurveyBelow : "")
                : Menu ? ClaudeLimit : Claude(Prompt, Update ? other : "");
            return Task.FromResult<(string, int)?>((screen, 50));
        }

        public PromptTyper Typer => new(Write, Look, async () => await Task.Yield(), gemini,
            _ => (Limit, Noted) = (MenuLimits, Noted + 1),
            new SendCheck(() => Limit > DateTimeOffset.Now ? Limit : null, () => SignedOut, () => Wanted() ? null : "it is not wanted any more"), () => Process, (_, now) => Records.Add(now))
        {
            Patience = TimeSpan.FromSeconds(Late > 0 || Waits ? 20 : 0.15), Settles = TimeSpan.FromSeconds(0.05), Closing = TimeSpan.FromSeconds(0.05), Again = Again,
        };

        /// <summary>As the shell types; null: not even pasted.</summary>
        public async Task<Delivery?> Type(PromptTyper typer, string text, Task? taken = null)
        {
            var sent = new SentText(text);
            if (await typer.ReadyAsync(sent) is not null) return null;
            if (await typer.PasteAsync(sent) is not null) return null;
            told = new();
            return await typer.SeenAsync(sent) ? await typer.EnterAsync(sent, taken ?? told.Task) : Delivery.NotSeen;
        }

        public int Enters => Keys.Count(k => k == "\r");
    }

    const string ClaudeLimit = "What do you want to do?\r\n\r\n  ❯ 1. Stop and wait for limit to reset\r\n    2. Upgrade your plan\r\n\r\n  Enter to confirm · Esc to cancel\r\n";

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task The_menu_of_a_reached_limit_is_closed_with_Esc_and_the_limit_is_told(bool gemini)
    {
        var client = new Client(gemini) { Menu = true };
        var typer = client.Typer;
        Assert.Equal((DateTimeOffset?)client.MenuLimits, (await typer.ReadyAsync(new SentText("Go on.")))?.Until);
        Assert.Equal(["\u001b"], client.Keys);
        Assert.Equal(1, client.Noted);
        // That the prompt is back does not end the limit (#941).
        Assert.True(typer.LimitSeen);
        Assert.Equal(gemini, typer.LimitResets is not null);
        var none = new Client(gemini).Typer;
        Assert.Null(await none.ReadyAsync(new SentText("Go on.")));
        Assert.False(none.LimitSeen);
    }

    [Fact]
    public async Task A_menu_that_stays_gets_Esc_twice_and_nothing_else()
    {
        var client = new Client { Menu = true, Stuck = true };
        Assert.Null(await client.Type(client.Typer, "Go on."));
        Assert.Equal(["\u001b", "\u001b"], client.Keys);
    }

    [Fact]
    public async Task A_question_or_dialog_gets_no_key_at_all()
    {
        foreach (var client in new[] { new Client(gemini: false) { Dialog = true }, new Client { Update = true }, new Client(gemini: false) { Update = true }, new Client { Blind = true } })
        {
            Assert.Null(await client.Type(client.Typer, "Go on."));
            Assert.Empty(client.Keys);
        }
    }

    /// <summary>The prompt above the menu still shows the outgoing text (#926).</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_menu_that_comes_up_after_the_paste_gets_no_Enter_and_nothing_to_clear(bool gemini)
    {
        var client = new Client(gemini) { OnPaste = c => c.Update = true };
        var typer = client.Typer;
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, "Please review the changes"));
        Assert.False(await typer.TakeOutAsync());
        Assert.Single(client.Keys);
        Assert.Equal(0, client.Elsewhere);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_menu_that_comes_up_before_the_Enter_is_repeated_gets_none(bool gemini)
    {
        // The first Enter is lost, and the text still stands above the menu.
        var client = new Client(gemini) { OnEnter = c => c.Update = true };
        Assert.Equal(Delivery.Unsure, await client.Type(client.Typer, "Please review the changes"));
        Assert.Equal(1, client.Enters);
        Assert.Equal(0, client.Elsewhere);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task Enter_waits_for_a_text_drawn_late_and_is_not_repeated_once_it_is_gone(bool gemini)
    {
        var client = new Client(gemini) { Late = 40 };
        var typer = client.Typer;
        Assert.Equal(Delivery.Taken, await client.Type(typer, "A long text."));
        Assert.Equal(["A long text."], client.Sent);
        Assert.Equal(1, client.Enters);
        Assert.False(await typer.HoldsAsync(new SentText("A long text.")));
    }

    [Fact]
    public async Task An_Enter_that_is_lost_is_pressed_again_while_the_text_stands_there()
    {
        var client = new Client { OnEnter = c => c.OnEnter = null };
        Assert.Equal(Delivery.Taken, await client.Type(client.Typer, "Go on."));
        Assert.Equal((2, 1), (client.Enters, client.Sent.Count));
        client = new Client { OnEnter = _ => { } };
        Assert.Equal(Delivery.Still, await client.Type(client.Typer, "Go on."));
        Assert.Equal(4, client.Enters);
    }

    /// <summary>What stands there after the Enter is somebody else's: no Enter, and nothing of it is cleared (#927).</summary>
    [Theory]
    [InlineData("Go")]
    [InlineData("A draft that the client put back")]
    [InlineData("Go on. and more")]
    public async Task Another_text_in_the_prompt_gets_no_Enter(string other)
    {
        var client = new Client(gemini: false) { Draws = _ => other };
        Assert.Equal(Delivery.NotSeen, await client.Type(client.Typer, "Go on."));
        Assert.Equal(0, client.Enters);
        client = new Client(gemini: false) { OnEnter = c => c.Prompt = other };
        Assert.Equal(Delivery.Unsure, await client.Type(client.Typer, "Go on."));
        Assert.Equal((1, other), (client.Enters, client.Prompt));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task Nothing_is_added_to_a_text_that_stands_in_the_prompt_and_it_is_not_cleared(bool gemini)
    {
        var client = new Client(gemini) { Prompt = "What I write" };
        var typer = client.Typer;
        Assert.Null(await client.Type(typer, "Go on."));
        Assert.Empty(client.Keys);
        Assert.False(await typer.TakeOutAsync());
        // Added to all the same: only the client's whole row could be cleared, so nothing is.
        client.Prompt = "What I write Go on.";
        Assert.False(await typer.TakeOutAsync(Left("Go on.")));
        Assert.Empty(client.Keys);
    }

    /// <summary>The user's own draft equals what is sent, or is a paste that its client shows with a mark that fits any one line (#927).</summary>
    [Theory]
    [InlineData("Go on.")]
    [InlineData("[Pasted text #3]")]
    [InlineData("[Pasted text #4 +1 lines]")]
    public async Task A_draft_that_looks_like_the_text_is_the_users(string draft)
    {
        foreach (var text in new[] { "Go on.", "Go on.\nThen report." })
        {
            var client = new Client(gemini: false) { Prompt = draft };
            var typer = client.Typer;
            Assert.Null(await client.Type(typer, text));
            // Nothing was pasted here, so nothing is taken out either.
            Assert.False(await typer.TakeOutAsync());
            Assert.Equal((draft, 0), (client.Prompt, client.Keys.Count));
        }
    }

    static UnsureDelivery Left(string text) => new(new SentText(text), DateTimeOffset.Now, 7);

    [Fact]
    public async Task What_an_earlier_send_left_goes_first_by_its_record_and_nothing_else_does()
    {
        var left = Left("/model neon");
        var client = new Client(gemini: false) { Prompt = "/model neon" };
        Assert.Null(await client.Typer.ReadyAsync(new SentText("Go on."), left: left));
        Assert.Equal("", client.Prompt);
        client = new Client(gemini: false) { Prompt = "What I write" };
        Assert.NotNull(await client.Typer.ReadyAsync(new SentText("Go on."), left: left));
        Assert.Empty(client.Keys);
    }

    /// <summary>No text goes in where nobody looked, or not since the last one.</summary>
    [Fact]
    public async Task A_paste_needs_a_look_of_its_own()
    {
        var client = new Client();
        var typer = client.Typer;
        await Assert.ThrowsAsync<InvalidOperationException>(() => typer.PasteAsync(new SentText("Go on.")));
        await client.Type(typer, "Go on.");
        await Assert.ThrowsAsync<InvalidOperationException>(() => typer.PasteAsync(new SentText("Go on.")));
        Assert.Equal(["Go on."], client.Sent);
    }

    /// <summary>The menu is closed and its prompt is back: only a command goes in before the reset (#941).</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task Behind_a_closed_limit_menu_only_a_command_goes_in(bool gemini)
    {
        var client = new Client(gemini) { Menu = true };
        Assert.Null(await client.Type(client.Typer, "Go on."));
        Assert.Null(await client.Type(client.Typer, "Go on."));
        Assert.Equal((0, 1), (client.Enters, client.Noted));
        Assert.Equal(Delivery.Taken, await client.Type(client.Typer, "/compact"));
        client.Limit = null;
        Assert.Equal(Delivery.Taken, await client.Type(client.Typer, "Go on."));
        Assert.Equal(["/compact", "Go on."], client.Sent);
    }

    /// <summary>The refusal comes between the paste and the Enter, or before the Enter is repeated.</summary>
    [Fact]
    public async Task A_limit_reached_after_the_paste_gets_no_Enter_and_the_text_goes_out_again()
    {
        var client = new Client(gemini: false) { OnPaste = c => c.Limit = c.MenuLimits };
        var typer = client.Typer;
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, "Go on."));
        Assert.True(await typer.TakeOutAsync());
        Assert.Equal((0, ""), (client.Enters, client.Prompt));
        client = new Client(gemini: false) { OnEnter = c => c.Limit = c.MenuLimits };
        Assert.Equal(Delivery.Still, await client.Type(client.Typer, "Go on."));
        Assert.Equal(1, client.Enters);
    }

    /// <summary>The first Enter is lost and then nothing can be seen (#929).</summary>
    [Fact]
    public async Task Without_a_sign_after_the_Enter_it_is_not_taken_for_delivered()
    {
        foreach (var hides in new Action<Client>[] { c => c.Blind = true, c => c.Menu = true, c => c.Dialog = true })
        {
            var client = new Client(gemini: false) { OnEnter = hides };
            Assert.Equal(Delivery.Unsure, await client.Type(client.Typer, "Go on."));
            Assert.Equal(1, client.Enters);
        }
        // What the client itself tells counts, whatever the screen shows.
        var told = new TaskCompletionSource();
        var quick = new Client(gemini: false) { OnEnter = c =>
        {
            c.Blind = true;
            told.SetResult();
        } };
        Assert.Equal(Delivery.Taken, await quick.Type(quick.Typer, "Go on.", told.Task));
    }

    [Fact]
    public async Task A_text_the_client_drops_gets_no_Enter()
    {
        var client = new Client { Deaf = true };
        var typer = client.Typer;
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, "Go on."));
        Assert.True(await typer.TakeOutAsync());
        Assert.Equal(0, client.Enters);
    }

    [Fact]
    public async Task What_was_typed_and_not_sent_is_taken_out_again()
    {
        var client = new Client(gemini: false) { OnEnter = _ => { } };
        var typer = client.Typer;
        Assert.Equal(Delivery.Still, await client.Type(typer, "Go on.\nThen report."));
        Assert.True(await typer.TakeOutAsync());
        Assert.Equal("", client.Prompt);
    }

    /// <summary>The text is taken late, between the last look and the clean-up: that it is gone does not say that it was not sent.</summary>
    [Fact]
    public async Task A_text_that_is_gone_already_was_not_taken_out()
    {
        var client = new Client(gemini: false) { OnEnter = _ => { } };
        var typer = client.Typer;
        Assert.Equal(Delivery.Still, await client.Type(typer, "Go on."));
        client.Take();
        Assert.True(await typer.TakeOutAsync());
        Assert.False(typer.TookOut);
        // The prompt was seen without it: what comes to stand there now is not known to be it.
        client.Prompt = "Go on.";
        Assert.False(await typer.TakeOutAsync());
        Assert.Equal(("Go on.", false), (client.Prompt, typer.TookOut));
    }

    /// <summary>The Enter is lost, or goes to something else, and the client draws an empty prompt (#929).</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task An_empty_prompt_after_the_Enter_is_no_proof(bool gemini)
    {
        var client = new Client(gemini) { OnEnter = c => c.Prompt = "" };
        var typer = client.Typer;
        Assert.Equal(Delivery.Unsure, await client.Type(typer, "Go on."));
        Assert.Equal((1, true, false), (client.Enters, typer.Sent!.Entered, typer.Sent.Own));
        // Its turn in the conversation is one, found while it is waited for.
        var found = new TaskCompletionSource();
        var looks = 0;
        client = new Client(gemini) { Waits = true, OnEnter = c =>
        {
            c.Prompt = "";
            c.OnLook = _ =>
            {
                if (++looks == 3) found.SetResult();
            };
        } };
        Assert.Equal(Delivery.Taken, await client.Type(client.Typer, "Go on.", found.Task));
        Assert.Equal((3, 1), (looks, client.Enters));
        // No event comes for these two: as before, the empty prompt is enough.
        foreach (var other in new[] { "/compact", SentText.Starting })
        {
            client = new Client(gemini) { Silent = true };
            Assert.Equal(Delivery.Taken, await client.Type(client.Typer, other));
        }
    }

    /// <summary>After the Enter the client puts a beginning of the text back: it can be anyone's, and gets no key (#927).</summary>
    [Fact]
    public async Task A_beginning_of_the_text_is_not_taken_out_for_it()
    {
        var client = new Client(gemini: false) { OnEnter = c => c.Prompt = "Go" };
        var typer = client.Typer;
        Assert.Equal(Delivery.Unsure, await client.Type(typer, "Go on."));
        // As the shell looks for it later.
        var (data, rows) = (await client.Look()).GetValueOrDefault();
        var look = ClientScreen.Of(data, rows);
        var record = typer.Sent!.After(look, 7, null);
        Assert.Equal(UnsureDelivery.Verdict.Wait, record.On(look, [], DateTimeOffset.Now));
        Assert.False(await client.Typer.TakeOutAsync(record));
        Assert.False(await client.Typer.TakeOutAsync(Left("Go on.")));
        Assert.Equal(("Go", 0), (client.Prompt, client.Keys.Count(k => k == "\u0015")));
        // Nor one that the paste itself left.
        client = new Client(gemini: false) { Draws = _ => "Go" };
        typer = client.Typer;
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, "Go on."));
        Assert.False(await typer.TakeOutAsync());
        Assert.Equal("Go", client.Prompt);
    }

    /// <summary>A menu comes up in the middle of clearing it row by row.</summary>
    [Fact]
    public async Task A_removal_that_was_begun_goes_on_later_by_its_record()
    {
        string Cut(string prompt) => prompt.LastIndexOf("\r\n", StringComparison.Ordinal) is > 0 and var at ? prompt[..at] : "";
        var client = new Client(gemini: false) { OnEnter = _ => { } };
        client.Clears = prompt =>
        {
            client.Update = true;
            return Cut(prompt);
        };
        var typer = client.Typer;
        Assert.Equal(Delivery.Still, await client.Type(typer, "One.\nTwo.\nThree."));
        Assert.False(await typer.TakeOutAsync());
        Assert.True(typer.Sent!.Begun);
        Assert.Contains(client.Records, r => r is { Begun: true, Own: true });
        var left = client.Prompt;
        (client.Update, client.Clears) = (false, Cut);
        // The same rest without that record.
        Assert.False(await client.Typer.TakeOutAsync(typer.Sent with { Begun = false }));
        Assert.Equal(left, client.Prompt);
        Assert.True(await client.Typer.TakeOutAsync(typer.Sent));
        Assert.Equal("", client.Prompt);
    }

    /// <summary>Another thread finds out that the provider is signed out while this text is read in, or while its Enter is waited for (#996).</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_sign_in_lost_after_the_paste_gets_no_Enter(bool gemini)
    {
        var client = new Client(gemini) { OnPaste = c => c.SignedOut = "Gemini is not signed in" };
        var typer = client.Typer;
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, "Go on."));
        Assert.Equal("Gemini is not signed in", typer.Refused?.Why);
        Assert.True(await typer.TakeOutAsync());
        Assert.Equal((0, ""), (client.Enters, client.Prompt));
        Assert.Null(await client.Type(client.Typer, "Go on."));
        // After an Enter that was lost: no second one, and it is known to stand there.
        client = new Client(gemini) { OnEnter = c => c.SignedOut = "Gemini is not signed in" };
        Assert.Equal(Delivery.Still, await client.Type(client.Typer, "Go on."));
        Assert.Equal(1, client.Enters);
        // The command that signs in again.
        client = new Client(gemini) { SignedOut = "Gemini is not signed in" };
        Assert.Equal(Delivery.Taken, await client.Type(client.Typer, "/login"));
    }

    /// <summary>A task is deleted, or moved, while the text of its run waits for its paste or its Enter (#972).</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task The_run_of_a_task_that_is_gone_gets_no_key(bool moved)
    {
        ScheduledTask Task(string target) => new("nightly", "heartbeat", "Nightly", "Look.", "ACTIVE", "", target, "important", 0, 0, new Dictionary<string, object>());
        ScheduledTask? disk = null;
        PendingRun Run(Client client)
        {
            var run = new PendingRun(Task("a"), DateTimeOffset.Now);
            var waiting = new Dictionary<string, PendingRun> { [run.Task.Id] = run };
            disk = run.Task;
            client.Wanted = () => run.IsLive(waiting, _ => disk, _ => disk is not null);
            return run;
        }
        void Gone() => disk = moved ? Task("b") : null;
        var client = new Client();
        var sent = new SentText(Run(client).Text);
        var typer = client.Typer;
        Assert.Null(await typer.ReadyAsync(sent));
        Gone();
        Assert.True((await typer.PasteAsync(sent))?.Unwanted);
        Assert.Empty(client.Keys);
        client = new Client { OnPaste = _ => Gone() };
        typer = client.Typer;
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, Run(client).Text));
        Assert.True(await typer.TakeOutAsync());
        Assert.Equal((0, ""), (client.Enters, client.Prompt));
        client = new Client { OnEnter = _ => Gone() };
        Assert.Equal(Delivery.Still, await client.Type(client.Typer, Run(client).Text));
        Assert.Equal(1, client.Enters);
    }

    /// <summary>The screen is lost after the Enter, and the client restarts before the wait ends: the turn that it recorded right after the Enter
    /// is this text's (#997).</summary>
    [Fact]
    public async Task What_is_not_known_has_the_time_and_the_process_of_its_first_Enter()
    {
        var (began, at) = (DateTimeOffset.Now, DateTimeOffset.MinValue);
        var client = new Client(gemini: false) { OnEnter = c => (at, c.Blind, c.Process) = (DateTimeOffset.Now, true, 8) };
        var typer = client.Typer;
        Assert.Equal(Delivery.Unsure, await client.Type(typer, "Go on."));
        Assert.True(DateTimeOffset.Now - at >= TimeSpan.FromSeconds(0.1));
        Assert.InRange(typer.Sent!.Since, began, at);
        Assert.Equal((7, true), (typer.Sent.Client, typer.Sent.Entered));
        Assert.Equal(typer.Sent, client.Records[0]);
        // As long as the real wait is.
        Assert.Equal(UnsureDelivery.Verdict.Arrived, typer.Sent.On(null, [("Go on.", at.AddSeconds(1))], at.AddSeconds(15)));
        // A second Enter does not move it.
        client = new Client(gemini: false) { OnEnter = c =>
        {
            if (c.Enters == 1) at = DateTimeOffset.Now;
            else c.Blind = true;
        } };
        typer = client.Typer;
        Assert.Equal(Delivery.Unsure, await client.Type(typer, "Go on."));
        Assert.Equal(2, client.Enters);
        Assert.True(typer.Sent!.Since <= at);
    }

    /// <summary>A mention at the end opens a list of files, where Enter would choose one.</summary>
    [Fact]
    public async Task A_mention_at_the_end_is_closed_with_a_blank()
    {
        var client = new Client();
        await client.Type(client.Typer, "Look at @src");
        await client.Type(client.Typer, "Mail a@b.c");
        Assert.Equal(["\u001b[200~Look at @src \u001b[201~", "\u001b[200~Mail a@b.c\u001b[201~"], client.Keys.Where(k => k != "\r"));
    }
}
