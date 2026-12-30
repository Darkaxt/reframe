using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Once all of a text was seen in the prompt, one look at a prompt without it ends that it is Reframe's, whatever the look was for (#927).</summary>
public partial class PromptTyperTests
{
    /// <summary>What the prompt shows from now on, look by look; the last stays.</summary>
    static Action<Client> Shows(params string[] looks)
    {
        var next = 0;
        return client => client.Prompt = looks[Math.Min(next++, looks.Length - 1)];
    }

    /// <summary>It stands there all through the wait, is gone at the very look before the second Enter, and then the same echo comes back.</summary>
    [Theory]
    [InlineData(true, "")]
    [InlineData(false, "")]
    [InlineData(false, "Another draft")]
    public async Task What_was_gone_at_the_look_before_the_retry_gets_no_second_Enter(bool gemini, string instead)
    {
        var client = new Client(gemini) { Again = TimeSpan.Zero, OnEnter = c => c.OnLook = Shows("Go on.", instead, "Go on.") };
        var typer = client.Typer;
        Assert.Equal(Delivery.Unsure, await client.Type(typer, "Go on."));
        Assert.False(typer.Sent!.Own);
        Assert.False(await typer.TakeOutAsync());
        Assert.False(await typer.HoldsAsync(new SentText("Go on.")));
        Assert.Equal((1, 0, "Go on."), (client.Enters, client.Keys.Count(k => k == "\u0015"), client.Prompt));
        // As it is kept and looked for, it is nobody's either.
        Assert.False(client.Records[^1].Own);
    }

