using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>#949: a turn that ended in an API error.</summary>
public class TurnFailureTests
{
    static readonly DateTimeOffset Now = new(2026, 12, 29, 18, 0, 0, TimeSpan.Zero);

    static SessionStatus Status(string error) => SessionStatus.From(JsonNode.Parse($$"""{"sessionId":"s","status":"idle","notify":"done","turnError":{{error}}}""")!);

    [Fact]
    public void The_hosts_status_has_the_error_and_a_host_from_before_has_none()
    {
        var error = Status("""{"text":"API Error: Not authenticated","signIn":true,"at":5}""").Error;
        Assert.Equal(new TurnFailure("API Error: Not authenticated", true, 5), error);
        Assert.Equal("Stopped on an error: API Error: Not authenticated", error!.Line);
        Assert.Null(SessionStatus.From(JsonNode.Parse("""{"sessionId":"s","status":"idle"}""")!).Error);
    }

    [Fact]
    public void Addresses_and_keys_are_not_passed_on()
    {
        var text = Status("""{"text":"400 someone@example.com used sk-0123456789abcdef0123456789abcdef01 in us-east","at":5}""").Error!.Text;
        Assert.Equal("400 …@… used … in us-east", text);
    }

    [Fact]
    public void Who_waits_is_told_the_error_and_what_to_do()
    {
        var lost = new TurnFailure("API Error: Not authenticated", true, 5);
        var told = lost.Report("auditor", "you opened", null, "last words");
        Assert.Contains("\"auditor\" you opened stopped on an error", told);
        Assert.Contains("API Error: Not authenticated", told);
        Assert.Contains("The owner has to sign in to ChatGPT", told);
        Assert.Contains("top right of Reframe", told);
        Assert.EndsWith("last words", told);
        Assert.Contains("sign in to Claude", lost.Answer("auditor", "anthropic"));
        var server = new TurnFailure("API Error: 500", false, 5).Report("w", "listed under you", "anthropic", null);
        Assert.Contains("Tell it to go on with message_thread", server);
        Assert.DoesNotContain("sign in", server);
    }

    [Fact]
    public void The_toast_says_the_error_instead_of_done() =>
        Assert.Equal(("w stopped on an error", "API Error: 500"), Notifications.ToastText("done", "w", "API Error: 500"));

    [Fact]
    public void A_lost_sign_in_holds_until_a_check_says_signed_in()
    {
        var hold = new SignInHold();
        Assert.False(hold.Holds(Now));
        hold.Refused(Now);
        hold.Checked(false, Now.AddSeconds(1));
        Assert.True(hold.Holds(Now.AddDays(1)));
        hold.Checked(true, Now.AddDays(1));
        Assert.False(hold.Holds(Now.AddDays(1)));
        // The check alone tells of it as well.
        hold.Checked(false, Now);
        Assert.True(hold.Holds(Now));
    }

    [Fact]
    public void A_check_that_never_said_signed_out_is_not_believed_at_once()
    {
        var hold = new SignInHold();
        hold.Refused(Now);
        hold.Checked(true, Now.AddSeconds(1));
        Assert.True(hold.Holds(Now.AddSeconds(2)));
        Assert.False(hold.Holds(Now + SignInHold.Doubt));
        hold.Refused(Now);
        hold.Over();
        Assert.False(hold.Holds(Now.AddSeconds(2)));
    }

    [Theory]
    [InlineData("chatgpt")]
    [InlineData("anthropic")]
    [InlineData("gemini")]
    public void Only_a_main_turn_begun_after_refusal_ends_the_hold_not_background_or_earlier_turns(string provider)
    {
        var hold = new SignInHold();
        var s1Idle = new SessionStatus("s1", 1, "idle", null, null, null, null);
        var s2Busy = new SessionStatus("s2", 1, "busy", null, null, null, null);
        var s2Bg = new SessionStatus("s2", 1, "background", null, null, null, null);
        var s2Done = new SessionStatus("s2", 1, "idle", null, null, null, "done");
        var s2Interrupted = new SessionStatus("s2", 1, "idle", null, null, null, null);

        // Thread s2 starts a turn BEFORE thread s1 is refused.
        Assert.False(hold.ObserveSession("s2", null, s2Busy));
        hold.Refused(Now, certain: provider == "anthropic");
        if (provider != "anthropic") hold.Checked(false, Now.AddSeconds(1), Now);
        Assert.True(hold.Holds(Now.AddSeconds(2)));

        // s2 finishes its earlier main turn: must NOT end the hold.
        Assert.False(hold.ObserveSession("s2", s2Busy, s2Done));
        Assert.True(hold.Holds(Now.AddSeconds(3)));

        // A background shell finishing on s2 (background -> idle with notify=done): must NOT end the hold.
        Assert.False(hold.ObserveSession("s2", s2Bg, s2Done));
        Assert.True(hold.Holds(Now.AddSeconds(4)));

        // A check started BEFORE the refusal returning true after the refusal: must NOT end the hold.
        hold.Checked(true, Now.AddSeconds(5), startedAt: Now.AddSeconds(-1));
        Assert.True(hold.Holds(Now.AddSeconds(5)));

        // s2 starts a NEW main turn after the refusal, then is interrupted (no notify=done): must NOT end the hold.
        Assert.False(hold.ObserveSession("s2", s1Idle, s2Busy));
        Assert.False(hold.ObserveSession("s2", s2Busy, s2Interrupted));
        Assert.True(hold.Holds(Now.AddSeconds(6)));

        // s2 starts a NEW main turn after the refusal and finishes cleanly: ENDS the hold.
        Assert.False(hold.ObserveSession("s2", s1Idle, s2Busy));
        Assert.True(hold.ObserveSession("s2", s2Busy, s2Done));
        Assert.False(hold.Holds(Now.AddSeconds(7)));
    }

