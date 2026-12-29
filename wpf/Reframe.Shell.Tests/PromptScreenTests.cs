using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Screens as the host's snapshot writes them, the prompt drawn as Claude Code 2.1.355 draws it.</summary>
public class PromptScreenTests
{
    const string Grey = "\u001b[0;38;2;136;136;136m", Plain = "\u001b[0m", Cursor = "\u001b[0;7m \u001b[0m";
    static readonly string Rule = Grey + new string('─', 60) + Plain;

    static string Screen(string prompt, string? over = null, string hints = "") =>
        $"old output\r\n{hints}\r\n{over ?? Rule}\r\n{prompt}\r\n{Rule}\r\n  \u001b[0;38;2;255;193;7m⏵⏵\u001b[1Cauto mode on{Plain}\r\n\r\n\u001b[0m\u001b[3;3H";

    [Fact]
    public void An_empty_prompt_is_seen()
    {
        Assert.True(PromptScreen.IsEmpty(Screen("❯\u00a0" + Cursor), 40));
        Assert.True(PromptScreen.IsEmpty(Screen("> " + Cursor), 40));
        Assert.True(PromptScreen.IsEmpty(Screen(">"), 40));
        // The thread's name in the rule above it.
        Assert.True(PromptScreen.IsEmpty(Screen("> " + Cursor, Grey + new string('─', 40) + Plain + " Shop Auditor " + Grey + "──" + Plain), 40));
        // Only the placeholder.
        Assert.True(PromptScreen.IsEmpty(Screen("❯\u00a0\u001b[0;7mT\u001b[0;2mry\u001b[1Cthis" + Plain), 40));
        // Only the suggested prompt, not taken; hints over the prompt.
        Assert.True(PromptScreen.IsEmpty(Screen("❯\u00a0\u001b[0;7mr\u001b[0;2mun\u001b[1Cthe\u001b[1Cunit\u001b[1Ctests" + Plain), 40));
        Assert.True(PromptScreen.IsEmpty(Screen("❯\u00a0" + Cursor, hints: Grey + "◐ medium · /effort" + Plain), 40));
    }

    [Fact]
    public void A_written_or_unknown_prompt_is_never_taken_for_empty()
    {
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0hello" + Cursor), 40));
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0\u001b[0;7mh\u001b[0mello"), 40));
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0\u001b[0;7mh" + Plain), 40));
        // The suggested prompt, taken.
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0run\u001b[1Cthe\u001b[1Cunit\u001b[1Ctests" + Cursor), 40));
        // Text put away with Ctrl+S comes back after the next prompt sent.
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0" + Cursor, hints: Grey + "\u001b[64C◐\u001b[1Cmedium · /effort · draft\u001b[1Cstashed" + Plain), 40));
        // A command in colour: the 2 in 38;2;r;g;b is not dim. One with the rest of its name suggested dim.
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0\u001b[0;38;2;80;80;250m/rename x" + Plain), 40));
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0/re\u001b[0;7mn\u001b[0;2mame" + Plain), 40));
        // Several lines, the first one empty; shell mode; a dialog; nothing.
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0\r\n  second" + Cursor), 40));
        Assert.False(PromptScreen.IsEmpty(Screen("!\u00a0" + Cursor), 40));
        Assert.False(PromptScreen.IsEmpty("Do you want to proceed?\r\n❯ 1. Yes\r\n  2. No", 40));
        Assert.False(PromptScreen.IsEmpty("", 40));
        // The prompt in use holds a draft (several lines, or shell mode) below an older empty one still on the screen.
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0" + Cursor) + "\r\n" + Screen("❯\u00a0first\r\n  second" + Cursor), 40));
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0" + Cursor) + "\r\n" + Screen("!\u00a0ls" + Cursor), 40));
        // One that has scrolled off the screen.
        Assert.False(PromptScreen.IsEmpty(Screen("❯\u00a0" + Cursor) + string.Concat(Enumerable.Repeat("\r\nline", 40)), 40));
    }
}