    /// <summary>The same before the first Enter: then it got none, and it is not taken out.</summary>
    [Fact]
    public async Task What_was_gone_at_the_look_before_the_first_Enter_gets_none()
    {
        var client = new Client(gemini: false) { OnPaste = c => c.OnLook = Shows("Go on.", "", "Go on.") };
        var typer = client.Typer;
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, "Go on."));
        Assert.False(typer.Sent!.Own);
        Assert.False(await typer.TakeOutAsync());
        Assert.Equal((1, "Go on."), (client.Keys.Count, client.Prompt));
    }

    [Fact]
    public async Task What_was_gone_at_the_look_before_it_is_taken_out_stays()
    {
        var client = new Client(gemini: false) { OnEnter = _ => { } };
        var typer = client.Typer;
        Assert.Equal(Delivery.Still, await client.Type(typer, "Go on."));
        client.OnLook = Shows("What I write", "Go on.");
        Assert.False(await typer.TakeOutAsync());
        Assert.DoesNotContain("\u0015", client.Keys);
    }

    /// <summary>Reframe starts again after a paste without an Enter: whatever its prompt shows of it, the message goes in once (#1024).</summary>
    [Theory]
    [InlineData("Go on.", true)]
    [InlineData("Go on.", false)]
    [InlineData("", true)]
    [InlineData("", false)]
    public async Task What_got_no_Enter_before_a_restart_goes_in_once(string shown, bool gemini)
    {
        var left = new UnsureDelivery(new SentText("Go on."), DateTimeOffset.Now.AddHours(-3), 7, Entered: false);
        var client = new Client(gemini) { Prompt = shown };
        var typer = client.Typer;
        var sent = new SentText("Go on.");
        Assert.Null(await typer.ReadyAsync(sent, left: left));
        Assert.Null(await typer.PasteAsync(sent));
        Assert.True(await typer.SeenAsync(sent));
        Assert.Equal(Delivery.Taken, await typer.EnterAsync(sent, Task.CompletedTask));
        Assert.Equal(["Go on."], client.Sent);
        Assert.Equal((1, shown.Length > 0 ? 1 : 0), (client.Enters, client.Keys.Count(k => k == "\u0015")));
    }

    /// <summary>What an earlier send left is watched the same way while the next one waits for the prompt.</summary>
    [Fact]
    public async Task What_an_earlier_send_left_and_was_gone_once_stays_too()
    {
        var client = new Client(gemini: false) { OnLook = Shows("What I write", "/model neon") };
        Assert.NotNull(await client.Typer.ReadyAsync(new SentText("Go on."), left: Left("/model neon")));
        Assert.Empty(client.Keys);
        Assert.False(client.Records[^1].Own);
    }

    /// <summary>A menu, a screen that cannot be read, and what is drawn before all of it stands there, end nothing.</summary>
    [Fact]
    public async Task Only_a_prompt_seen_without_it_ends_it()
    {
        foreach (var hides in new Action<Client, bool>[] { (c, on) => c.Blind = on, (c, on) => c.Update = on, (c, on) => c.Dialog = on })
        {
            var looks = 0;
            var client = new Client(gemini: false) { Waits = true, OnEnter = c =>
            {
                c.OnEnter = null;
                c.OnLook = now => hides(now, ++looks == 1);
            } };
            Assert.Equal(Delivery.Taken, await client.Type(client.Typer, "Go on."));
            Assert.Equal((2, 1), (client.Enters, client.Sent.Count));
        }
        var drawn = new Client(gemini: false) { Waits = true, OnPaste = c => c.OnLook = now =>
        {
            Shows("Go")(now);
            now.OnLook = later => (later.Prompt, later.OnLook) = ("Go on.", null);
        } };
        Assert.Equal(Delivery.Taken, await drawn.Type(drawn.Typer, "Go on."));
        Assert.Equal(["Go on."], drawn.Sent);
    }

    /// <summary>The connection breaks after the paste: nothing can be seen or written any more, and no error tells (#1018).</summary>
    [Fact]
    public async Task A_note_whose_connection_breaks_after_the_paste_waits_once_and_its_paste_goes_first()
    {
        var text = new SentText("Go on.");
        var client = new Client(gemini: false) { OnPaste = c => c.Blind = true };
        var typer = client.Typer;
        var sends = new DirectSends();
        var send = sends.Begin(new HeldMessage("a", "Worker", "", "Reframe", text.Text, 1));
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, text.Text));
        Assert.False(await typer.TakeOutAsync());
        Assert.Equal((true, false), (typer.Sent!.Own, typer.Sent.Entered));
        var waits = sends.End(send, DirectSends.WaitsUnwritten(text, writable: true, inReframe: true, runs: true), unsure: false);
        Assert.Equal(text.Text, waits!.Text);
        Assert.Empty(sends.Stop((_, record) => record));
        // Connected again: the paste stands there still, and the message goes in from the queue.
        (client.Blind, client.OnPaste) = (false, null);
        Assert.Equal("Go on.", client.Prompt);
        Assert.Null(await client.Typer.ReadyAsync(text, left: typer.Sent));
        Assert.Equal("", client.Prompt);
        Assert.Equal(Delivery.Taken, await client.Type(client.Typer, waits.Text));
        Assert.Equal(["Go on."], client.Sent);
    }

    /// <summary>A broadcast that is typed in directly: its thread is paused after the paste (#1015).</summary>
    [Fact]
    public async Task A_pause_after_the_paste_takes_a_direct_broadcast_out_and_it_waits_once()
    {
        var paused = false;
        var text = new SentText("Commit your work.");
        var client = new Client(gemini: false) { OnPaste = _ => paused = true, Wanted = () => !SendCheck.HeldByPause(text, paused, exempt: false, starts: false) };
        var typer = client.Typer;
        var sends = new DirectSends();
        var send = sends.Begin(new HeldMessage("a", "Worker", "", "Reframe", text.Text, 1, Theirs: true));
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, text.Text));
        Assert.True(typer.Refused!.Unwanted);
        Assert.True(await typer.TakeOutAsync());
        Assert.Equal((0, ""), (client.Enters, client.Prompt));
        var waits = sends.End(send, waits: true, unsure: false);
        Assert.Equal((text.Text, true), (waits!.Text, waits.Theirs));
        Assert.Null(waits.Unsure());
        Assert.Empty(sends.Stop((_, record) => record));
    }
}
