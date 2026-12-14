using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Threads' goals (ThreadGoals): open_thread's goal and set_goal.</summary>
public class ThreadGoalsTests
{
    static SessionRecord Thread(string provider, string? goal = null, string? sent = null, string? openedBy = "opener") =>
        new() { Id = "child", OpenedBy = openedBy, Launch = new LaunchOptions { Provider = provider }, Goal = goal, GoalSent = sent };

    [Fact]
    public void A_goal_is_one_line_within_the_limit()
    {
        Assert.Equal("render every image and report", ThreadGoals.Normalize("  render every image\r\n and   report \n"));
        Assert.Null(ThreadGoals.Normalize(" \n "));
        Assert.Null(ThreadGoals.Normalize(null));
        Assert.Equal(ThreadGoals.MaxLength, ThreadGoals.Normalize(new string('x', ThreadGoals.MaxLength + 10))!.Length);
    }

    [Fact]
    public void A_claude_or_gpt_thread_is_given_its_goal_with_slash_goal_once()
    {
        Assert.Equal("/goal all done", ThreadGoals.ToType(Thread("chatgpt", goal: "all done")));
        Assert.Equal("/goal all done", ThreadGoals.ToType(Thread("anthropic", goal: "all done", sent: "older")));
        Assert.Null(ThreadGoals.ToType(Thread("chatgpt", goal: "all done", sent: "all done")));
        Assert.Equal("/goal clear", ThreadGoals.ToType(Thread("chatgpt", sent: "all done")));
        Assert.Null(ThreadGoals.ToType(Thread("chatgpt")));
        // agy has no /goal (it would take it as a prompt): Reframe sends a Gemini thread back to work itself.
        Assert.Null(ThreadGoals.ToType(Thread("gemini", goal: "all done")));
    }

    [Fact]
    public void Its_opener_or_the_manager_sets_it_and_a_gemini_thread_clears_its_own()
    {
        var child = Thread("chatgpt");
        Assert.True(ThreadGoals.MaySet("opener", child, "x", managerThread: null));
        Assert.True(ThreadGoals.MaySet("manager", child, "x", managerThread: "manager"));
        Assert.False(ThreadGoals.MaySet("other", child, "x", managerThread: "manager"));
        // Claude Code's check decides when a Claude or GPT thread's goal holds; a Gemini thread clears its own.
        Assert.False(ThreadGoals.MaySet("child", child, null, managerThread: null));
        Assert.True(ThreadGoals.MaySet("child", Thread("gemini"), null, managerThread: null));
        Assert.False(ThreadGoals.MaySet("child", Thread("gemini"), "a goal of its own", managerThread: null));
    }

    [Fact]
    public void A_gemini_thread_is_told_how_to_finish()
    {
        var nudge = ThreadGoals.Nudge("all done", "Render");
        Assert.Contains("\"all done\"", nudge);
        Assert.Contains("set_goal (name \"Render\", goal \"\")", nudge);
        Assert.Contains(ThreadGoals.MaxNudges.ToString(), ThreadGoals.GaveUp("Render", "all done"));
    }

    [Fact]
    public void The_goal_is_kept_in_the_state()
    {
        var state = AppState.CreateDefault();
        var child = Thread("chatgpt", goal: "all done", sent: "all done");
        child.ClaudeSessionId = "c";
        child.Cwd = @"D:\p";
        state.Sessions["child"] = child;
        state.Sessions["other"] = new SessionRecord { Id = "other", ClaudeSessionId = "o", Cwd = @"D:\p" };

        var again = StateParser.Parse(StateJson.ToText(state)).State!;

        Assert.Equal("all done", again.Sessions["child"].Goal);
        Assert.Equal("all done", again.Sessions["child"].GoalSent);
        Assert.Null(again.Sessions["other"].Goal);
        Assert.False(StateJson.Write(again)["sessions"]!["other"]!.AsObject().ContainsKey("goal"));
    }
}
