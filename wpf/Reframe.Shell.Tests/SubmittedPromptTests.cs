using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class SubmittedPromptTests
{
    static readonly DateTimeOffset Now = new(2026, 12, 29, 3, 0, 0, TimeSpan.Zero);

    [Theory]
    [InlineData("go on with the tests", true)]
    [InlineData("/compact", true)]
    [InlineData(null, true)]                            // the client does not tell
    [InlineData("The job [Reframe: a scheduled job of the thread s1] failed", true)]
    [InlineData(OrphanCronJobs.TagStart + "s1]\nCheck the build", false)]
    [InlineData("  " + OrphanCronJobs.TagStart + "s1]\nCheck the build", false)]
    [InlineData("The following one-shot scheduled tasks were missed while Claude was not running", false)]
    [InlineData("[Reframe scheduled task: daily]\nLook", false)]
    [InlineData("[message from the Reframe thread \"A\"; it needs no answer]\nhello", false)]
    [InlineData("<task-notification>\n<task-id>b1</task-id>", false)]
    [InlineData("<<autonomous-loop-dynamic>>", false)]
    public void A_scheduled_job_or_a_message_of_Reframes_is_not_the_users_prompt(string? prompt, bool users) =>
        Assert.Equal(users, SubmittedPrompt.IsUsers(prompt, null, Now));

    [Fact]
    public void A_wake_up_is_not_the_users_prompt()
    {
        var wake = new Wakeup(Now.AddMinutes(20), "look again", "check the run ");
        Assert.True(SubmittedPrompt.IsUsers("go on", wake, Now));
        Assert.False(SubmittedPrompt.IsUsers("check the run", wake, Now));
        // Due: whatever text the client gives it.
        Assert.False(SubmittedPrompt.IsUsers("something else", wake, wake.At.AddSeconds(-1)));
        Assert.False(SubmittedPrompt.IsUsers("something else", wake, wake.At.AddSeconds(2)));
    }

    [Fact]
    public void Pasted_content_wrapper_is_unwrapped_before_deciding()
    {
        var wake = new Wakeup(Now.AddMinutes(20), "look again", "check the run ");
        var wrappedReframe = "<pasted_content id=\"d8d8\">\n[message from the Reframe thread \"A\"; it needs no answer]\nhello\n</pasted_content id=\"d8d8\">";
        var wrappedWake = "<pasted_content id=\"a1b2\">\ncheck the run\n</pasted_content id=\"a1b2\">";
        var wrappedUser = "<pasted_content id=\"c3d4\">\ngo on with the tests\n</pasted_content id=\"c3d4\">";
        Assert.False(SubmittedPrompt.IsUsers(wrappedReframe, null, Now));
        Assert.False(SubmittedPrompt.IsUsers(wrappedWake, wake, Now));
        Assert.True(SubmittedPrompt.IsUsers(wrappedUser, wake, Now));
    }
}
