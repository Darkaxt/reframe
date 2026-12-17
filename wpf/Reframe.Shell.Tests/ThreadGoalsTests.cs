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
    public void A_thread_is_given_its_goal_with_its_clients_slash_goal_once()
    {
        Assert.Equal("/goal all done", ThreadGoals.ToType(Thread("chatgpt", goal: "all done")));
        Assert.Equal("/goal all done", ThreadGoals.ToType(Thread("anthropic", goal: "all done", sent: "older")));
        Assert.Equal("/goal all done", ThreadGoals.ToType(Thread("gemini", goal: "all done")));
        Assert.Null(ThreadGoals.ToType(Thread("chatgpt", goal: "all done", sent: "all done")));
        Assert.Null(ThreadGoals.ToType(Thread("chatgpt")));
        // Cleared: Claude Code's /goal clear; agy has none and cancels its goal when asked to.
        Assert.Equal("/goal clear", ThreadGoals.ToType(Thread("chatgpt", sent: "all done")));
        Assert.Equal(ThreadGoals.CancelGemini, ThreadGoals.ToType(Thread("gemini", sent: "all done")));
    }

    [Fact]
    public void Claude_code_takes_it_busy_or_idle_and_agy_once_idle_with_its_task()
    {
        Assert.True(ThreadGoals.CanTake(Thread("chatgpt"), "busy", firstPromptPending: false));
        Assert.True(ThreadGoals.CanTake(Thread("anthropic"), "idle", firstPromptPending: false));
        Assert.False(ThreadGoals.CanTake(Thread("chatgpt"), "waiting", firstPromptPending: false));
        Assert.True(ThreadGoals.CanTake(Thread("gemini"), "idle", firstPromptPending: false));
        Assert.False(ThreadGoals.CanTake(Thread("gemini"), "busy", firstPromptPending: false));
        Assert.False(ThreadGoals.CanTake(Thread("gemini"), "idle", firstPromptPending: true));
    }

    [Fact]
    public void Its_opener_or_the_manager_sets_it()
    {
        var child = Thread("gemini");
        Assert.True(ThreadGoals.MaySet("opener", child, managerThread: null));
        Assert.True(ThreadGoals.MaySet("manager", child, managerThread: "manager"));
        Assert.False(ThreadGoals.MaySet("other", child, managerThread: "manager"));
        // Its client's goal check decides when it holds, not the thread.
        Assert.False(ThreadGoals.MaySet("child", child, managerThread: null));
    }

    [Fact]
    public void Request_audit_may_change_an_auditor_the_owner_opened()
    {
        var owners = Thread("chatgpt", openedBy: null);
        owners.Name = "Pathweft Auditor";
        Assert.False(ThreadGoals.MaySet("manager", owners, managerThread: null));
        Assert.True(ThreadGoals.MaySetAuditor("manager", owners, managerThread: null));
        // Not another thread the owner opened, nor an auditor another thread opened.
        owners.Name = "Pathweft";
        Assert.False(ThreadGoals.MaySetAuditor("manager", owners, managerThread: null));
        var others = Thread("chatgpt", openedBy: "another manager");
        others.Name = "Pathweft Auditor";
        Assert.False(ThreadGoals.MaySetAuditor("manager", others, managerThread: null));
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
