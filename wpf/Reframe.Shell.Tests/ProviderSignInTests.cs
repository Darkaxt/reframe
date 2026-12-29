using System.IO;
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

    [Fact]
    public void ReadLoginHistory_waits_for_complete_line_and_handles_truncation()
    {
        var file = Path.Combine(Path.GetTempPath(), $"reframe-login-history-{Guid.NewGuid():N}.jsonl");
        try
        {
            File.WriteAllText(file, """{"display":"hi","sessionId":"s0"}""" + "\n");
            var offset = new FileInfo(file).Length;

            // Write first half of a /login line without a trailing newline: offset must not advance.
            File.AppendAllText(file, """{"display":"/login",""");
            var (first, afterFirst) = ProviderSignIn.ReadLoginHistory(file, offset);
            Assert.Empty(first);
            Assert.Equal(offset, afterFirst);

            // Finish the line with a newline: now it is detected and offset advances.
            File.AppendAllText(file, "\"sessionId\":\"s-half\"}\n");
            var (second, afterSecond) = ProviderSignIn.ReadLoginHistory(file, afterFirst);
            Assert.Equal(["s-half"], second);
            Assert.Equal(new FileInfo(file).Length, afterSecond);

            // Truncate the file and write a shorter /login line: offset resets to 0.
            File.WriteAllText(file, """{"display":"/login","sessionId":"s-trunc"}""" + "\n");
            var (third, afterThird) = ProviderSignIn.ReadLoginHistory(file, afterSecond);
            Assert.Equal(["s-trunc"], third);
            Assert.Equal(new FileInfo(file).Length, afterThird);
        }
        finally
        {
            try { File.Delete(file); } catch (IOException) { }
        }
    }

    [Fact]
    public void Claude_hold_stays_past_doubt_until_a_good_turn()
    {
        var now = DateTimeOffset.UtcNow;
        var hold = new SignInHold();
        hold.Refused(now, certain: true);

        Assert.Null(hold.ExpiresAt(now));
        var elevenMinutesLater = now + TimeSpan.FromMinutes(11);
        Assert.True(hold.Holds(elevenMinutesLater));
        Assert.True(ProviderSignIn.Simple("anthropic", hold.Holds(elevenMinutesLater) ? false : null, false, true).ShowsButton);

        hold.Over();
        Assert.False(hold.Holds(elevenMinutesLater));
        Assert.False(ProviderSignIn.Simple("anthropic", hold.Holds(elevenMinutesLater) ? false : null, false, true).ShowsButton);
    }

    [Fact]
    public void Gemini_hold_handles_signed_out_no_answer_and_signed_in()
    {
        var now = DateTimeOffset.UtcNow;
        var elevenMinutesLater = now + TimeSpan.FromMinutes(11);

        // 1. agy login --status says signed out: holds past 10 minutes until cleared.
        var confirmedOut = new SignInHold();
        confirmedOut.Refused(now);
        confirmedOut.Checked(false, now);
        Assert.Null(confirmedOut.ExpiresAt(now));
        Assert.True(confirmedOut.Holds(elevenMinutesLater));
        confirmedOut.Over();
        Assert.False(confirmedOut.Holds(elevenMinutesLater));

        // 2. agy login --status gives no answer: holds for 10 minutes, then expires.
        var noAnswer = new SignInHold();
        noAnswer.Refused(now);
        Assert.Equal(now + SignInHold.Doubt, noAnswer.ExpiresAt(now));
        Assert.True(noAnswer.Holds(now + TimeSpan.FromMinutes(9)));
        Assert.False(noAnswer.Holds(elevenMinutesLater));

        // 3. agy login --status says signed in: still holds for 10 minutes (Doubt), then expires.
        var saysIn = new SignInHold();
        saysIn.Refused(now);
        saysIn.Checked(true, now);
        Assert.Equal(now + SignInHold.Doubt, saysIn.ExpiresAt(now));
        Assert.True(saysIn.Holds(now + TimeSpan.FromMinutes(9)));
        Assert.False(saysIn.Holds(elevenMinutesLater));
        Assert.False(saysIn.Confirmed);

        // 4. Confirmed Gemini sign-out clears when an external sign-in check made after refusal says true (#975).
        var recovered = new SignInHold();
        recovered.Refused(now);
        recovered.Checked(false, now.AddSeconds(1), now);
        Assert.True(recovered.Confirmed);
        recovered.Checked(true, now.AddMinutes(1), now.AddMinutes(1));
        Assert.False(recovered.Confirmed);
        Assert.False(recovered.Holds(now.AddMinutes(1)));
    }

    [Fact]
    public void ProviderOf_defaults_existing_null_provider_to_chatgpt_and_missing_record_to_null()
    {
        Assert.Null(ProviderSignIn.ProviderOf(null));
        Assert.Equal("chatgpt", ProviderSignIn.ProviderOf(new SessionRecord { Launch = new LaunchOptions { Provider = null } }));
        Assert.Equal("chatgpt", ProviderSignIn.ProviderOf(new SessionRecord { Launch = new LaunchOptions { Provider = "chatgpt" } }));
        Assert.Equal("anthropic", ProviderSignIn.ProviderOf(new SessionRecord { Launch = new LaunchOptions { Provider = "anthropic" } }));
        Assert.Equal("gemini", ProviderSignIn.ProviderOf(new SessionRecord { Launch = new LaunchOptions { Provider = "gemini" } }));
    }

    [Fact]
    public void Hold_expiry_fires_once_and_orders_multiple_holds()
    {
        var now = DateTimeOffset.UtcNow;
        var first = new SignInHold();
        var second = new SignInHold();
        var certain = new SignInHold();

        first.Refused(now);
        second.Refused(now + TimeSpan.FromMinutes(2));
        certain.Refused(now, certain: true);

        // Certain hold gives no expiry; earliest among first and second is first's end.
        Assert.Null(SignInHold.NextExpiry(now, certain));
        var firstEnd = now + SignInHold.Doubt;
        var secondEnd = now + TimeSpan.FromMinutes(2) + SignInHold.Doubt;
        Assert.Equal(firstEnd, SignInHold.NextExpiry(now, first, second, certain));

        // At firstEnd: first expires exactly once, then NextExpiry moves on to secondEnd.
        Assert.True(first.Expire(firstEnd));
        Assert.False(first.Expire(firstEnd));
        Assert.False(second.Expire(firstEnd));
        Assert.Equal(secondEnd, SignInHold.NextExpiry(firstEnd, first, second, certain));

        // At secondEnd: second expires exactly once, then no further expiry is scheduled.
        Assert.True(second.Expire(secondEnd));
        Assert.False(second.Expire(secondEnd));
        Assert.Null(SignInHold.NextExpiry(secondEnd, first, second, certain));
        Assert.False(certain.Expire(secondEnd));
    }

    [Theory]
    [InlineData("anthropic")]
    [InlineData("gemini")]
    public void Refused_turn_shows_only_its_providers_button_and_done_clears_it(string provider) => WpfThread.Run(() =>
    {
        var now = DateTimeOffset.UtcNow;
        var hold = new SignInHold();
        hold.Refused(now);

        var ownState = ProviderSignIn.Simple(provider, hold.Holds(now) ? false : null, false, true);
        var chatGptState = ProviderSignIn.ChatGpt(ProxyState.Up, true, null, true);

        var ownButton = new SignInButton(provider);
        var chatGptButton = new SignInButton("chatgpt");
        ownButton.Update(ownState);
        chatGptButton.Update(chatGptState);

        Assert.Equal(Visibility.Visible, ownButton.Visibility);
        Assert.Equal(Visibility.Collapsed, chatGptButton.Visibility);

        // A good turn clears the hold and hides the button again.
        hold.Over();
        ownButton.Update(ProviderSignIn.Simple(provider, hold.Holds(now) ? false : null, false, true));
        Assert.Equal(Visibility.Collapsed, ownButton.Visibility);
    });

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
        var mark = new StageMark(Path.Combine(Path.GetTempPath(), "reframe-no-stage-signin.json"));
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
    });

    [Fact]
    public void Narrowest_title_bar_fits_all_three_providers_and_other_buttons() => WpfThread.Run(() =>
    {
        StatusDot.Still = true;
        const int width = 640;
        var surface = (Brush)Application.Current.FindResource("surfaceBrush");
        var borderBrush = (Brush)Application.Current.FindResource("borderBrush");

        var toolbar = new Grid { Width = width, Height = 40, Background = surface };
        toolbar.Children.Add(new Border { BorderBrush = borderBrush, BorderThickness = new Thickness(0, 0, 0, 1) });
        var right = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            HorizontalAlignment = HorizontalAlignment.Right,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 8 + 138, 1),
        };
        var buttons = new List<Button>();
        var states = new[]
        {
            new ProviderSignInState("chatgpt", SignInKind.SignedOut, true),
            new ProviderSignInState("anthropic", SignInKind.WaitingForBrowser, false),
            new ProviderSignInState("gemini", SignInKind.SignedOut, true),
        };
        foreach (var s in states)
        {
            var b = new SignInButton(s.Provider, inTitleBar: true);
            b.Update(s);
            right.Children.Add(b);
            buttons.Add(b);
        }
        foreach (var icon in new[] { "warning", "gear", "info" })
        {
            var b = new Button
            {
                Style = (Style)Application.Current.FindResource("ToolbarIcon"),
                Content = new VectorIcon { Kind = icon, Size = 14 },
                Margin = new Thickness(0, 0, 6, 0),
            };
            right.Children.Add(b);
            buttons.Add(b);
        }
        toolbar.Children.Add(right);

        using var host = new HwndSource(new HwndSourceParameters("signin-titlebar-all", width, 40) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = toolbar };
        toolbar.UpdateLayout();
        ChatPicturesTests.Save(toolbar, "signin-titlebar-all-640", width, 40);

        double prevRight = 0;
        foreach (var b in buttons)
        {
            var left = b.TranslatePoint(default, toolbar).X;
            var rightEdge = left + b.ActualWidth;
            Assert.True(left >= prevRight - 0.5, "Title bar buttons must not overlap.");
            Assert.True(rightEdge <= width - 138, "Title bar buttons must not run into window caption buttons.");
            prevRight = rightEdge;
        }
    });
}
