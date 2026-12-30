using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What the log gets of a screen that is not the prompt (#1120): only rows that cannot be the user's.</summary>
public partial class PromptTyperTests
{
    const string Header = "another screen stands below its prompt";

    static List<string> Logged(string screen, bool gemini = false) => ClientScreen.LogLines(screen, 50, ClientScreen.Of(screen, 50, gemini));

    /// <summary>What the log gets of these rows below a prompt.</summary>
    static List<string> LoggedBelow(params string[] rows) => Logged($"Done.\r\n{Wide}\r\n❯ my secret\r\n{Wide}\r\n{string.Join("\r\n", rows)}");

    [Fact]
    public async Task Another_screen_comes_with_what_the_log_gets()
    {
        var no = await new Client { Dialog = true }.Typer.ReadyAsync(new SentText("Go on."));
        Assert.Equal(["no prompt was found; 3 rows are shown"], no!.Screen);
        // Its prompt, which is not free, is no other screen.
        Assert.Null((await new Client { Prompt = "mine" }.Typer.ReadyAsync(new SentText("Go on.")))!.Screen);
    }

    [Fact]
    public void Below_a_prompt_the_log_gets_what_stands_there_and_not_the_prompt()
    {
        Assert.Equal([Header, "| Update now?", "|   No"], LoggedBelow("Update now?", "", "  No"));
        var rows = Logged(Gemini("my secret", "Update now?\r\n> Yes\r\n  No\r\n"), gemini: true);
        Assert.Equal([Header, "| Update now?", "| > Yes", "|   No"], rows.Take(4));
        Assert.DoesNotContain(rows, r => r.Contains("secret") || r.Contains("starting"));
        // What was taken for the prompt can be none: another one under it.
        Assert.DoesNotContain(Logged(Gemini("", $"Update now?\r\n> Yes\r\n{Wide}\r\n> my secret\r\n"), gemini: true), r => r.Contains("secret"));
    }

    /// <summary>No rule; the lower one covered; the upper one out of view.</summary>
    [Theory]
    [InlineData("Done.\r\n❯ private\r\nUpdate now?", 3)]
    [InlineData("Done.\r\n─────\r\n❯ private\r\n\r\nUpdate now?", 4)]
    [InlineData("  private\r\n─────\r\n  Opus", 3)]
    public void Without_a_whole_prompt_no_row_is_logged(string screen, int rows) =>
        Assert.Equal([$"no prompt was found; {rows} rows are shown"], Logged(screen.Replace("─────", Wide)));

    [Fact]
    public void Rows_with_an_address_or_a_long_run_go_with_those_beside_them()
    {
        // Broken over two rows (#1142); a long word is no exception.
        foreach (var (row, next) in new[] { ("a@b", "c.invalid"), ("abcd1234efgh", "ijkl"), ("abcdefghijkl", "mnop") })
            Assert.Equal([Header, "| One", "| Six"], LoggedBelow("One", "Two", row, next, "Six"));
    }

    [Fact]
    public void The_log_gets_eight_short_rows_once()
    {
        var rows = Enumerable.Range(1, 20).Select(n => $"line {n}").ToArray();
        Assert.Equal(rows.Take(8).Select(r => "| " + r).Prepend(Header), LoggedBelow(rows));
        Assert.Equal(62, LoggedBelow(string.Concat(Enumerable.Repeat("word ", 40)))[1].Length);
        var log = new ScreenLog();
        Assert.True(log.IsNew("a", ["Update in 9 s?"]));
        Assert.False(log.IsNew("a", ["Update in 8 s?"]));
        Assert.True(log.IsNew("b", ["Update in 8 s?"]));
        Assert.True(log.IsNew("a", ["Sign in?"]));
        Assert.False(log.IsNew("a", ["Update in 7 s?"]));
    }
}
