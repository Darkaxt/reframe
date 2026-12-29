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
}
