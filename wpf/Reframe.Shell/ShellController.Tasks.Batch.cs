using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Writing the messages that wait for a running thread into it, as one.</summary>
sealed partial class ShellController
{
    /// <summary>Types <paramref name="run"/> in with the other messages waiting for its thread, oldest first, and settles
    /// each: delivered, kept for a later turn (nothing written), or failed.</summary>
    async System.Threading.Tasks.Task DeliverBatchAsync(PendingRun run, ScheduledTask task, SessionRecord record)
    {
        typedInto[record.Id] = DateTimeOffset.Now;
        // The other messages waiting for this thread go in with this one, oldest first (one sent just now
        // does not pass those that waited, e.g. while the thread was paused). One a minute, a busy thread
        // with many reporting children got its reports an hour late.
        // The user's own words among them leave an older word to go on out.
        var waiting = run.Wake is null ? new List<PendingRun> { run } : PendingRun.Together(pendingRuns.Values.Where(r => r == run || !r.Busy && r.Wake is not null && r.Unsure is null
            && r.Task.TargetThreadId == record.Id));
        var batch = new List<PendingRun>();
        var parts = new List<string>();
        var files = new List<string?>();
        foreach (var next in waiting)
        {
            // A message over the inline limit goes in as a short line naming its file: room for one more.
            if (batch.Count > 0 && parts.Sum(p => p.Length) > BatchedMessagesLimit - LongMessages.InlineLimit) break;
            parts.Add(ThroughFile(record, next.Text, out var file));
            files.Add(file);
            next.File = file;
            batch.Add(next);
            next.Busy = true;
            next.Typing = true;
            next.WaitedForUser = false;
        }
        if (batch.Count > 1) TaskLog($"{task.Id}: {batch.Count} waiting messages for {record.Id} go in together");
        var continues = batch.Any(b => b.Continues);
        var text = string.Join("\n\n", parts);
        var typed = Typed.No;
        try
        {
            // Checked again just before it is written (the thread may have turned busy, been paused or the
            // shell begun to stop while it waited for its turn).
            typed = await TypeInAsync(record.Id, text, requeue: false, continues: continues, theirs: batch.Any(b => b.Theirs),
                ready: () => CanTypeInNow(record), wanted: () => batch.TrueForAll(StillWanted), writing: unsure =>
                {
                    // Until it is known: what a stop of Reframe keeps, and the record that Reframe wrote it.
                    foreach (var b in batch)
                    {
                        b.Unsure = unsure;
                        ArmReport(b);
                    }
                });
        }
        finally
        {
            foreach (var other in batch)
            {
                other.Typing = false;
                if (typed != Typed.Unsure) other.Unsure = null;
                if (typed == Typed.Held) other.WaitsAgain();
                if (other != run) other.Busy = false;
            }
        }
        if (typed != Typed.Yes) typedInto.Remove(record.Id);
        if (typed == Typed.Unsure)
        {
            foreach (var dropped in batch.Where(b => b.Superseded)) Forget(dropped);
            // Nobody looks for it then: what still stands in the prompt goes before the next text.
            if (UnsureIn(record.Id) is null && !leftBehind.ContainsKey(record.Id) && batch[0].Unsure is { } unsure) leftBehind[record.Id] = unsure;
            return;
        }
        if (typed != Typed.Yes)
        {
            foreach (var b in Enumerable.Reverse(batch)) DisarmReport(b);
            // Its thread was ended meanwhile: settled here, before it can be opened again or Reframe stops (#1136).
            batch.RemoveAll(CameBack);
        }
        if (typed == Typed.Held)
        {
            // Nothing written: the runs stay in the queue as they are, for a later turn (a superseded Continue
            // is dropped, and so is the run of a task that was deleted or moved).
            foreach (var dropped in batch.Where(b => b.Superseded)) Forget(dropped);
            // Without what is not wanted any more, the others are put together again, once this run is let go.
            if (!Quitting && !batch.TrueForAll(StillWanted) && batch.Find(StillWanted) is { } rest) _ = Ui.InvokeAsync(() => { _ = AdvanceAsync(rest); }, System.Windows.Threading.DispatcherPriority.Background);
            DiscardUnsent(files);
            if (!elsewhere.ContainsKey(record.Id)) TaskLog($"{task.Id}: not typed yet: its thread could not take it when its turn came");
            return;
        }
        if (typed == Typed.Yes) Delivered(record.Id, batch, "delivered");
        else foreach (var failed in batch) Finish(failed, false, "could not type into its thread");
    }

    /// <summary>The messages are in their thread.</summary>
    void Delivered(string sessionId, List<PendingRun> batch, string how)
    {
        foreach (var done in batch)
        {
            MessageFileDelivered(sessionId, done.File);
            Finish(done, true, how);
        }
        if (batch.Any(b => b.Continues) && !batch.Any(b => b.Continues && b.Superseded)) SetPaused(sessionId, false, "its Continue was typed in", continued: true);
    }
}