    [Theory]
    [InlineData("chatgpt")]
    [InlineData("anthropic")]
    [InlineData("gemini")]
    public void Periodic_check_finding_sign_out_invalidates_already_running_turns_once(string provider)
    {
        _ = provider;
        var hold = new SignInHold();
        var aIdle = new SessionStatus("a", 1, "idle", null, null, null, null);
        var aBusy = new SessionStatus("a", 1, "busy", null, null, null, null);
        var aDone = new SessionStatus("a", 1, "idle", null, null, null, "done");

        // Thread A is already busy while signed in, then a periodic check first reports signed out.
        Assert.False(hold.ObserveSession("a", aIdle, aBusy));
        hold.Checked(false, Now);
        Assert.True(hold.Holds(Now.AddSeconds(1)));

        // Thread A's pre-existing turn ends cleanly: must NOT end the hold.
        Assert.False(hold.ObserveSession("a", aBusy, aDone));
        Assert.True(hold.Holds(Now.AddSeconds(2)));

        // Next turn starts AFTER the sign-out; a repeated signed-out check while it runs must NOT invalidate it.
        Assert.False(hold.ObserveSession("a", aIdle, aBusy));
        hold.Checked(false, Now.AddSeconds(3));
        Assert.True(hold.ObserveSession("a", aBusy, aDone));
        Assert.False(hold.Holds(Now.AddSeconds(4)));

        // A busy turn seen only in a startup list snapshot after a loss does NOT clear the hold either.
        hold.Refused(Now.AddSeconds(5));
        Assert.False(hold.ObserveSession("b", null, new SessionStatus("b", 1, "busy", null, null, null, null), fromList: true));
        Assert.False(hold.ObserveSession("b", new SessionStatus("b", 1, "busy", null, null, null, null), new SessionStatus("b", 1, "idle", null, null, null, "done")));
        Assert.True(hold.Holds(Now.AddSeconds(6)));
    }

    [Fact]
    public void Cancelled_timed_out_or_unconfirmed_login_keeps_the_hold()
    {
        var hold = new SignInHold();
        hold.Refused(Now);
        // Doubt hold: proxy check still says true, user cancels login (exit 1) or times out (null).
        Assert.False(hold.LoginFinished(1, true, Now.AddSeconds(5), Now.AddSeconds(4)));
        Assert.True(hold.Holds(Now.AddSeconds(5)));
        Assert.False(hold.LoginFinished(null, true, Now.AddSeconds(6), Now.AddSeconds(5)));
        Assert.True(hold.Holds(Now.AddSeconds(6)));
        // Exit 0, but fresh check failed (null): must NOT end the hold from cached state.
        Assert.False(hold.LoginFinished(0, null, Now.AddSeconds(7), Now.AddSeconds(6)));
        Assert.True(hold.Holds(Now.AddSeconds(7)));
        // Exit 0, but check started before the refusal: must NOT end the hold.
        Assert.False(hold.LoginFinished(0, true, Now.AddSeconds(8), Now.AddSeconds(-1)));
        Assert.True(hold.Holds(Now.AddSeconds(8)));
        // Exit 0, fresh check says false: confirms signed out.
        Assert.False(hold.LoginFinished(0, false, Now.AddSeconds(9), Now.AddSeconds(8)));
        Assert.True(hold.Confirmed);
        // Exit 0, fresh check made after refusal says true: ends the hold.
        Assert.True(hold.LoginFinished(0, true, Now.AddSeconds(10), Now.AddSeconds(9)));
        Assert.False(hold.Holds(Now.AddSeconds(10)));
    }

    [Fact]
    public void Sign_in_failures_always_send_one_sign_in_notice_regardless_of_order_and_never_retry_gemini()
    {
        var notices = new TurnFailureNotices();
        var recorded = new TurnFailure("API Error: Not authenticated", true, 100);

        // 1. Opened-thread watcher runs at 5s BEFORE TurnFailure is recorded, then PassLastTurn runs at 20s.
        var first = notices.Claim("c1", "opener", null, "API Error: Not authenticated", "worker", "you opened", "chatgpt", true, null,
            () => OpenedThreadCheck.Report("worker", "gpt-6.2", "API Error: Not authenticated"));
        Assert.NotNull(first);
        Assert.Contains("sign in to ChatGPT", first);
        Assert.DoesNotContain("Close the thread", first);
        Assert.Null(notices.Claim("c1", "opener", recorded, recorded.Text, "worker", "you opened", "chatgpt", true, "last",
            () => recorded.Report("worker", "you opened", "chatgpt", "last")));

        // 2. Gemini sign-in error: never retried, produces Gemini sign-in instruction once.
        var gemini = new GeminiTurnErrors();
        Assert.Equal(GeminiTurnErrors.Action.SignIn, gemini.Stopped("g1", "UNAUTHENTICATED: not authenticated", Now));
        var gRecorded = new TurnFailure("UNAUTHENTICATED: not authenticated", true, 200);
        var gFirst = notices.Claim("g1", "opener", gRecorded, gRecorded.Text, "gem", "you opened", "gemini", true, null,
            () => GeminiTurnErrors.Report("gem", gRecorded.Text));
        Assert.NotNull(gFirst);
        Assert.Contains("sign in to Gemini", gFirst);
        Assert.DoesNotContain("stopped twice in a row", gFirst);
        Assert.Null(notices.Claim("g1", "opener", gRecorded, gRecorded.Text, "gem", "you opened", "gemini", true, null,
            () => gRecorded.Report("gem", "you opened", "gemini", null)));
    }
}
