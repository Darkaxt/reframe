using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class SubthreadNotificationTests
{
    static AppState State()
    {
        var state = AppState.CreateDefault();
        state.Windows.Clear();
        state.Windows.Add(LayoutActions.AddTile(LayoutActions.AddTile(WindowState.Empty("w1"), "a"), "b"));
        foreach (var id in new[] { "a", "b" })
            state.Sessions[id] = new SessionRecord { Id = id, ClaudeSessionId = "claude-" + id, Cwd = @"D:\p\" + id };
        state.Sessions["b"].OpenedBy = "a";
        return state;
    }

    [Fact]
    public void A_thread_another_thread_opened_is_silent_unless_asked_for()
    {
        var state = State();
        Assert.Equal(new Notifications.Decision(true, true, null), Notifications.Decide(state, "a", "waiting", attentive: false, disabled: false));
        Assert.Equal(new Notifications.Decision(false, false, "muted"), Notifications.Decide(state, "b", "waiting", attentive: false, disabled: false));
        state.Preferences.NotifySubthreads = true;
        Assert.Equal(new Notifications.Decision(true, true, null), Notifications.Decide(state, "b", "waiting", attentive: false, disabled: false));
    }

    [Fact]
    public void The_bell_mutes_or_unmutes_a_thread_and_the_choice_is_kept()
    {
        var state = State();
        // Its own thread has no bell; a thread another opened starts muted, crossed.
        Assert.Null(Notifications.Bell(state.Preferences, state.Sessions["a"]));
        Assert.True(Notifications.Bell(state.Preferences, state.Sessions["b"]));
        // Moved to the top level it is the user's own: on, and no bell.
        state.Sessions["b"].SidebarParent = "";
        Assert.Null(Notifications.Bell(state.Preferences, state.Sessions["b"]));
        Assert.Equal(new Notifications.Decision(true, true, null), Notifications.Decide(state, "b", "waiting", attentive: false, disabled: false));
        state.Sessions["b"].SidebarParent = null;
        state.Sessions["b"].Notify = true;
        Assert.False(Notifications.Bell(state.Preferences, state.Sessions["b"]));
        Assert.Equal(new Notifications.Decision(true, true, null), Notifications.Decide(state, "b", "waiting", attentive: false, disabled: false));
        state.Sessions["a"].Notify = false;
        Assert.True(Notifications.Bell(state.Preferences, state.Sessions["a"]));
        Assert.Equal(new Notifications.Decision(false, false, "muted"), Notifications.Decide(state, "a", "waiting", attentive: false, disabled: false));
        var read = StateParser.Parse(StateJson.ToText(state)).State!;
        Assert.False(read.Sessions["a"].Notify);
        Assert.True(read.Sessions["b"].Notify);
    }

    [Fact]
    public void The_choice_survives_a_write_and_read_and_a_patch()
    {
        var state = AppState.CreateDefault();
        Assert.True(Settings.Apply(state.Preferences, new PreferencesPatch { NotifySubthreads = true }));
        Assert.True(StateParser.Parse(StateJson.ToText(state)).State!.Preferences.NotifySubthreads);
    }
}
