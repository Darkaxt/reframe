using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Media;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ProviderSignInTests
{
    [Fact]
    public void ChatGpt_state_transitions_and_texts()
    {
        var unknown = ProviderSignIn.ChatGpt(ProxyState.Unknown, null, null, true);
        Assert.Equal(SignInKind.Unknown, unknown.Kind);
        Assert.False(unknown.ShowsButton);

        var notChecked = ProviderSignIn.ChatGpt(ProxyState.Up, null, null, true);
        Assert.Equal(SignInKind.Unknown, notChecked.Kind);
        Assert.False(notChecked.ShowsButton);

        var fine = ProviderSignIn.ChatGpt(ProxyState.Up, true, null, true);
        Assert.Equal(SignInKind.Fine, fine.Kind);
        Assert.False(fine.ShowsButton);

        var signedOut = ProviderSignIn.ChatGpt(ProxyState.Up, false, null, true);
        Assert.Equal(SignInKind.SignedOut, signedOut.Kind);
        Assert.True(signedOut.ShowsButton);
        Assert.True(signedOut.CanClick);
        Assert.Equal("!", signedOut.BadgeMark);
        Assert.Equal("ChatGPT signed out: its threads get no answers. Click to sign in", signedOut.Tooltip);

        var waiting = ProviderSignIn.ChatGpt(ProxyState.Up, false, "Signing in…", true);
        Assert.Equal(SignInKind.WaitingForBrowser, waiting.Kind);
        Assert.True(waiting.ShowsButton);
        Assert.False(waiting.CanClick);
        Assert.Equal("…", waiting.BadgeMark);

        var heldWhileProxySaysIn = ProviderSignIn.ChatGpt(ProxyState.Up, true, null, true, signInHeld: true);
        Assert.Equal(SignInKind.SignedOut, heldWhileProxySaysIn.Kind);
        Assert.True(heldWhileProxySaysIn.ShowsButton);
        Assert.True(heldWhileProxySaysIn.CanClick);

        var offline = ProviderSignIn.ChatGpt(ProxyState.Down, null, null, true);
        Assert.Equal(SignInKind.ProxyOffline, offline.Kind);
        Assert.True(offline.ShowsButton);
        Assert.True(offline.CanClick);
        Assert.Equal("!", offline.BadgeMark);
    }

    [Theory]
    [InlineData(0, """{"loggedIn":true}""", true)]
    [InlineData(0, """{"loggedIn":false}""", false)]
    [InlineData(1, """{"loggedIn":false}""", false)]
    [InlineData(1, "not json", null)]
    [InlineData(1, "", null)]
    public void Reads_claude_auth_status(int exit, string output, bool? expected) =>
        Assert.Equal(expected, ProviderSignIn.ReadClaudeAuthStatus(exit, output));

    [Theory]
    [InlineData(0, "Signed in as user@example.com", true)]
    [InlineData(1, "Not signed in", false)]
    [InlineData(2, "error", null)]
    public void Reads_agy_login_status(int exit, string output, bool? expected) =>
        Assert.Equal(expected, ProviderSignIn.ReadAgyLoginStatus(exit, output));

    [Fact]
    public void Detects_login_commands_in_history_lines()
    {
        var lines = new[]
        {
            """{"display":"hello","sessionId":"s1"}""",
            """{"display":"/login","sessionId":"s2"}""",
            """{"display":"  /LOGIN  ","sessionId":"s3"}""",
            """{"display":"/login --sso","sessionId":"s4"}""",
            """{"display":"/logout","sessionId":"s5"}""",
            "not json",
        };
        Assert.Equal(["s2", "s3", "s4"], ProviderSignIn.LoginSessionsInHistoryLines(lines));
    }

    [Theory]
    [InlineData(SignInKind.SignedOut, 640)]
    [InlineData(SignInKind.WaitingForBrowser, 640)]
    [InlineData(SignInKind.ProxyOffline, 640)]
    [InlineData(SignInKind.Fine, 640)]
    public void Title_bar_and_header_states_and_pictures(SignInKind kind, int width) => WpfThread.Run(() =>
    {
        StatusDot.Still = true;
        var state = new ProviderSignInState("chatgpt", kind, Controllable: kind != SignInKind.WaitingForBrowser);
        var surface = (Brush)Application.Current.FindResource("surfaceBrush");
        var borderBrush = (Brush)Application.Current.FindResource("borderBrush");

        // 1. Title bar at narrowest window width (640px) with many buttons.
        var toolbar = new Grid { Width = width, Height = 40, Background = surface };
        toolbar.Children.Add(new Border { BorderBrush = borderBrush, BorderThickness = new Thickness(0, 0, 0, 1) });
        var right = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            HorizontalAlignment = HorizontalAlignment.Right,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 8 + 138, 1),
        };
        var titleSignIn = new SignInButton("chatgpt", inTitleBar: true);
        titleSignIn.Update(state);
        right.Children.Add(titleSignIn);
        foreach (var icon in new[] { "warning", "gear", "info" })
            right.Children.Add(new Button
            {
                Style = (Style)Application.Current.FindResource("ToolbarIcon"),
                Content = new VectorIcon { Kind = icon, Size = 14 },
                Margin = new Thickness(0, 0, 6, 0),
            });
        toolbar.Children.Add(right);

        using (var host = new HwndSource(new HwndSourceParameters("signin-titlebar", width, 40) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = toolbar })
        {
            toolbar.UpdateLayout();
            ChatPicturesTests.Save(toolbar, $"signin-titlebar-{kind}-{width}", width, 40);
            Assert.Equal(state.ShowsButton ? Visibility.Visible : Visibility.Collapsed, titleSignIn.Visibility);
            Assert.Equal(state.CanClick, titleSignIn.IsEnabled);
            if (state.ShowsButton)
            {
                Assert.Equal(state.Tooltip, titleSignIn.ToolTip);
                Assert.Equal(state.AccessibleName, AutomationProperties.GetName(titleSignIn));
            }
        }

        // 2. ChatGPT tile header at 400px with many buttons.
        var mark = new StageMark(System.IO.Path.Combine(System.IO.Path.GetTempPath(), "reframe-no-stage-signin.json"));
        var header = new TileHeader("chatgpt", "ChatGPT thread with a long name", "idle", mark) { Background = surface };
        for (var i = 0; i < 3; i++)
            header.AddButton(new Button { Style = (Style)Application.Current.FindResource("IconButton") });
        var headerSignIn = new SignInButton("chatgpt");
        headerSignIn.Update(state);
        header.AddButton(headerSignIn);
        header.AddButton(new Button { Content = "Chat", Width = 34 });

        using (var host = new HwndSource(new HwndSourceParameters("signin-header", 400, 30) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = header })
        {
            header.UpdateLayout();
            ChatPicturesTests.Save(header, $"signin-header-{kind}-400", 400, 30);
            Assert.Equal(state.ShowsButton ? Visibility.Visible : Visibility.Collapsed, headerSignIn.Visibility);
        }

        // 3. Claude thread header does not show ChatGPT's sign-in button.
        var claudeButton = new SignInButton("anthropic");
        claudeButton.Update(ProviderSignIn.Simple("anthropic", true, false, true));
        Assert.Equal(Visibility.Collapsed, claudeButton.Visibility);
    });
}
