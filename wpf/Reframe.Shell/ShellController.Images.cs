using System.Globalization;
using System.IO;
using System.Text.Json;
using System.Text.RegularExpressions;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Moving the images and request records out of the part of Claude Code transcripts before their last compaction
/// (<see cref="TranscriptImages"/>), with the conversation there that Claude Code no longer reads (to the thread's
/// history), on its own: every few minutes the sweep takes the threads that do not run or sit idle and whose transcript
/// changed since it last looked (and not in the last minutes), one after another, off the UI thread. A start of the
/// thread being moved cancels the move (nothing is replaced) and waits for it, so a resume is never held up long; what a
/// running thread writes meanwhile is taken in (TranscriptImages.Move).
/// What was looked at is kept in the profile's transcript-images.json, so a restart does not read every transcript again.</summary>
sealed partial class ShellController
{
    static readonly TimeSpan ImageSweepEvery = TimeSpan.FromMinutes(10);
    /// <summary>A transcript written to in this time is left for a later sweep (its thread may come back at once).</summary>
    static readonly TimeSpan ImageQuiet = TimeSpan.FromMinutes(5);
    /// <summary>Transcripts read in one sweep, at most (the first sweeps after an update have every thread to look at).</summary>
    const int ImageSweepLooks = 25;

    static string ImagesStateFile => Path.Combine(App.ProfileDir, "transcript-images.json");

    DateTimeOffset nextImageSweep = DateTimeOffset.Now + TimeSpan.FromMinutes(2);
    bool imageSweepRunning;
    bool ledgersFilled;
    (string ClaudeSessionId, System.Threading.Tasks.Task Task, System.Threading.CancellationTokenSource Cancel)? imageMove;

    void TickImages(DateTimeOffset now)
    {
        if (imageSweepRunning || Fixture is not null || !Writable || now < nextImageSweep) return;
        nextImageSweep = now + ImageSweepEvery;
        _ = ImageSweepAsync();
    }

    async Task ImageSweepAsync()
    {
        imageSweepRunning = true;
        try
        {
            var threads = State.Sessions.Values
                .Where(s => s.Launch.Provider != "gemini" && !string.IsNullOrEmpty(s.ClaudeSessionId) && Movable(s.Id))
                .Select(s => (s.Id, s.ClaudeSessionId)).ToList();
            var home = ClaudeRegistry.Home();
            if (!ledgersFilled)
            {
                ledgersFilled = true;
                var all = State.Sessions.Values.Where(s => !string.IsNullOrEmpty(s.ClaudeSessionId))
                    .ToDictionary(s => s.Id, s => s.ClaudeSessionId!);
                await System.Threading.Tasks.Task.Run(() => FillLedgers(home, all));
            }
            var due = await System.Threading.Tasks.Task.Run(() => Due(home, threads));
            foreach (var (id, claudeId, file, stamp) in due)
            {
                if (Quitting) return;
                if (!Movable(id) || startsPending.Contains(id) || HistoryBusy.Contains(claudeId)) continue;
                try
                {
                    var moved = await MoveImagesAsync(claudeId, file);
                    if (moved.Images > 0)
                        System.Diagnostics.Trace.WriteLine($"images: moved {moved.Images} image(s) of {id} into {moved.Files} file(s): {moved.BytesBefore} -> {moved.BytesAfter} bytes");
                    if (moved.Outputs > 0)
                        System.Diagnostics.Trace.WriteLine($"outputs: moved {moved.Outputs} tool output(s) of {id}: {moved.BytesOutputs} bytes");
                    if (moved.LinesHistory > 0)
                        System.Diagnostics.Trace.WriteLine($"history: moved {moved.LinesHistory} line(s) of {id} to its history: {moved.BytesHistory} bytes; the transcript went {moved.BytesBefore} -> {moved.BytesAfter} bytes");
                    if (moved.LinesArchived > 0)
                        System.Diagnostics.Trace.WriteLine($"archive: archived {moved.LinesArchived} line(s) of {id}: {moved.BytesArchived} bytes; the transcript went {moved.BytesBefore} -> {moved.BytesAfter} bytes");
                    Checked(claudeId, Stamp(file));
                }
                catch (OperationCanceledException)
                {
                    System.Diagnostics.Trace.WriteLine($"images: {id} started; its move was called off");
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
                {
                    System.Diagnostics.Trace.WriteLine($"images: {id}: {e.Message}");
                    Checked(claudeId, stamp);
                }
            }
        }
        catch (Exception e)
        {
            // The sweep runs from a timer: whatever it trips on is logged, never allowed to take the shell down.
            System.Diagnostics.Trace.WriteLine($"images: sweep failed: {e.Message}");
        }
        finally
        {
            imageSweepRunning = false;
        }
    }

    /// <summary>A thread whose transcript the sweep may rewrite: ended, or running and idle (Claude Code only appends to it
    /// then, and rarely).</summary>
    bool Movable(string sessionId) => !Runs(sessionId) || StatusOf(sessionId) == "idle";

    /// <summary>Moves one transcript's images; a start of its thread meanwhile calls it off (<see cref="WaitForImages"/>).</summary>
    public async Task<ImagesMoved> MoveImagesAsync(string claudeSessionId, string transcript)
    {
        if (imageMove is not null) throw new IOException("another transcript's images are being moved");
        var cancel = new System.Threading.CancellationTokenSource();
        var work = System.Threading.Tasks.Task.Run(() =>
        {
            var thread = System.Threading.Thread.CurrentThread;
            var priority = thread.Priority;
            thread.Priority = System.Threading.ThreadPriority.BelowNormal;
            try
            {
                return TranscriptImages.Move(transcript, cancel.Token);
            }
            finally
            {
                thread.Priority = priority;
            }
        });
        imageMove = (claudeSessionId, work, cancel);
        try
        {
            return await work;
        }
        finally
        {
            imageMove = null;
            cancel.Dispose();
        }
    }

    /// <summary>Before a thread starts: a move of its transcript's images is called off and waited for.</summary>
    async Task WaitForImages(string claudeSessionId)
    {
        if (imageMove is not { } move || move.ClaudeSessionId != claudeSessionId) return;
        move.Cancel.Cancel();
        try
        {
            await move.Task;
        }
        catch (Exception)
        {
            // Called off or failed: either way the transcript is as it was, or fully moved; the start goes on.
        }
    }

    static readonly Regex MoveLine = new(@"^(\S+) INFO\s+images: (?:Disk view )?moved (\d+) image\(s\) of (\S+) into \d+ file\(s\): (\d+) -> (\d+) bytes", RegexOptions.CultureInvariant);

    /// <summary>The moves made before images folders kept a ledger (<see cref="TranscriptImages.LedgerFile"/>), taken
    /// from the log where it still has them, so the Disk view can tell how much they saved (off the UI thread).</summary>
    static void FillLedgers(string home, Dictionary<string, string> claudeIds)
    {
        var logs = Path.Combine(App.ProfileDir, "logs");
        var moves = new List<(string Id, int Images, long Saved, DateTimeOffset At)>();
        foreach (var name in new[] { "main.old.log", "main.log" })
        {
            var file = Path.Combine(logs, name);
            try
            {
                if (!File.Exists(file)) continue;
                using var reader = new StreamReader(new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete));
                while (reader.ReadLine() is { } line)
                {
                    if (!line.Contains("images: ", StringComparison.Ordinal) || MoveLine.Match(line) is not { Success: true } m) continue;
                    if (!DateTimeOffset.TryParse(m.Groups[1].Value, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var at)) continue;
                    moves.Add((m.Groups[3].Value, int.Parse(m.Groups[2].Value, CultureInfo.InvariantCulture),
                        long.Parse(m.Groups[4].Value, CultureInfo.InvariantCulture) - long.Parse(m.Groups[5].Value, CultureInfo.InvariantCulture), at));
                }
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                System.Diagnostics.Trace.WriteLine($"images: could not read {name} for the moves made before: {e.Message}");
            }
        }
        foreach (var thread in moves.GroupBy(m => m.Id))
        {
            if (!claudeIds.TryGetValue(thread.Key, out var claudeId) || ClaudeRegistry.TranscriptFile(home, claudeId) is not { } transcript) continue;
            var folder = TranscriptImages.FolderOf(transcript);
            if (!Directory.Exists(folder) || TranscriptImages.Ledger(folder) is not null) continue;
            foreach (var (_, images, saved, at) in thread) TranscriptImages.Record(folder, images, saved, at);
            System.Diagnostics.Trace.WriteLine($"images: {thread.Key}: the ledger of its {thread.Count()} earlier move(s) was filled in from the log");
        }
    }

