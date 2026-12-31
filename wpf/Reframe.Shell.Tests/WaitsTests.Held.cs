using System.Diagnostics;
using System.IO;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>The kept messages' file while another program holds it (#1115): nothing is lost, passed by something newer or given twice. The thread b has
/// ended and no window is there to start it in, so that a wake for it ends as soon as it is let through.</summary>
public partial class WaitsTests
{
    static readonly string HeldFile = Path.Combine(ShellController.MessagesDir, "held.json");

    static HeldMessage Message(string text, int minutesAgo, string thread = "a2", bool wake = true, string from = "") =>
        new(thread, "T", from, "Reframe", text, Now.AddMinutes(-minutesAgo).ToUnixTimeMilliseconds(), Wake: wake);

    /// <summary>Nobody can read it; with <paramref name="share"/>, it can be read and not replaced.</summary>
    static FileStream HoldMessages(FileShare share = FileShare.None) => new(HeldFile, FileMode.Open, FileAccess.Read, share);

    static List<string> InFile() => [.. HeldMessages.Load(HeldFile).Select(m => m.Text)];
    static string[] OtherFiles() => Directory.GetFiles(ShellController.MessagesDir, "held-*.json");
    static List<string> InOtherFile() => [.. HeldMessages.Load(Assert.Single(OtherFiles())).Where(m => !m.Drops).Select(m => m.Text)];
    static List<string> Texts(ShellController shell, string thread) => [.. shell.RunsFor(thread).Select(r => r.Text)];

    /// <summary>A start of Reframe.</summary>
    static ShellController Started(Func<WaitAnswer>? look = null)
    {
        var shell = Shell(look);
        shell.ReadyToGive();
        return shell;
    }

    static void Tick(ShellController shell)
    {
        if (shell.TickGiving(Now)) shell.AdvanceWaiting();
    }

    static List<string> Logged(Action act)
    {
        var log = new Lines();
        Trace.Listeners.Add(log);
        try
        {
            act();
        }
        finally
        {
            Trace.Listeners.Remove(log);
        }
        lock (log.All) return [.. log.All];
    }

    sealed class Lines : TraceListener
    {
        public List<string> All { get; } = [];
        public override void Write(string? message) { }
        public override void WriteLine(string? message)
        {
            lock (All) All.Add(message ?? "");
        }
    }

