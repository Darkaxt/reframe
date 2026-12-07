using System.IO;
using System.Text.Json;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Moving the images out of the part of Claude Code transcripts before their last compaction
/// (<see cref="TranscriptImages"/>), on its own: every few minutes the sweep takes the threads that do not run and whose
/// transcript changed since it last looked (and not in the last minutes), one after another, off the UI thread. A start
/// of the thread being moved cancels the move (nothing is replaced) and waits for it, so a resume is never held up long.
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
                .Where(s => s.Launch.Provider != "gemini" && !string.IsNullOrEmpty(s.ClaudeSessionId) && !Runs(s.Id))
                .Select(s => (s.Id, s.ClaudeSessionId)).ToList();
            var home = ClaudeRegistry.Home();
            var due = await System.Threading.Tasks.Task.Run(() => Due(home, threads));
            foreach (var (id, claudeId, file, stamp) in due)
            {
                if (Quitting) return;
                if (Runs(id) || startsPending.Contains(id) || HistoryBusy.Contains(claudeId)) continue;
                try
                {
                    var moved = await MoveImagesAsync(claudeId, file);
                    if (moved.Images > 0)
                        System.Diagnostics.Trace.WriteLine($"images: moved {moved.Images} image(s) of {id} into {moved.Files} file(s): {moved.BytesBefore} -> {moved.BytesAfter} bytes");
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
    static string Stamp(FileInfo info) => $"{info.Length}:{info.LastWriteTimeUtc.Ticks}";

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
