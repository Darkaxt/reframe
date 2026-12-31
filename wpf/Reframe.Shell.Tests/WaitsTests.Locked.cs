using System.IO;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>The kept messages' file can be read and not replaced (#1115), from the start on or from the middle of a session: the same as one that cannot
/// be read.</summary>
public partial class WaitsTests
{
    /// <summary>A start with the file locked, or a lock that begins after it.</summary>
    static (ShellController Shell, FileStream Lock) StartedLocked(bool later, Action<ShellController>? before = null)
    {
        var locked = later ? null : HoldMessages(FileShare.Read);
        var shell = Shell();
        before?.Invoke(shell);
        Assert.Equal(later, shell.ReadyToGive());
        return (shell, locked ?? HoldMessages(FileShare.Read));
    }

    [Theory]
    [InlineData(false, false)]
    [InlineData(false, true)]
    [InlineData(true, false)]
    [InlineData(true, true)]
    public void WhatIsKeptInALockIsOnDiskAtOnceAndGivenOnceAfterIt(bool later, bool stopped) => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60), Message("old, no wake", 50, "b", wake: false)]);
        var (shell, locked) = StartedLocked(later);
        using (locked)
        {
            Tick(shell);
            shell.Hold(Message("new, no wake", 4, "b", wake: false));
            Assert.Contains("new, no wake", InOtherFile());
            var wake = shell.WakeRun(Message("new", 3), resume: true);
            Tick(shell);
            shell.AdvanceWaiting();
            Assert.Null(wake.WaitedFor);
            Assert.Equal(["new"], Texts(shell, "a2"));
            // The thread of a scheduled run that has ended is asked for this just before it is deleted.
            (shell.State.Sessions["b"].RunOf, shell.State.Sessions["b"].RunAt) = ("t", 1);
            Assert.Equal("something may be kept for it", shell.RunThreadStays("b"));
            if (stopped) shell.KeepPendingMessages();
            Assert.Equal(["old", "old, no wake"], InFile());
        }
        if (stopped) shell = Started();
        shell.Fixture!.Statuses["b"] = "waiting";
        Tick(shell);
        Tick(shell);
        Assert.Equal(["old", "new"], Texts(shell, "a2"));
        Assert.Equal(["old, no wake", "new, no wake"], Texts(shell, "b"));
        Assert.Empty(InFile());
        Assert.Empty(OtherFiles());
    });

    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void ASecondPauseInALockSurvivesARestart(bool later) => WpfThread.Run(() =>
    {
        static void Pause(ShellController shell) => shell.State.Sessions["a"].PausedAt = 1;
        HeldMessages.Save(HeldFile, [Message("Continue.", 90, "a") with { Continues = true }]);
        var (shell, locked) = StartedLocked(later, Pause);
        using (locked)
        {
            shell.SetPaused("a", true, "Pause");
            shell.KeepPendingMessages();
        }
        shell = Shell();
        Pause(shell);
        Tick(shell);
        Assert.NotNull(shell.State.Sessions["a"].PausedAt);
        Assert.Empty(shell.RunsFor("a"));
        Assert.Empty(InFile());
        Assert.Empty(OtherFiles());
    });

    /// <summary>A note of Reframe's own that is typed in directly, with its thread at a free prompt.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void ADirectNoteDoesNotPassWhatIsKept(bool later) => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60, "c")]);
        Connected((host, connection) =>
        {
            var (shell, locked) = StartedLocked(later);
            using (locked)
            {
                Assert.Equal(later, shell.TickGiving(Now));
                shell.Connection = connection;
                var note = shell.TypeIntoAsync("c", "a note");
                // At once, without a look at the thread.
                Assert.True(note.IsCompletedSuccessfully && note.Result);
                Assert.Empty(host.Requests);
                Assert.Equal(["a note"], Texts(shell, "c"));
                shell.Connection = null;
            }
            Tick(shell);
            Assert.Equal(["old", "a note"], Texts(shell, "c"));
        });
    });

    /// <summary>With a host that notes what it is asked.</summary>
    static void Connected(Action<FakeHost, HostConnection> test)
    {
        var host = new FakeHost(session: false);
        var connection = Task.Run(() => HostConnection.ConnectAsync(host.PipeName, FakeHost.Token)).GetAwaiter().GetResult();
        try
        {
            test(host, connection);
        }
        finally
        {
            Task.Run(async () =>
            {
                await connection.DisposeAsync();
                await host.DisposeAsync();
            }).GetAwaiter().GetResult();
        }
    }

    /// <summary>What ends a Gemini thread's goal is a plain message, which its queue has once its prompt is not free (#1157).</summary>
    [Fact]
    public void TheEndOfAGoalWaitsOnceInTheQueue() => WpfThread.Run(() => Connected((host, connection) =>
    {
        var shell = Started();
        var record = shell.State.Sessions["c"];
        record.Launch.Provider = "gemini";
        record.GoalSent = "Finish it";
        shell.Connection = connection;
        // The user has written something there and not sent it.
        InputGuard.Restore("c");
        try
        {
            for (var n = 0; n < 3; n++) shell.SyncGoals();
        }
        finally
        {
            InputGuard.Forget("c");
            shell.Connection = null;
        }
        Assert.Equal([ThreadGoals.CancelGemini], Texts(shell, "c"));
        Assert.Null(record.GoalSent);
        Assert.Empty(host.Requests);
    }));

    /// <summary>A new Gemini thread, opened with a first prompt, in its starting turn.</summary>
    static SessionRecord Opened(ShellController shell)
    {
        var record = shell.State.Sessions["c"];
        record.Launch.Provider = "gemini";
        record.Launch.InitialPrompt = "The task";
        record.CreatedAt = Now.AddMinutes(-20).ToUnixTimeMilliseconds();
        shell.firstPrompts["c"] = new FirstBrief("The task") { Started = true };
        shell.Fixture!.Statuses["c"] = "busy";
        shell.FirstPromptStatusChanged("c");
        return record;
    }

    static void StartingTurnEnds(ShellController shell)
    {
        shell.Fixture!.Statuses["c"] = "idle";
        shell.FirstPromptStatusChanged("c");
    }

    [Theory]
    [InlineData(FileShare.None, false)]
    [InlineData(FileShare.None, true)]
    [InlineData(FileShare.Read, false)]
    [InlineData(FileShare.Read, true)]
    public void AFirstPromptIsGivenBeforeWhatWasSentLater(FileShare share, bool stopped) => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60)]);
        ShellController shell;
        SessionRecord record;
        using (HoldMessages(share))
        {
            shell = Started();
            record = Opened(shell);
            shell.WakeRun(Message("later", 5, "c"), resume: true);
            StartingTurnEnds(shell);
            Tick(shell);
            Assert.Equal(["later"], Texts(shell, "c"));
            Assert.Equal("The task", record.Launch.InitialPrompt);
            if (stopped) shell.KeepPendingMessages();
        }
        if (stopped) shell = Started();
        Tick(shell);
        Assert.Null(record.Launch.InitialPrompt);
        Assert.Empty(shell.firstPrompts);
        Assert.Equal(["The task", "later"], Texts(shell, "c"));
        Assert.Empty(InFile());
    });

    /// <summary>Without a lock: its thread was paused in its starting turn, or cannot take it now.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void AFirstPromptThatHasToWaitGoesInTheQueueBeforeWhatWasSentLater(bool paused) => WpfThread.Run(() =>
    {
        var shell = Started();
        var record = Opened(shell);
        if (paused) record.PausedAt = 1;
        shell.WakeRun(Message("later", 5, "c"), resume: true);
        StartingTurnEnds(shell);
        Assert.Null(record.Launch.InitialPrompt);
        Assert.Equal(["The task", "later"], Texts(shell, "c"));
    });

    /// <summary>Its tile is closed while its first prompt waits; no status tells of that (#1152).</summary>
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void AFirstPromptOfAThreadThatIsClosedIsKeptForItsNextStart(bool inLock) => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60)]);
        ShellController shell;
        using (inLock ? HoldMessages() : null)
        {
            shell = Started();
            var record = Opened(shell);
            shell.WakeRun(Message("later", 5, "c"), resume: true);
            if (inLock) StartingTurnEnds(shell);
            else shell.firstPrompts["c"].Due = true;
            shell.EndSession("w", "c");
            // At once: a resume has an entry of its own there.
            Assert.Empty(shell.firstPrompts);
            Assert.Null(record.Launch.InitialPrompt);
            Assert.Contains("The task", inLock ? InOtherFile() : InFile());
        }
        // The fixture has it running still, as after the resume by the later message.
        Tick(shell);
        Tick(shell);
        Assert.Equal(["The task", "later"], Texts(shell, "c"));
        Assert.Empty(InFile());
        Assert.Empty(OtherFiles());
    });

    /// <summary>The user's own message does not wait for the kept ones (#1158).</summary>
    [Fact]
    public void TheChatTakesAMessageWhileAFirstPromptWaitsInALock() => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60)]);
        using var locked = HoldMessages();
        var shell = Started();
        Opened(shell);
        Assert.Contains("still starting", shell.TakesNoMessage("c"));
        StartingTurnEnds(shell);
        Assert.Null(shell.TakesNoMessage("c"));
        // Its other checks stay.
        shell.Fixture!.Statuses["c"] = "waiting";
        Assert.Contains("asks something", shell.TakesNoMessage("c"));
        shell.Fixture.Statuses["c"] = "idle";
        shell.firstPrompts["c"].Giving = true;
        Assert.Contains("still starting", shell.TakesNoMessage("c"));
    });

    [Fact]
    public void AFirstPromptThatNoFileTookStaysWithItsThread() => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60)]);
        using var locked = HoldMessages();
        var shell = Started();
        shell.Hold(Message("kept", 3));
        using var other = new FileStream(Assert.Single(OtherFiles()), FileMode.Open, FileAccess.Read, FileShare.Read);
        var record = Opened(shell);
        StartingTurnEnds(shell);
        var log = Logged(shell.KeepPendingMessages);
        Assert.Contains(log, line => line.Contains("1 not kept"));
        Assert.DoesNotContain(log, line => line.Contains("first prompt"));
        Assert.Equal("The task", record.Launch.InitialPrompt);
    });

    [Fact]
    public void TheUserIsToldOnceOfALongLock() => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60, "b", wake: false)]);
        var shell = Shell();
        int Told(TimeSpan after) => Logged(() => shell.TickGiving(DateTimeOffset.Now + after)).Count(line => line.Contains("the user is told") && line.Contains("held.json"));
        var (soon, late) = (TimeSpan.Zero, ShellController.TellLockedAfter + TimeSpan.FromMinutes(1));
        using (HoldMessages())
        {
            Assert.Equal(0, Told(soon));
            Assert.Equal(1, Told(late));
            Assert.Equal(0, Told(late));
        }
        Assert.Equal(0, Told(late));
        // Another one, in the middle of the session.
        using (HoldMessages(FileShare.Read))
        {
            shell.Hold(Message("new", 1, "b", wake: false));
            Assert.Equal(0, Told(soon));
            Assert.Equal(1, Told(late));
        }
    });
}
