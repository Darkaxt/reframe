using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>The survey that Gemini's client shows at its prompt, and what the log gets of another screen (#1120). Only the survey's sentence is known,
/// and that its answers are numbered: the layouts here are made up.</summary>
public partial class PromptTyperTests
{
    const string SurveyBelow = "How's the CLI experience so far? Help us improve:\r\n> 1. Great\r\n  2. Fine\r\n  3. Bad\r\n  0. Dismiss\r\n";

    static string SurveyOver(string prompt) => Gemini(prompt).Replace($"\u001b[0;90m{Wide}\u001b[0m\r\n\u001b[0;94m>", $"{SurveyBelow}\u001b[0;90m{Wide}\u001b[0m\r\n\u001b[0;94m>");

    [Theory]
    [InlineData(SurveyBelow)]
    [InlineData("  ● How’s the CLI experience so far? Help us improve: 1 2 3 4 5\r\n")]
    [InlineData("How's the CLI experience\r\nso far? Help us\r\nimprove:\r\n\r\n [1] Good  [2] Bad\r\n esc to dismiss\r\n")]
    [InlineData("╭──────╮\r\n│ How's the CLI experience so far? Help us improve: │\r\n│ > 1. Good │\r\n│   2. Bad │\r\n╰──────╯\r\n")]
    public void The_survey_below_the_prompt_is_no_menu(string survey)
    {
        var look = ClientScreen.Of(Gemini("", survey), 50, gemini: true);
        Assert.Equal((Standing.Prompt, "", true), (look.At, look.Text, look.Survey));
        // Another question behind it is one, and a limit stays one.
        Assert.Equal(Standing.Other, At(Gemini("", survey + "Allow this command?\r\n> 1. Yes\r\n  2. No\r\n"), gemini: true).Item1);
        Assert.Equal(Standing.LimitMenu, At(Gemini("", survey + LimitMenu), gemini: true).Item1);
    }

    [Fact]
    public void The_survey_is_known_right_above_the_prompt_only()
    {
        Assert.True(ClientScreen.Of(SurveyOver(""), 50, gemini: true).Survey);
        // Told of in the conversation.
        Assert.False(ClientScreen.Of(SurveyOver("").Replace("0. Dismiss\r\n", "0. Dismiss\r\nIt is known now.\r\n"), 50, gemini: true).Survey);
        // In the prompt's place: no prompt.
        Assert.False(At(SurveyBelow, gemini: true).Item1 == Standing.Prompt);
    }

    [Fact]
    public async Task The_survey_lets_a_message_in_and_gets_no_key_but_the_paste_and_Enter()
    {
        var client = new Client { Survey = true };
        Assert.Equal(Delivery.Taken, await client.Type(client.Typer, "Go on."));
        Assert.Equal(["Go on."], client.Sent);
        Assert.Equal(2, client.Keys.Count);
        Assert.Equal(1, client.Enters);
        Assert.Equal(0, client.Elsewhere);
    }

    [Fact]
    public async Task A_survey_that_stays_beside_the_message_gets_no_Enter()
    {
        var client = new Client { Survey = true, SurveyStays = true };
        var typer = client.Typer;
        Assert.Equal(Delivery.NotSeen, await client.Type(typer, "Go on."));
        Assert.True(await typer.TakeOutAsync());
        Assert.Equal((0, ""), (client.Enters, client.Prompt));
        // Its thread is started anew for it as for any other screen.
        Assert.NotNull(typer.Stood);
    }

    // ---------- what the log gets ----------

    [Fact]
    public async Task Another_screen_comes_with_its_lines()
    {
        var client = new Client { Update = true };
        var no = await client.Typer.ReadyAsync(new SentText("Go on."));
        Assert.Contains(no!.Screen!.Lines, l => l.Contains("Update now"));
        Assert.False(no.Screen.HoldsText);
        Assert.Null((await new Client { Prompt = "mine" }.Typer.ReadyAsync(new SentText("Go on.")))!.Screen);
    }

    [Fact]
    public void The_log_gets_no_text_of_the_prompt_no_address_and_no_token()
    {
        const string Below = "> Sign in as someone@example.org\r\n  Code abcdefghijklmnopqrstuvwxyz0123456789\r\n";
        var stand = ClientScreen.StandOf(Gemini("my secret plan", Below), 50, gemini: true);
        var all = string.Join("\n", stand.Lines);
        Assert.True(stand.HoldsText);
        Assert.StartsWith("───", stand.Lines[0]);
        Assert.Contains("> Sign in as (e-mail)", all);
        Assert.Contains("Code (long token)", all);
        Assert.DoesNotContain("secret", all);
        Assert.DoesNotContain("starting", all);
        Assert.False(ClientScreen.StandOf(Gemini("", Below), 50, gemini: true).HoldsText);
        // The lower rule is covered.
        var covered = ClientScreen.StandOf($"Done.\r\n{Wide}\r\n❯ my secret\r\n  plan\r\n\r\nUpdate now?", 50);
        Assert.True(covered.HoldsText);
        Assert.DoesNotContain(covered.Lines, l => l.Contains("secret") || l.Contains("plan"));
        Assert.Equal("Update now?", covered.Lines[^1]);
        // A message sent before is not the user's unsent one, but not for the log either.
        var sent = ClientScreen.StandOf($"{new string('x', 90)}\r\n{Old}\r\n> my secret\r\nanswer\r\n\r\nWhat now?", 50, gemini: true);
        Assert.False(sent.HoldsText);
        Assert.DoesNotContain(sent.Lines, l => l.Contains("secret"));
        Assert.True(ClientScreen.StandOf($"draft stashed\r\n{Wide}\r\n❯ \r\n{Wide}\r\n  ❯ 1. Yes", 50).HoldsText);
    }

    [Fact]
    public void The_log_gets_twenty_lines_once()
    {
        var rows = Enumerable.Range(1, 40).Select(n => $"line {n}");
        var last = ClientScreen.StandOf(string.Join("\r\n", rows), 50);
        Assert.Equal((20, "line 40"), (last.Lines.Count, last.Lines[^1]));
        Assert.Equal(20, ClientScreen.StandOf(Gemini("", string.Concat(rows.Select(r => r + "\r\n"))), 60, gemini: true).Lines.Count);
        var log = new ScreenLog();
        ClientScreen.Stand At(string line) => new([line], false);
        Assert.True(log.IsNew("a", At("Update in 9 s?")));
        Assert.False(log.IsNew("a", At("Update in 8 s?")));
        Assert.True(log.IsNew("b", At("Update in 8 s?")));
        Assert.True(log.IsNew("a", At("Sign in?")));
        Assert.False(log.IsNew("a", At("Update in 7 s?")));
    }
}