    [Fact]
    public void OlderAndNewerMessagesAreGivenOnceInOrderAfterTheFileIsFree() => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60), Message("old, no wake", 50, "b", wake: false)]);
        ShellController shell;
        using (HoldMessages())
        {
            shell = Started();
            var wake = shell.WakeRun(Message("new", 5), resume: true);
            var ended = shell.WakeRun(Message("new, for one that ended", 5, "b"), resume: true);
            shell.Hold(Message("new, no wake", 4, "b", wake: false));
            Tick(shell);
            shell.AdvanceWaiting();
            // Neither was let through: that one was not found asking something, the other not without a window.
            Assert.Null(wake.WaitedFor);
            Assert.Same(ended, Assert.Single(shell.RunsFor("b")));
            // On the disk at once, beside the first file.
            Assert.Equal(["new, no wake"], InOtherFile());
        }
        Assert.Equal(["old", "old, no wake"], InFile());
        Tick(shell);
        Assert.Equal(["old", "new"], Texts(shell, "a2"));
        Assert.Equal("waiting", shell.RunsFor("a2")[0].WaitedFor);
        Assert.Empty(shell.RunsFor("b"));
        Assert.Equal(["old, no wake", "new, no wake"], InFile());
        Assert.Empty(OtherFiles());
        shell.Fixture!.Statuses["b"] = "waiting";
        Tick(shell);
        Tick(shell);
        Assert.Equal(["old, no wake", "new, no wake"], Texts(shell, "b"));
        shell.KeepPendingMessages();
        shell = Started();
        shell.Fixture!.Statuses["b"] = "waiting";
        Tick(shell);
        Assert.Equal(["old", "new"], Texts(shell, "a2"));
        Assert.Equal(["old, no wake", "new, no wake"], Texts(shell, "b"));
        Assert.Empty(InFile());
    });

    [Fact]
    public void AStopWhileTheFileIsUnreadLeavesBothForTheNextStart() => WpfThread.Run(() =>
    {
        // Beside the message, the record of a text that may still stand in a thread's prompt.
        HeldMessages.Save(HeldFile, [Message("old", 60), HeldMessages.CleanUpOf("prompt", new UnsureDelivery(new SentText("left there"), Now, 7), Now)]);
        void StopWithItsClient(ShellController shell)
        {
            shell.HostSessions["prompt"] = new HostSession("prompt", 1, 7, null, null, null);
            shell.KeepPendingMessages();
        }
        static string? LeftIn(string file) => Assert.Single(HeldMessages.Load(file), m => m.CleanUp).UnsureText;
        using (HoldMessages())
        {
            var shell = Started();
            shell.Hold(Message("kept", 3));
            shell.WakeRun(Message("queued", 2), resume: true);
            Assert.Contains(Logged(shell.KeepPendingMessages), line => line.Contains("wake: 1 undelivered message(s) and run(s) kept"));
            Assert.Equal(["kept", "queued"], InOtherFile());
        }
        Assert.Equal("left there", LeftIn(HeldFile));
        Assert.Equal(["old", ""], InFile());
        var other = Assert.Single(OtherFiles());
        var copy = File.ReadAllText(other);
        // A stop, or a reader, between the saving and the deletion: the same messages are in both.
        ShellController next;
        using (new FileStream(other, FileMode.Open, FileAccess.Read, FileShare.Read))
        {
            next = Started();
            Tick(next);
            Assert.Empty(next.RunsFor("a2"));
            // The record is in no file now: a stop writes it.
            Assert.Equal(["old", "kept", "queued"], InFile());
            StopWithItsClient(next);
            Assert.Equal("left there", LeftIn(Assert.Single(OtherFiles(), f => f != other)));
            next = Started();
            Tick(next);
            Assert.Empty(next.RunsFor("a2"));
        }
        Assert.Equal(["old", "kept", "queued"], InFile());
        Assert.Equal(copy, File.ReadAllText(other));
        Tick(next);
        Assert.Equal(["old", "kept", "queued"], Texts(next, "a2"));
        Assert.Empty(OtherFiles());
        Assert.Empty(InFile());
        StopWithItsClient(next);
        Assert.Equal("left there", LeftIn(HeldFile));
    });

    [Fact]
    public void NothingIsLookedAtRunOrStartedBeforeTheReceiptsAreRead() => WpfThread.Run(() =>
    {
        var due = Ordinary("u", "a");
        due["rrule"] = "FREQ=MINUTELY;INTERVAL=5";
        // Not due, but it can be checked now.
        var watch = Watch("t", "a", "github-releases:o/r");
        watch["status"] = "PAUSED";
        Save(Fields("w", "a2"), due, watch);
        ScheduledTasks.WriteRuns(ShellController.TasksDir, "u", new TaskRuns(Now.AddMinutes(-9).ToUnixTimeMilliseconds(), 3, "delivered", null));
        var result = new PendingRun(ScheduledTasks.Read(ShellController.TasksDir, "w")!, Now.AddMinutes(-1)) { WatchItems = [Passed], Unsure = new UnsureDelivery(new SentText(Passed), Now, 7) };
        HeldMessages.Save(HeldFile, [result.Keep(Now)]);
        var (looked, refused) = (0, new List<string>());
        WaitAnswer Look()
        {
            looked++;
            return Ended;
        }
        void Refuses(ShellController shell)
        {
            Assert.False(shell.TickGiving(Now));
            foreach (var id in new[] { "u", "t" }) shell.RunTaskNow(shell.ScheduledTasksList.Single(t => t.Id == id));
            Assert.Empty(shell.RunsFor("a"));
            Assert.All(refused, text => Assert.Contains("still reading the messages it kept", text));
        }
        // It can be read, and the receipt not be taken from it; then not even read.
        using (HoldMessages(FileShare.Read))
        {
            var early = Started(Look);
            early.ActionRefused = (_, text) => refused.Add(text);
            Refuses(early);
        }
        ShellController shell;
        using (HoldMessages())
        {
            shell = Started(Look);
            shell.ActionRefused = (_, text) => refused.Add(text);
            Refuses(shell);
        }
        Assert.Equal((4, 0), (refused.Count, looked));
        Assert.True(shell.TickGiving(Now));
        Assert.NotNull(Assert.Single(shell.RunsFor("a2")).Unsure);
        Assert.Contains(shell.RunsFor("a"), r => r.Task.Id == "u");
        Assert.Equal(0, looked);
        Assert.Empty(InFile());
    });

    /// <summary>In the session, and over a stop before the file could be read.</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void WhatHappensMeanwhileCountsForTheUnreadMessages(bool stopped) => WpfThread.Run(() =>
    {
        var longAgo = Now.AddDays(-20).ToUnixTimeMilliseconds();
        HeldMessages.Save(HeldFile,
        [
            Message("Continue.", 90, "a") with { Continues = true }, Message("old", 80, "a"),
            Message("paused for weeks", 70, "b", wake: false) with { HeldAt = longAgo },
            Message("go on", 60, "a2") with { GoesOn = true }, Message("for one that is gone", 50, "c", from: "a2"),
        ]);
        ShellController shell;
        using (HoldMessages())
        {
            shell = Shell();
            foreach (var id in new[] { "a", "b" }) shell.State.Sessions[id].PausedAt = 1;
            shell.ReadyToGive();
            shell.Continue("a", "Go on.");
            shell.SetPaused("b", false, "Continue: its thread has ended", continued: true);
            shell.EndSession("w", "a2");
            shell.State.Sessions.Remove("c");
            Tick(shell);
            Assert.Equal("Go on.", Assert.Single(shell.RunsFor("a")).Text);
            if (stopped) shell.KeepPendingMessages();
        }
        if (stopped)
        {
            shell = Shell();
            shell.State.Sessions.Remove("c");
        }
        Tick(shell);
        Assert.Equal(["Go on.", "old"], Texts(shell, "a"));
        Assert.Equal(["paused for weeks"], InFile());
        Assert.Empty(shell.RunsFor("c"));
        // The word to go on is gone; the sender of the message for a deleted thread is told, as ever.
        Assert.Contains("was not delivered: its thread is not in Reframe any more", Assert.Single(shell.RunsFor("a2")).Text);
    });

    [Fact]
    public void AMessageIsGivenOnlyOnceTheFileWithoutItIsSaved() => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60)]);
        ShellController shell;
        using (HoldMessages(FileShare.Read))
        {
            shell = Started();
            Tick(shell);
            Assert.Empty(shell.RunsFor("a2"));
            // Nor does a newer one pass it.
            var newer = shell.WakeRun(Message("new", 5), resume: true);
            Tick(shell);
            Assert.Same(newer, Assert.Single(shell.RunsFor("a2")));
            Assert.Null(newer.WaitedFor);
        }
        Tick(shell);
        Assert.Equal(["old", "new"], Texts(shell, "a2"));
        Assert.Empty(InFile());
        foreach (var run in shell.RunsFor("a2")) shell.Finish(run, true, "delivered");
        shell.KeepPendingMessages();
        shell = Started();
        Tick(shell);
        Assert.Empty(shell.RunsFor("a2"));
    });

    [Fact]
    public void AStopSaysWhatItCouldNotKeep() => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60, "b", wake: false)]);
        using (HoldMessages(FileShare.Read))
        {
            var shell = Started();
            shell.Hold(Message("one", 4, "b", wake: false));
            // Now the second file cannot be replaced either.
            using (new FileStream(Assert.Single(OtherFiles()), FileMode.Open, FileAccess.Read, FileShare.Read))
            {
                shell.Hold(Message("two", 3, "b", wake: false));
                shell.WakeRun(Message("three", 2), resume: true);
                Assert.Contains(Logged(shell.KeepPendingMessages), line => line.Contains("wake: 0 undelivered message(s) and run(s) kept for the next start, 2 not kept"));
            }
        }
        Started();
        Assert.Equal(["old", "one"], InFile());
        // The lock shows only at the stop.
        var last = Started();
        last.WakeRun(Message("late", 1), resume: true);
        using (HoldMessages(FileShare.Read))
            Assert.Contains(Logged(last.KeepPendingMessages), line => line.Contains("wake: 1 undelivered message(s) and run(s) kept for the next start"));
        Assert.Equal(["old", "one"], InFile());
        Started();
        Assert.Equal(["old", "one", "late"], InFile());
    });

    [Fact]
    public void ALongLockIsLoggedOnceAtItsBeginningAndOnceAtItsEnd() => WpfThread.Run(() =>
    {
        HeldMessages.Save(HeldFile, [Message("old", 60)]);
        var log = Logged(() =>
        {
            ShellController shell;
            using (HoldMessages())
            {
                shell = Started();
                for (var n = 0; n < 5; n++) Tick(shell);
            }
            Tick(shell);
            Tick(shell);
        });
        Assert.Single(log, line => line.Contains("the kept messages cannot be read and saved"));
        Assert.Single(log, line => line.Contains("the kept messages are read and saved now"));
        Assert.DoesNotContain(log, line => line.Contains("not saved"));
    });

    [Fact]
    public void ASenderThatHasEndedIsToldAtItsNextStart() => WpfThread.Run(() =>
    {
        var shell = Started();
        shell.Finish(shell.WakeRun(Message("a wake", 5, from: "b"), resume: true), false, "no window");
        // A report is Reframe's own: the thread it tells of did not send it.
        shell.Finish(shell.WakeRun(Message("a report", 5, from: "b") with { ReportOf = "b" }, resume: true), false, "no window");
        shell.Hold(Message("too old", 60 * 24 * 20, "b", wake: false, from: "b") with { TargetId = "gone" });
        Tick(shell);
        var kept = InFile();
        Assert.Equal(2, kept.Count);
        Assert.Contains("was not delivered: no window", kept[0]);
        Assert.Contains("was not delivered: it was kept 14 days", kept[1]);
        shell = Started();
        shell.Fixture!.Statuses["b"] = "waiting";
        Tick(shell);
        Assert.Equal(kept, Texts(shell, "b"));
        Assert.Empty(InFile());
    });

    [Fact]
    public void AMissingOrBrokenFileIsEmptyAndOneOfBeforeIsRead() => WpfThread.Run(() =>
    {
        foreach (var (text, before) in new[] { (null, 0), ("{ not json", 0), ("""[{"TargetId":"b","TargetName":"B","AskerId":"","AskerName":"","Text":"of before","HeldAt":HELD}]""", 1) })
        {
            Clear();
            if (text is not null) File.WriteAllText(HeldFile, text.Replace("HELD", $"{Now.AddMinutes(-9).ToUnixTimeMilliseconds()}"));
            var shell = Shell();
            Assert.True(shell.ReadyToGive());
            shell.Hold(Message("new", 0, "b", wake: false));
            Assert.Equal(before + 1, InFile().Count);
            Assert.Empty(OtherFiles());
        }
    });
}
