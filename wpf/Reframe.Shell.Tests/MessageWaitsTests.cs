using System.IO;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A message that waits: its sender hears of it once, its thread's client is started anew once, and it comes back with the reason (#1120).</summary>
[Collection("theme")]
public class MessageWaitsTests : IDisposable
{
    static readonly DateTimeOffset Now = DateTimeOffset.Now;
    static readonly ClientScreen.Stand Menu = new(["Update now?"], HoldsText: false);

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

    static void Stands(ShellController shell, double minutes, ClientScreen.Stand? screen, string why = "its client shows a menu") =>
        shell.StandsElsewhere("idle", "Go on.", new NotNow(why, Screen: screen), Now.AddMinutes(minutes));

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
        Stands(shell, 0, Menu);
        Tick(shell, 0, 3);
        Assert.Contains("its client shows a menu. Reframe looks again every minute", Told(shell));
        Assert.Contains("started anew once", Told(shell));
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
        Assert.Equal(WaitMarks.Told, Assert.Single(shell.RunsFor("asks")).Marks);
        Tick(shell, 5, 30);
        Assert.Empty(shell.RunsFor("sender"));
    });

    // ---------- the sender that has ended ----------

    [Fact]
    public void ASenderThatHasEndedHearsOfItAtItsNextStart() => WpfThread.Run(() =>
    {
        var shell = Shell();
        shell.Fixture!.Statuses["sender"] = "ended";
        var failed = Send(shell, "busy");
        Send(shell, "asks");
        Tick(shell, 0, 5);
        shell.Finish(failed, false, "no window to resume its thread in");
        shell.DeliverHeld(Now);
        Assert.Empty(shell.RunsFor("sender"));
        // Also when Reframe was restarted meanwhile.
        shell.KeepPendingMessages();
        shell = Shell();
        shell.DeliverHeld(Now);
        Assert.Contains("\"Busy\" was not delivered: no window to resume its thread in", Told(shell));
        Tick(shell, 6, 9);
        Assert.Contains("\"Asks\"", shell.RunsFor("sender")[1].Text);
    });

    // ---------- the client started anew ----------

    /// <summary>A shell whose threads' clients are started anew as told.</summary>
    static (ShellController Shell, Func<int> Count) Restarts(bool? result = true)
    {
        var (shell, count) = (Shell(), 0);
        shell.StartsAnew = _ =>
        {
            count++;
            return Task.FromResult(result);
        };
        return (shell, () => count);
    }

    [Fact]
    public void AnotherScreenHasTheClientStartedAnewOnceAndIsToldAfterThat() => WpfThread.Run(() =>
    {
        var (shell, count) = Restarts();
        var run = Send(shell, "idle");
        Stands(shell, 0, Menu);
        Stands(shell, 9, Menu);
        Tick(shell, 1, 9.9);
        Assert.Equal(0, count());
        Tick(shell, 10.1);
        Assert.Equal(1, count());
        Assert.Equal(WaitMarks.Restarted | WaitMarks.Told, run.Marks);
        shell.Finish(shell.RunsFor("sender")[0], true, "delivered");
        // The same screen is back.
        Stands(shell, 12, Menu);
        Tick(shell, 13);
        Assert.Empty(shell.RunsFor("sender"));
        Tick(shell, 14.1, 30, 300);
        Assert.Equal(1, count());
        Assert.Contains("\"Idle\" needs a look: its client was started anew", Told(shell));
        // Nor after a restart of Reframe.
        shell.Finish(shell.RunsFor("sender")[0], true, "delivered");
        shell.KeepPendingMessages();
        (shell, count) = Restarts();
        shell.DeliverHeld(Now);
        Stands(shell, 0, Menu);
        Tick(shell, 1, 30, 60);
        Assert.Equal(0, count());
        Assert.Empty(shell.RunsFor("sender"));
    });

    [Fact]
    public void ANoteWithoutASenderHasItStartedAnewToo() => WpfThread.Run(() =>
    {
        var (shell, count) = Restarts();
        Send(shell, "idle", "[Reframe: a note.]", wake: false, from: "");
        Stands(shell, 0, Menu);
        Tick(shell, 11);
        Assert.Equal(1, count());
        Assert.Empty(shell.RunsFor("sender"));
    });

    [Fact]
    public void AClientThatCannotBeStartedAnewIsToldAtOnce() => WpfThread.Run(() =>
    {
        var (shell, count) = Restarts(result: false);
        Send(shell, "idle");
        Stands(shell, 0, Menu);
        Tick(shell, 11, 20, 40);
        Assert.Equal(1, count());
        Assert.Contains("could not be started anew", Told(shell));
    });

    [Fact]
    public void APromptWithTheUsersTextIsNeverStartedAnew() => WpfThread.Run(() =>
    {
        // Seen on the screen; not another screen at all.
        foreach (var screen in new[] { Menu with { HoldsText = true }, null })
        {
            var (shell, count) = Restarts();
            Send(shell, "idle");
            Stands(shell, 0, screen);
            Tick(shell, 11, 700);
            Assert.Equal(0, count());
            Assert.DoesNotContain("started anew", Told(shell));
        }
        // Known from the keys.
        var (typed, times) = Restarts();
        Send(typed, "idle");
        Stands(typed, 0, Menu);
        InputGuard.NoteUser("idle", "my draft");
        Tick(typed, 11, 700);
        Assert.Equal(0, times());
    });

    [Fact]
    public void AThreadInUseIsNotStartedAnew() => WpfThread.Run(() =>
    {
        var (shell, count) = Restarts();
        Send(shell, "idle");
        Stands(shell, 0, Menu);
        // At work, asking, with work in the background, paused.
        foreach (var status in new[] { "busy", "waiting", "background" })
        {
            shell.Fixture!.Statuses["idle"] = status;
            Tick(shell, 11);
        }
        shell.Fixture!.Statuses["idle"] = "idle";
        shell.SetPaused("idle", true, "Pause");
        Tick(shell, 11);
        Assert.Equal(0, count());
        shell.SetPaused("idle", false, "Continue");
        Tick(shell, 30);
        Assert.Equal(1, count());
    });

    [Fact]
    public void TheUserAndTheMessageHaveTenMinutesEach()
    {
        var run = new PendingRun(new ScheduledTask("w", "heartbeat", "Worker", "x", "ACTIVE", "", "t", "important", 0, 0, new Dictionary<string, object>()), Now);
        var at = new OffPrompt(Now, "its client shows a menu", Menu, Now);
        bool Due(double minutes, double? user = null) => MessageWaits.RestartDue([run], at, false, user is { } u ? Now.AddMinutes(u) : null, Now.AddMinutes(minutes));
        Assert.Equal((false, true), (Due(9), Due(10)));
        Assert.Equal((false, true), (Due(14, user: 5), Due(15, user: 5)));
        run.WaitingSince = Now.AddMinutes(20);
        Assert.Equal((false, true), (Due(29), Due(30)));
        // It is another screen since then only.
        var later = OffPrompt.After(at with { Screen = null }, new NotNow("a menu", Screen: Menu), Now.AddMinutes(25));
        Assert.Equal(Now.AddMinutes(25), later.Since);
        Assert.Equal(later.Since, OffPrompt.After(later, new NotNow("a menu", Screen: Menu), Now.AddMinutes(26)).Since);
    }

    // ---------- the thread that is ended ----------

    [Theory]
    [InlineData("", "the user ended the thread while it waited")]
    [InlineData("busy", "the thread \"Busy\" ended the thread while it waited")]
    public void AMessageWhoseThreadIsEndedComesBackWithThat(string by, string why) => WpfThread.Run(() =>
    {
        var shell = Shell();
        Send(shell, "idle").ResumedAt = Now.AddHours(-5);
        shell.EndSession("w", "idle", endedBy: by);
        Assert.Empty(shell.RunsFor("idle"));
        Assert.Contains($"\"Idle\" was not delivered: {why}.", Told(shell));
    });

    [Fact]
    public void AMessageWithoutWakeIsKeptAndItsSenderKnows() => WpfThread.Run(() =>
    {
        var shell = Shell();
        Send(shell, "idle", wake: false);
        shell.EndSession("w", "idle");
        Assert.Empty(shell.RunsFor("idle"));
        Assert.Contains("the user ended the thread \"Idle\" while your message waited. It is kept", Told(shell));
        // The next start has it (the fixture's thread runs).
        shell.DeliverHeld(Now);
        Assert.Equal("Go on.", Assert.Single(shell.RunsFor("idle")).Text);
    });
}
