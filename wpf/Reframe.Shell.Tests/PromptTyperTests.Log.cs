using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What the log gets of a screen that is not the prompt (#1120): only rows that cannot be the user's.</summary>
public partial class PromptTyperTests
{
    static List<string> Logged(string screen, bool gemini = false) => ClientScreen.LogRows(screen, 50, ClientScreen.Of(screen, 50, gemini));

    [Fact]
    public async Task Another_screen_comes_with_its_rows()
    {
        var no = await new Client { Dialog = true }.Typer.ReadyAsync(new SentText("Go on."));
        Assert.Equal(["Do you want to proceed?"], no!.Screen);
        // Its prompt, which is not free, is no other screen.
        Assert.Null((await new Client { Prompt = "mine" }.Typer.ReadyAsync(new SentText("Go on.")))!.Screen);
    }

    [Fact]
    public void Below_a_prompt_the_log_gets_what_stands_there_and_not_the_prompt()
    {
        var rows = Logged(Gemini("my secret", "Update now?\r\n> Yes\r\n  No\r\n"), gemini: true);
        Assert.Equal(["Update now?", "> Yes", "  No"], rows.Take(3));
        Assert.DoesNotContain(rows, r => r.Contains("secret") || r.Contains("starting"));
        // What was taken for the prompt can be none: another one under it.
        Assert.DoesNotContain(Logged(Gemini("", $"Update now?\r\n> Yes\r\n{Wide}\r\n> my secret\r\n"), gemini: true), r => r.Contains("secret"));
    }

    /// <summary>The lower rule covered, also in shell mode and with a blank line; the upper one out of view; the rows above both not shown.</summary>
    [Theory]
    [InlineData("❯ first\r\n\r\n  private second paragraph\r\n\r\nUpdate now?")]
    [InlineData("! private command\r\nUpdate now?")]
    [InlineData("  > private\r\nUpdate now?")]
    [InlineData("│ > private │\r\nUpdate now?")]
    public void Without_a_whole_prompt_nothing_from_its_first_row_on_is_logged(string prompt)
    {
        Assert.Equal(["Done."], Logged($"Done.\r\n{prompt}"));
        Assert.Empty(Logged($"Done.\r\n{Wide}\r\n{prompt}"));
    }

    [Fact]
    public void The_end_of_a_tall_prompt_is_not_logged()
    {
        Assert.Equal(["  Opus"], Logged($"  private\r\n  end of it\r\n{Wide}\r\n  Opus"));
        Assert.Empty(Logged($"{new string('─', 20)} ↑ 9 more\r\n  private\r\nUpdate now?"));
    }

    [Fact]
    public void Rows_with_an_address_or_a_long_value_go_with_those_beside_them()
    {
        // Each broken over two rows (#1142).
        Assert.Equal(["One", "Six"], Logged("One\r\nTwo\r\nsample@exam\r\nple.invalid\r\nSix"));
        Assert.Equal(["One", "Six"], Logged("One\r\nTwo\r\nabcd1234efgh5678\r\nijkl\r\nSix"));
        Assert.Equal(["One", "Six"], Logged("One\r\nTwo\r\nabcdEFGHijklMNOP\r\nijkl\r\nSix"));
        Assert.Equal(["Authentication required.", "Next"], Logged("Authentication required.\r\nNext"));
    }

    [Fact]
    public void The_log_gets_eight_short_rows_once()
    {
        var rows = Enumerable.Range(1, 40).Select(n => $"line {n}").ToList();
        Assert.Equal(rows.TakeLast(8), Logged(string.Join("\r\n", rows)));
        Assert.Equal(60, Assert.Single(Logged(string.Concat(Enumerable.Repeat("word ", 40)))).Length);
        var log = new ScreenLog();
        Assert.True(log.IsNew("a", ["Update in 9 s?"]));
        Assert.False(log.IsNew("a", ["Update in 8 s?"]));
        Assert.True(log.IsNew("b", ["Update in 8 s?"]));
        Assert.True(log.IsNew("a", ["Sign in?"]));
        Assert.False(log.IsNew("a", ["Update in 7 s?"]));
    }
}
