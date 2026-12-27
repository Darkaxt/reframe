using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ViewPreferenceTests
{
    [Fact]
    public void The_sidebar_width_and_the_chat_view_survive_a_write_and_read()
    {
        var state = AppState.CreateDefault();
        state.Preferences.SidebarWidth = 342;
        state.Preferences.ChatView = true;
        var back = StateParser.Parse(StateJson.ToText(state)).State!.Preferences;
        Assert.Equal(342, StateValues.ClampSidebarWidth(back.SidebarWidth));
        Assert.True(back.ChatView);
        var fresh = StateParser.Parse(StateJson.ToText(AppState.CreateDefault())).State!.Preferences;
        Assert.Equal(StateValues.SidebarWidthNormal, StateValues.ClampSidebarWidth(fresh.SidebarWidth));
        Assert.False(fresh.ChatView);
    }

    [Fact]
    public void The_chat_views_settings_are_kept_and_only_when_changed()
    {
        var state = AppState.CreateDefault();
        Assert.True(state.Preferences is { WrapCode: true, ChatWidth: "comfortable", TaskList: true });
        Assert.DoesNotContain("chatWidth", StateJson.ToText(state));
        Assert.False(Settings.Apply(state.Preferences, new PreferencesPatch { ChatWidth = "huge" }));
        Assert.True(Settings.Apply(state.Preferences, new PreferencesPatch { WrapCode = false, ChatWidth = "full", TaskList = false }));
        var read = StateParser.Parse(StateJson.ToText(state)).State!.Preferences;
        Assert.True(read is { WrapCode: false, ChatWidth: "full", TaskList: false });
        Assert.Equal(double.PositiveInfinity, ChatWidths.Parse(read.ChatWidth).Pixels());
    }
}
