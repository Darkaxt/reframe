using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>When the user's keys are written, not when they were pressed, a look at the screen can show them (#875): an
/// automatic release waits for that, on both ways a key goes to the host (behind Reframe's message, and at once).</summary>
public class InputGuardWriteTests
{
    static readonly TimeSpan Wait = TimeSpan.FromSeconds(30), Settled = TimeSpan.FromMilliseconds(50);
    static readonly Func<string, Task<bool>> Empty = _ => Task.FromResult(true);

    /// <summary>Ends a write; what waits for it has run when this is done (a pool thread runs it at once).</summary>
    static Task End(TaskCompletionSource write, Exception? failure = null) =>
        Task.Run(() => { if (failure is null) write.SetResult(); else write.SetException(failure); });

    /// <summary>The user presses a key a minute ago that leaves the prompt not known, and its write is started and does not end.
    /// Deferred: behind a message of Reframe's, past the time the session is held for it.</summary>
    static async Task<TaskCompletionSource> StalledAsync(string id, bool deferred)
    {
        var write = new TaskCompletionSource();
        var at = DateTimeOffset.Now.AddMinutes(-1);
        if (deferred)
        {
            using (InputGuard.TakeNow(id, out _)) InputGuard.Write(id, () => write.Task, InputGuard.NoteUser(id, "\u001b[A", at));
            await InputGuard.WrittenAsync(Wait);
        }
        else InputGuard.Write(id, () => write.Task, InputGuard.NoteUser(id, "\u001b[A", at));
        Assert.False(InputGuard.Held(id));
        Assert.Contains(id, InputGuard.Unsent());
        return write;
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_look_before_a_late_write_ends_does_not_release(bool deferred)
    {
        var id = $"w1{deferred}";
        try
        {
            var write = await StalledAsync(id, deferred);
            Assert.False(InputGuard.ReleaseDraft(id, InputGuard.LastUserKey(id)));
            Assert.False(await InputGuard.FreeIfEmptyAsync(id, Empty, Settled, Settled));
            Assert.Contains(id, InputGuard.Unsent());
            await End(write);
            Assert.True(await InputGuard.FreeIfEmptyAsync(id, Empty, Settled, Settled));
        }
        finally { InputGuard.Forget(id); }
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_look_begun_before_a_late_write_ends_does_not_release_after_it(bool deferred)
    {
        var id = $"w2{deferred}";
        try
        {
            var write = await StalledAsync(id, deferred);
            var key = InputGuard.LastUserKey(id);
            var screen = new TaskCompletionSource<bool>();
            var look = InputGuard.FreeIfEmptyAsync(id, _ => screen.Task, TimeSpan.Zero, TimeSpan.Zero);
            var before = DateTimeOffset.Now;
            await End(write);
            screen.SetResult(true);
            Assert.False(await look);
            Assert.False(InputGuard.ReleaseDraft(id, key));
            // The time until the next look counts from the end of the write.
            Assert.True(InputGuard.LastUserKey(id) >= before);
            Assert.True(await InputGuard.FreeIfEmptyAsync(id, Empty, Settled, Settled));
        }
        finally { InputGuard.Forget(id); }
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_write_that_fails_late_counts_as_ended(bool deferred)
    {
        var id = $"w3{deferred}";
        try
        {
            var write = await StalledAsync(id, deferred);
            var before = DateTimeOffset.Now;
            await End(write, new IOException());
            Assert.True(InputGuard.LastUserKey(id) >= before);
            InputGuard.Write(id, () => throw new InvalidOperationException());
            Assert.True(await InputGuard.FreeIfEmptyAsync(id, Empty, Settled, Settled));
        }
        finally { InputGuard.Forget(id); }
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task A_write_that_never_ends_stops_neither_the_users_own_release_nor_a_quit(bool deferred)
    {
        var id = $"w4{deferred}";
        try
        {
            var write = await StalledAsync(id, deferred);
            await InputGuard.WrittenAsync(Timeout.InfiniteTimeSpan).WaitAsync(Wait);
            InputGuard.ReleaseDraft(id);
            Assert.DoesNotContain(id, InputGuard.Unsent());
            Assert.True(InputGuard.Free(id));
            (await InputGuard.TakeAsync(id).WaitAsync(Wait)).Dispose();
            // Its late end does not take the release back.
            await End(write);
            Assert.True(InputGuard.Free(id));
        }
        finally { InputGuard.Forget(id); }
    }

    [Fact]
    public async Task All_the_writes_have_to_end()
    {
        const string id = "w5";
        try
        {
            var first = await StalledAsync(id, false);
            var second = await StalledAsync(id, false);
            await End(first);
            Assert.False(await InputGuard.FreeIfEmptyAsync(id, Empty, Settled, Settled));
            await End(second);
            Assert.True(await InputGuard.FreeIfEmptyAsync(id, Empty, Settled, Settled));
        }
        finally { InputGuard.Forget(id); }
    }

    [Fact]
    public async Task A_new_process_does_not_wait_for_the_old_ones_writes()
    {
        const string id = "w6";
        try
        {
            var old = await StalledAsync(id, false);
            InputGuard.Forget(id);
            var at = DateTimeOffset.Now.AddMinutes(-1);
            InputGuard.NoteUser(id, "\u001b[A", at);
            await End(old);
            Assert.Equal(at, InputGuard.LastUserKey(id));
            old = await StalledAsync(id, false);
            InputGuard.Forget(id);
            InputGuard.NoteUser(id, "\u001b[A", at);
            Assert.True(await InputGuard.FreeIfEmptyAsync(id, Empty, Settled, Settled));
            await End(old);
        }
        finally { InputGuard.Forget(id); }
    }

    [Fact]
    public async Task A_restored_prompt_of_the_same_process_still_waits_for_them()
    {
        const string id = "w7";
        try
        {
            var write = await StalledAsync(id, false);
            InputGuard.Restore(id);
            Assert.False(await InputGuard.FreeIfEmptyAsync(id, Empty, Settled, Settled));
            await End(write);
            Assert.True(await InputGuard.FreeIfEmptyAsync(id, Empty, Settled, Settled));
        }
        finally { InputGuard.Forget(id); }
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public async Task What_the_terminal_reports_by_itself_is_no_key_when_it_is_written(bool deferred)
    {
        var id = $"w8{deferred}";
        try
        {
            var keys = InputGuard.NoteUser(id, "\u001b[I");
            Assert.False(keys);
            if (deferred)
            {
                using (InputGuard.TakeNow(id, out _)) InputGuard.Write(id, () => Task.CompletedTask, keys);
                await InputGuard.WrittenAsync(Wait);
            }
            else InputGuard.Write(id, () => Task.CompletedTask, keys);
            Assert.Null(InputGuard.LastUserKey(id));
        }
        finally { InputGuard.Forget(id); }
    }
}
