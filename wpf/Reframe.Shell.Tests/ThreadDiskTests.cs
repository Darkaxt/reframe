using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ThreadDiskTests
{
    static void Write(string path, int bytes, DateTime? at = null)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllBytes(path, new byte[bytes]);
        if (at is { } when) File.SetLastWriteTimeUtc(path, when);
    }

    [Fact]
    public void Measures_every_place_a_thread_uses_and_flags_forgotten_scratch()
    {
        var root = Directory.CreateTempSubdirectory("reframe-threaddisk-").FullName;
        try
        {
            var places = new DiskPlaces(Path.Combine(root, "claude"), Path.Combine(root, "agy"), Path.Combine(root, "runtime"), Path.Combine(root, "scratch-owners.json"));
            var now = DateTimeOffset.UtcNow;
            var old = now.UtcDateTime.AddDays(-20);
            const string claudeId = "11111111-2222-3333-4444-555555555555", geminiId = "aaaaaaaa-2222-3333-4444-555555555555";
            Write(Path.Combine(places.ClaudeHome, "projects", "C--work", claudeId + ".jsonl"), 3000);
            Write(Path.Combine(places.Runtime, "claude", "abc123", claudeId, "tasks", "t.output"), 500);
            Write(Path.Combine(places.AgyHome, "brain", geminiId, "x.jsonl"), 200);
            Write(Path.Combine(places.AgyHome, "conversations", geminiId + ".db"), 100);
            Write(Path.Combine(places.AgyHome, "conversations", geminiId + ".db-wal"), 10);
            var temp = Path.Combine(root, "Temp");
            Write(Path.Combine(temp, "busy", "a.bin"), 1000);
            Write(Path.Combine(temp, "stale", "b.bin"), 400, old);
            Directory.SetLastWriteTimeUtc(Path.Combine(temp, "stale"), old);
            Write(Path.Combine(temp, "orphan", "c.bin"), 70);
            var owners = new JsonObject
            {
                [Path.Combine(temp, "busy")] = "s1",
                [Path.Combine(temp, "stale")] = "s2",
                [Path.Combine(temp, "orphan")] = "gone",
                [Path.Combine(temp, "$(ls")] = "s1",
                [Path.Combine(temp, "never-made")] = "s1",
            };
            File.WriteAllText(places.ScratchOwners, new JsonObject { ["owners"] = owners }.ToJsonString());

            var report = ThreadDisk.Measure(places,
            [
                new DiskThreadInfo("s1", claudeId, "Claude", "open", "claude"),
                new DiskThreadInfo("s2", geminiId, "Gemini", "ended", "gemini"),
                new DiskThreadInfo("s3", "", "Empty", "open", null),
            ], now);

            Assert.Equal(["s1", "s2"], report.Threads.Select(t => t.Thread.SessionId));
            var claude = report.Threads[0];
            Assert.Equal(["Transcript", "Temporary files"], claude.Files.Select(f => f.Name));
            var busy = Assert.Single(claude.Scratch);
            Assert.Equal((1000L, false), (busy.Bytes, busy.Forgotten));
            Assert.Equal(4500, claude.Bytes);

            var gemini = report.Threads[1];
            Assert.Equal([("Conversation", 200L), ("Conversation database", 110L)], gemini.Files.Select(f => (f.Name, f.Bytes)));
            Assert.True(Assert.Single(gemini.Scratch).Forgotten);
            Assert.Equal(400, gemini.ForgottenBytes);

            Assert.Equal(70, Assert.Single(report.Orphaned).Bytes);
            Assert.Equal(470, report.ForgottenBytes);
        }
        finally
        {
            Directory.Delete(root, true);
        }
    }

    [Fact]
    public void Forgotten_depends_on_the_thread()
    {
        var now = new DateTimeOffset(2026, 12, 5, 12, 0, 0, TimeSpan.Zero);
        Assert.True(ThreadDisk.Forgotten(null, now.UtcDateTime, now));
        Assert.False(ThreadDisk.Forgotten("ended", now.UtcDateTime.AddDays(-2), now));
        Assert.True(ThreadDisk.Forgotten("ended", now.UtcDateTime.AddDays(-3), now));
        Assert.False(ThreadDisk.Forgotten("open", now.UtcDateTime.AddDays(-13), now));
        Assert.True(ThreadDisk.Forgotten("open", now.UtcDateTime.AddDays(-14), now));
    }

    [Fact]
    public void A_missing_or_broken_store_means_no_scratch()
    {
        Assert.Empty(ThreadDisk.ScratchByOwner(Path.Combine(Path.GetTempPath(), $"none-{Guid.NewGuid():N}.json")));
        var file = Path.GetTempFileName();
        try
        {
            File.WriteAllText(file, "{not json");
            Assert.Empty(ThreadDisk.ScratchByOwner(file));
        }
        finally
        {
            File.Delete(file);
        }
    }

    [Fact]
    public void The_cleanup_round_names_week_old_folders_skips_kept_ones_and_sends_orphans_to_the_manager()
    {
        var root = Directory.CreateTempSubdirectory("reframe-cleanup-").FullName;
        try
        {
            var now = DateTimeOffset.UtcNow;
            var old = now.UtcDateTime.AddDays(-8);
            var temp = Path.Combine(root, "Temp");
            void Folder(string name, int bytes, DateTime at)
            {
                Write(Path.Combine(temp, name, "f.bin"), bytes, at);
                Directory.SetLastWriteTimeUtc(Path.Combine(temp, name), at);
            }
            Folder("fresh", 10, now.UtcDateTime.AddDays(-6));
            Folder("stale", 500, old);
            Folder("kept", 900, old);
            Write(Path.Combine(temp, "kept", TempCleanup.KeepFile), 0, old);
            Directory.SetLastWriteTimeUtc(Path.Combine(temp, "kept"), old);
            Folder("big", 2000, old);
            Folder("orphan", 70, old);
            var store = Path.Combine(root, "scratch-owners.json");
            var owners = new JsonObject
            {
                [Path.Combine(temp, "fresh")] = "s1",
                [Path.Combine(temp, "stale")] = "s1",
                [Path.Combine(temp, "kept")] = "s2",
                [Path.Combine(temp, "big")] = "s3",
                [Path.Combine(temp, "orphan")] = "gone",
            };
            File.WriteAllText(store, new JsonObject { ["owners"] = owners }.ToJsonString());
            var threads = new HashSet<string> { "s1", "s2", "s3", "m" };

            var round = TempCleanup.Round(store, threads, "m", now);
            Assert.Equal(["s3", "s1", "m"], round.Select(r => r.ThreadId));
            var s1 = round[1].Message;
            Assert.StartsWith(TempCleanup.Header, s1);
            Assert.Contains(Path.Combine(temp, "stale"), s1);
            Assert.DoesNotContain(Path.Combine(temp, "fresh"), s1);
            Assert.Contains(TempCleanup.KeepFile, s1);
            Assert.Contains("no longer in Reframe", round[2].Message);
            Assert.Equal(["s3", "s1"], TempCleanup.Round(store, threads, null, now).Select(r => r.ThreadId));

            // The Disk pane does not call a kept folder forgotten.
            var report = ThreadDisk.Measure(new DiskPlaces(root, root, root, store), [new DiskThreadInfo("s2", "", "Kept", "ended", null)], now);
            var kept = Assert.Single(Assert.Single(report.Threads).Scratch);
            Assert.True(kept.Kept);
            Assert.False(kept.Forgotten);
        }
        finally
        {
            Directory.Delete(root, true);
        }
    }

    [Fact]
    public void The_first_cleanup_is_a_week_after_the_clock_starts()
    {
        var file = Path.Combine(Path.GetTempPath(), $"weekly-cleanup-{Guid.NewGuid():N}.txt");
        try
        {
            var now = new DateTimeOffset(2026, 12, 5, 12, 0, 0, TimeSpan.Zero);
            Assert.False(TempCleanup.Due(file, now));
            Assert.Equal(now, TempCleanup.Last(file));
            Assert.False(TempCleanup.Due(file, now.AddDays(6)));
            Assert.True(TempCleanup.Due(file, now.AddDays(7)));
        }
        finally
        {
            File.Delete(file);
        }
    }
}