    /// <summary>The threads whose transcript changed since the sweep last looked, quiet for a while (off the UI thread).</summary>
    static List<(string Id, string ClaudeSessionId, string File, string Stamp)> Due(string home, List<(string Id, string ClaudeSessionId)> threads)
    {
        var seen = Seen();
        var due = new List<(string, string, string, string)>();
        var quiet = DateTime.UtcNow - ImageQuiet;
        foreach (var (id, claudeId) in threads)
        {
            if (ClaudeRegistry.TranscriptFile(home, claudeId) is not { } file) continue;
            var info = new FileInfo(file);
            if (!info.Exists || info.LastWriteTimeUtc > quiet) continue;
            var stamp = Stamp(info);
            if (seen.TryGetValue(claudeId, out var was) && was == stamp) continue;
            due.Add((id, claudeId, file, stamp));
            if (due.Count >= ImageSweepLooks) break;
        }
        return due;
    }

    static string Stamp(string file) => Stamp(new FileInfo(file));
    /// <summary>What the sweep remembers of a transcript it looked at. The leading version makes every transcript due once
    /// again when the sweep learns to move something new (2: request records, progress lines and large tool outputs; 3: the
    /// conversation before the last compaction).</summary>
    static string Stamp(FileInfo info) => $"3:{info.Length}:{info.LastWriteTimeUtc.Ticks}";

    static Dictionary<string, string> Seen()
    {
        try
        {
            return File.Exists(ImagesStateFile)
                ? JsonSerializer.Deserialize<Dictionary<string, string>>(File.ReadAllText(ImagesStateFile)) ?? []
                : [];
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return [];
        }
    }

    static void Checked(string claudeSessionId, string stamp)
    {
        try
        {
            var seen = Seen();
            seen[claudeSessionId] = stamp;
            File.WriteAllText(ImagesStateFile, JsonSerializer.Serialize(seen));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            System.Diagnostics.Trace.WriteLine($"images: could not keep what was looked at: {e.Message}");
        }
    }
}
