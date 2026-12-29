using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What Reframe types goes in a prompt or nowhere (#924). The menu is Gemini's client's own after a refusal, as recorded: it
/// stands below a prompt that stays drawn and empty, and Enter opens the upgrade page.</summary>
public class PromptTyperTests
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

    static (Standing, string) At(string screen, bool gemini = false, bool command = false)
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
        Assert.Equal(Standing.Other, At("").Item1);
        // The commands that match what is typed are listed below the prompt.
        var listed = Claude("/model opus", "  ❯ /model   Choose the model\r\n");
        Assert.Equal(Standing.Other, At(listed).Item1);
        Assert.Equal((Standing.Prompt, "/model opus"), At(listed, command: true));
    }

    /// <summary>A client with a prompt, and over it the menu until Esc: a paste is lost in the menu, and Enter opens the page.</summary>
    sealed class Client(bool gemini = true)
    {
        public string Prompt = "";
        public bool Menu, Dialog, Deaf, Stuck;
        /// <summary>Looks until a paste is drawn; a paste that opens the menu instead.</summary>
        public int Late;
        public bool MenuOnPaste;
        public int PagesOpened;
        public readonly List<string> Sent = [], Keys = [];
        string? coming;

        public Task Write(string data)
        {
            Keys.Add(data);
            if (Dialog) return Task.CompletedTask;
            if (Menu)
            {
                if (data == "\r") PagesOpened++;
                if (data == "\u001b" && !Stuck) Menu = false;
            }
            else if (data == "\r")
            {
                if (Prompt.Length > 0) Sent.Add(Prompt);
                Prompt = "";
            }
            else if (data == "\u0015") Prompt = "";
            else if (MenuOnPaste) Menu = true;
            else if (data != "\u001b" && !Deaf) coming = data.Replace("\u001b[200~", "").Replace("\u001b[201~", "");
            return Task.CompletedTask;
        }

        public Task<(string, int)?> Look()
        {
            if (coming is not null && Late-- <= 0) (Prompt, coming) = (coming, null);
            var screen = Dialog ? "Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No" : gemini ? Gemini(Prompt, Menu ? LimitMenu : "") : Claude(Prompt);
            return Task.FromResult<(string, int)?>((screen, 50));
        }

        public PromptTyper Typer => new(Write, Look, async () => await Task.Yield(), gemini)
        {
            Patience = TimeSpan.FromSeconds(Deaf ? 0.1 : 20), Settles = TimeSpan.FromSeconds(0.05), Closing = TimeSpan.FromSeconds(0.05),
        };

        /// <summary>As the shell types: Enter only after the text is seen.</summary>
        public async Task<bool> Type(PromptTyper typer, string text)
        {
            if (await typer.ReadyAsync() is not null) return false;
            await Write("\u001b[200~" + text + "\u001b[201~");
            if (!await typer.SeenAsync(text)) return false;
            await Write("\r");
            return true;
        }
    }

    [Fact]
    public async Task The_menu_of_a_reached_limit_is_closed_with_Esc_and_never_gets_Enter()
    {
        var client = new Client { Menu = true };
        Assert.True(await client.Type(client.Typer, "Go on."));
        Assert.Equal("\u001b", client.Keys[0]);
        Assert.Single(client.Keys, k => k == "\u001b");
        Assert.Equal(["Go on."], client.Sent);
        Assert.Equal(0, client.PagesOpened);
    }

    [Fact]
    public async Task A_menu_that_stays_gets_Esc_twice_and_nothing_else()
    {
        var client = new Client { Menu = true, Stuck = true };
        Assert.False(await client.Type(client.Typer, "Go on."));
        Assert.Equal(["\u001b", "\u001b"], client.Keys);
    }

    [Fact]
    public async Task A_question_or_dialog_gets_no_key_at_all()
    {
        var client = new Client(gemini: false) { Dialog = true };
        Assert.False(await client.Type(client.Typer, "Go on."));
        Assert.Empty(client.Keys);
    }

    [Fact]
    public async Task A_menu_that_comes_up_with_the_paste_gets_no_Enter()
    {
        var client = new Client { MenuOnPaste = true };
        var typer = client.Typer;
        Assert.False(await client.Type(typer, "Go on."));
        Assert.True(await typer.TakeOutAsync());
        Assert.DoesNotContain("\r", client.Keys);
        Assert.Equal(0, client.PagesOpened);
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task Enter_waits_for_a_text_drawn_late_and_is_not_repeated_once_it_is_gone(bool gemini)
    {
        var client = new Client(gemini) { Late = 40 };
        var typer = client.Typer;
        Assert.True(await client.Type(typer, "A long text."));
        Assert.Equal(["A long text."], client.Sent);
        Assert.False(await typer.HoldsAsync("A long text."));
    }

    [Fact]
    public async Task A_text_the_client_drops_gets_no_Enter()
    {
        var client = new Client { Deaf = true };
        var typer = client.Typer;
        Assert.False(await client.Type(typer, "Go on."));
        Assert.True(await typer.TakeOutAsync());
        Assert.DoesNotContain("\r", client.Keys);
    }

    [Fact]
    public async Task What_was_typed_and_not_sent_is_taken_out_again()
    {
        var client = new Client(gemini: false);
        var typer = client.Typer;
        Assert.Null(await typer.ReadyAsync());
        await client.Write("Go on.");
        Assert.True(await typer.SeenAsync("Go on."));
        Assert.True(await typer.TakeOutAsync());
        Assert.Equal("", client.Prompt);
    }

    [Fact]
    public void A_text_taller_than_the_screen_is_known_by_its_end()
    {
        var screen = string.Join("\r\n", Enumerable.Range(0, 60).Select(n => $"  row {n} of a long message")) + $"\r\n{Wide}\r\n  Opus 5.6\r\n";
        Assert.True(ClientScreen.EndsWith(screen, 50, "It starts here.\nrow 58 of a long message\nrow 59 of a long message"));
        Assert.False(ClientScreen.EndsWith(screen, 50, "Another message that ends otherwise"));
    }
}
