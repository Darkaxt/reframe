using System.IO;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A message that waits: its sender hears of it once, and it comes back when its thread is ended (#1120).</summary>
[Collection("theme")]
public class MessageWaitsTests : IDisposable
{
    static readonly DateTimeOffset Now = DateTimeOffset.Now;

    public MessageWaitsTests() => Clear();
    public void Dispose() => Clear();
    static void Clear()
    {
        Directory.CreateDirectory(ShellController.MessagesDir);
        File.Delete(Path.Combine(ShellController.MessagesDir, "held.json"));
        foreach (var id in new[] { "busy", "idle", "asks" }) InputGuard.Forget(id);
    }

    /// <summary>The thread "sender" and those it writes to: one at work, one ready, one that asks something. No host runs them: what is typed in waits in
    /// their queues.</summary>
    static ShellController Shell()
    {
        var fixture = VisualFixture.Parse("""
            { "sessions": [
              { "id": "sender", "claudeSessionId": "c1", "name": "Sender", "project": "p", "status": "waiting" },
              { "id": "busy", "claudeSessionId": "c2", "name": "Busy", "project": "p", "status": "busy" },
              { "id": "idle", "claudeSessionId": "c3", "name": "Idle", "project": "p", "status": "idle" },
              { "id": "asks", "claudeSessionId": "c4", "name": "Asks", "project": "p", "status": "waiting" } ] }
            """, @"C:\home", Now.ToUnixTimeMilliseconds());
        fixture.State.Windows.Clear();
        return new ShellController { Fixture = fixture, State = fixture.State };
    }

    static PendingRun Send(ShellController shell, string to, string text = "Go on.", bool wake = true, string from = "sender")
    {
        var run = shell.WakeRun(new HeldMessage(to, shell.State.Sessions[to].Name!, from, from == "" ? "Reframe" : "Sender", text, Now.ToUnixTimeMilliseconds()), resume: wake);
        run.WaitingSince = Now;
        return run;
    }

    static void Tick(ShellController shell, params double[] minutes)
    {
        foreach (var at in minutes) shell.TickWaiting(Now.AddMinutes(at));
    }

    static string Told(ShellController shell) => Assert.Single(shell.RunsFor("sender")).Text;

    // ---------- the sender's notice ----------

    [Fact]
    public void TwoMessagesBringOneNoticeAfterTwoMinutes() => WpfThread.Run(() =>
    {
        var shell = Shell();
        Send(shell, "asks");
        Send(shell, "asks", "And this.");
        Tick(shell, 0, 1);
        Assert.Empty(shell.RunsFor("sender"));
        Tick(shell, 2, 3, 60);
        var told = Told(shell);
        Assert.Contains("your 2 messages to \"Asks\"", told);
        Assert.Contains("the thread asks a question or for a permission", told);
        // The notice itself waits too: nobody is told of that, and no report is awaited for it.
        var notice = shell.RunsFor("sender")[0];
        Assert.Null(notice.Sender);
        Assert.Null(notice.Awaits);
        // One that came later has its own.
        Send(shell, "asks", "Last.");
        Tick(shell, 61, 64);
        Assert.Contains("your message to \"Asks\"", shell.RunsFor("sender")[1].Text);
    });

    [Fact]
    public void AThreadAtWorkBringsNoNotice() => WpfThread.Run(() =>
    {
        var shell = Shell();
        Send(shell, "busy");
        Tick(shell, 0, 3, 600);
        Assert.Empty(shell.RunsFor("sender"));
        // What holds it for less than two minutes neither.
        shell.SetPaused("busy", true, "Pause");
        Tick(shell, 601);
        shell.SetPaused("busy", false, "Continue");
        Tick(shell, 602, 604);
        Assert.Empty(shell.RunsFor("sender"));
    });

    [Fact]
    public void ThePauseTheUsersTextAndAnotherScreenAreTold() => WpfThread.Run(() =>
    {
        var shell = Shell();
        Send(shell, "busy");
        shell.SetPaused("busy", true, "Pause");
        Tick(shell, 0, 3);
        Assert.Contains("the user paused the thread. Reframe delivers once the user continues it.", Told(shell));

        shell = Shell();
        Send(shell, "idle");
        InputGuard.NoteUser("idle", "my draft");
        Tick(shell, 0, 3);
        Assert.Contains("a text that the user has not sent", Told(shell));
        InputGuard.Forget("idle");

        shell = Shell();
        Send(shell, "idle");
        shell.StandsElsewhere("idle", "Go on.", new NotNow("its client shows a menu", Screen: ["Update now?"]));
        Tick(shell, 0, 3);
        Assert.Contains($"its client shows a menu. {MessageWaits.FreeIt}", Told(shell));

        // A prompt that is not free: ending the thread would lose what stands there.
        shell = Shell();
        Send(shell, "idle");
        shell.StandsElsewhere("idle", "Go on.", new NotNow("its prompt holds a text of yours"));
        Tick(shell, 0, 3);
        Assert.Contains("a text of the user's. Reframe looks again every minute, and delivers once its prompt is free.", Told(shell));
        Assert.DoesNotContain("close_thread", Told(shell));
    });

    [Fact]
    public void ALimitIsToldWithItsReset()
    {
        var run = new PendingRun(new ScheduledTask("w", "heartbeat", "Worker", "x", "ACTIVE", "", "t", "important", 0, 0, new Dictionary<string, object>()), Now) { Wake = "x", AskerId = "s" };
        var text = MessageWaits.Notice([run], new("its provider's usage limit is reached until Thu 05:49", "Reframe delivers after that."), Now);
        Assert.Contains("until Thu 05:49. Reframe delivers after that.", text);
        Assert.StartsWith("[Reframe: ", text);
        Assert.Contains("You need not answer", text);
    }

    [Fact]
    public void ARestartOfReframeDoesNotRepeatTheNotice() => WpfThread.Run(() =>
    {
        var shell = Shell();
        Send(shell, "asks");
        Tick(shell, 0, 2);
        shell.Finish(shell.RunsFor("sender")[0], true, "delivered");
        shell.KeepPendingMessages();
        shell = Shell();
        shell.DeliverHeld(Now);
        Assert.True(Assert.Single(shell.RunsFor("asks")).Told);
        Tick(shell, 5, 30);
        Assert.Empty(shell.RunsFor("sender"));
    });

    [Fact]
    public void ASenderThatHasEndedIsToldOnceItRunsAgain() => WpfThread.Run(() =>
    {
        var shell = Shell();
        shell.Fixture!.Statuses["sender"] = "ended";
        Send(shell, "asks");
        Tick(shell, 0, 5);
        Assert.Empty(shell.RunsFor("sender"));
        shell.Fixture!.Statuses["sender"] = "waiting";
        Tick(shell, 6);
        Assert.Contains("your message to \"Asks\"", Told(shell));
    });

    // ---------- the thread that is ended ----------

    [Theory]
    [InlineData("", true, "the user ended the thread while it waited")]
    [InlineData("", false, "the user ended the thread while it waited")]
    [InlineData("busy", true, "the thread \"Busy\" ended the thread while it waited")]
    [InlineData("sender", true, "you ended the thread while it waited")]
    public void AMessageWhoseThreadIsEndedComesBackWithThat(string by, bool wake, string why) => WpfThread.Run(() =>
    {
        var shell = Shell();
        Send(shell, "idle", wake: wake);
        shell.EndSession("w", "idle", endedBy: by);
        Assert.Empty(shell.RunsFor("idle"));
        Assert.Contains($"\"Idle\" was not delivered: {why}.", Told(shell));
        // Nothing is left for the thread's next start.
        shell.DeliverHeld(Now);
        Assert.Empty(shell.RunsFor("idle"));
    });

    [Fact]
    public void WithItsSenderEndedTooItIsKeptForTheNextStart() => WpfThread.Run(() =>
    {
        var shell = Shell();
        Send(shell, "idle");
        shell.Fixture!.Statuses["sender"] = "ended";
        shell.EndSession("w", "idle");
        // It does not start the thread that was just ended.
        shell.Fixture!.Statuses["idle"] = "ended";
        shell.DeliverHeld(Now);
        Assert.Empty(shell.RunsFor("idle"));
        shell.Fixture!.Statuses["idle"] = "idle";
        shell.DeliverHeld(Now);
        Assert.Equal("Go on.", Assert.Single(shell.RunsFor("idle")).Text);
    });

    /// <summary>The close came while the message was being typed in (#1136). The fixture's thread runs all the time: as if it was opened again at once.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void ACloseDuringTheTypingIsNotForgotten(bool restarted) => WpfThread.Run(() =>
    {
        var shell = Shell();
        var run = Send(shell, "idle");
        run.Busy = true;
        shell.EndSession("w", "idle");
        Assert.Same(run, Assert.Single(shell.RunsFor("idle")));
        Assert.Empty(shell.RunsFor("sender"));
        if (restarted)
        {
            shell.KeepPendingMessages();
            shell = Shell();
            shell.DeliverHeld(Now);
        }
        else Assert.True(shell.CameBack(run));
        Assert.Empty(shell.RunsFor("idle"));
        Assert.Contains("the user ended the thread while it waited", Told(shell));
    });
}
